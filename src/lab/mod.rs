mod exec;
mod shell;
mod vnc;

use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{net::TcpStream, signal, time::timeout};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

use crate::api::{Api, check_id, field};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Deserialize)]
struct Session {
    status: String,
    #[serde(default)]
    output: String,
    #[serde(rename = "exitCode")]
    exit_code: Option<u8>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Event {
    Snapshot { session: Session },
    Output { data: String },
    Status { session: Session },
    Resized,
    Error { message: String },
}

async fn connect(api: &Api, channel: &str, session: Option<&str>) -> Result<Socket> {
    let url = api.websocket(channel, session)?;
    let (socket, _) = timeout(Duration::from_secs(15), connect_async(url.as_str()))
        .await
        .context("WebSocket handshake timed out")?
        .with_context(|| format!("cannot connect to lab {channel}"))?;
    Ok(socket)
}

async fn send(socket: &mut Socket, data: Value) -> Result<()> {
    socket.send(Message::text(data.to_string())).await?;
    Ok(())
}

async fn receive(socket: &mut Socket) -> Result<Event> {
    loop {
        match socket.next().await.context("terminal disconnected")?? {
            Message::Text(text) => {
                return serde_json::from_str(&text).context("invalid lab event");
            }
            Message::Ping(_) => socket.flush().await?,
            Message::Close(_) => bail!("terminal closed by server"),
            _ => (),
        }
    }
}

async fn keep_alive(socket: &mut Socket) -> Result<u8> {
    while let Some(message) = socket.next().await {
        match message? {
            // Tungstenite queues a pong automatically. Flush even on an otherwise idle lab.
            Message::Ping(_) => socket.flush().await?,
            Message::Close(_) => break,
            _ => (),
        }
    }
    bail!("lab presence disconnected")
}

pub enum Operation {
    Shell,
    Exec {
        cmd: String,
        seconds: u64,
    },
    Vnc {
        bind: String,
        port: u16,
        session_id: Option<String>,
    },
}

pub async fn run(api: &Api, operation: Operation, json_output: bool) -> Result<u8> {
    let mut presence = connect(api, "presence", None).await?;
    let mut created = None;
    let result = tokio::select! {
        result = active(api,operation,&mut created,json_output) => result,
        result = keep_alive(&mut presence) => result,
        signal = signal::ctrl_c() => signal.map(|_|130).map_err(Into::into),
    };

    // Both cleanup steps run on errors, timeouts, cancellation and normal exit.
    if let Some(id) = created {
        let path = format!("workspace/lab/shells/{id}");
        match timeout(Duration::from_secs(5), api.delete(&path)).await {
            Ok(Ok(())) => (),
            Ok(Err(err)) => eprintln!("Warning: could not close lab shell {id}: {err:#}"),
            Err(_) => eprintln!("Warning: timeout closing lab shell {id}"),
        }
    }
    let exit = timeout(
        Duration::from_secs(3),
        send(&mut presence, json!({"type":"exit"})),
    )
    .await;
    if !matches!(exit, Ok(Ok(()))) {
        eprintln!("Warning: could not send presence exit");
    }
    let _ = timeout(Duration::from_secs(1), presence.close(None)).await;
    result
}

async fn active(
    api: &Api,
    operation: Operation,
    created: &mut Option<String>,
    json_output: bool,
) -> Result<u8> {
    if let Operation::Vnc {
        bind,
        port,
        session_id,
    } = operation
    {
        return vnc::serve(api, bind, port, session_id, json_output).await;
    }
    api.post("workspace/lab/open", json!({})).await?;
    let response = api.post("workspace/lab/shells", json!({})).await?;
    let id = check_id(field(&response["session"], "runId")?)?;
    *created = Some(id.to_owned());
    let mut socket = connect(api, "terminal", Some(id)).await?;
    let result = match operation {
        Operation::Shell => shell::interactive(&mut socket, json_output).await,
        Operation::Exec { cmd, seconds } => {
            ensure!(!cmd.trim().is_empty(), "empty command");
            timeout(
                Duration::from_secs(seconds),
                exec::execute(&mut socket, &cmd, json_output),
            )
            .await
            .with_context(|| format!("lab command timed out after {seconds}s"))?
        }
        Operation::Vnc { .. } => unreachable!(),
    };
    let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
    result
}
