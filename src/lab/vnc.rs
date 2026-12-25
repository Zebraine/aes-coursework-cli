use std::io::{self, Write};

use anyhow::{Result, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::Message;

use super::connect;
use crate::api::{Api, check_id, field};

pub(super) async fn serve(
    api: &Api,
    bind: String,
    port: u16,
    session_id: Option<String>,
    json_output: bool,
) -> Result<u8> {
    let listener = TcpListener::bind((bind.as_str(), port)).await?;
    let id = if let Some(id) = session_id {
        id
    } else {
        let mut lab = api.post("workspace/lab/open", json!({})).await?;
        if lab["session"]["status"] != "running" {
            lab = api.post("workspace/lab/start", json!({})).await?;
        }
        ensure!(
            lab["session"]["status"] == "running",
            "lab session is not running"
        );
        field(&lab["session"], "runId")?.to_owned()
    };
    check_id(&id)?;
    let addr = listener.local_addr()?;
    if !addr.ip().is_loopback() {
        eprintln!("Warning: this address exposes an unauthenticated VNC listener to other hosts");
    }
    eprintln!("VNC proxy listening on {addr} for session {id}. Press Ctrl+C to stop.");
    if json_output {
        writeln!(
            io::stdout(),
            "{}",
            json!({"address":addr.to_string(),"sessionId":id})
        )?;
        io::stdout().flush()?;
    }
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (tcp,peer) = accepted?;
                let api = api.clone();
                let id = id.clone();
                clients.spawn(async move {
                    if let Err(error) = relay(&api,&id,tcp).await {
                        eprintln!("VNC client {peer}: {error:#}");
                    }
                });
            }
            Some(_) = clients.join_next(), if !clients.is_empty() => (),
        }
    }
}

async fn relay(api: &Api, id: &str, mut tcp: TcpStream) -> Result<()> {
    tcp.set_nodelay(true)?;
    let mut ws = connect(api, "vnc", Some(id)).await?;
    let mut buf = [0; 32 * 1024];
    loop {
        tokio::select! {
            count = tcp.read(&mut buf) => {
                let count = count?;
                if count == 0 {ws.close(None).await?; break;}
                ws.send(Message::binary(buf[..count].to_vec())).await?;
            }
            frame = ws.next() => match frame.transpose()? {
                Some(Message::Binary(bytes)) => tcp.write_all(&bytes).await?,
                Some(Message::Ping(_)) => ws.flush().await?,
                Some(Message::Close(reason)) => {
                    if let Some(close) = reason {eprintln!("VNC closed: {close}");}
                    break;
                }
                None => break,
                _ => (),
            },
        }
    }
    Ok(())
}
