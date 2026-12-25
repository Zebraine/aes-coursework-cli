use std::io::{self, IsTerminal, Read, Write};

use anyhow::{Result, bail, ensure};
use crossterm::terminal;
use serde_json::json;
use tokio::sync::mpsc;

use super::{Event, Socket, receive, send};

struct RawMode;
impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

async fn resize(socket: &mut Socket) -> Result<()> {
    let (columns, rows) = terminal::size()?;
    send(
        socket,
        json!({"type":"resize","columns":columns.clamp(20,500),"rows":rows.clamp(5,200)}),
    )
    .await
}

// Keep the blocking terminal read off Tokio's blocking pool. A pending stdin read
// must not keep the runtime alive when the other end disconnects.
fn input() -> mpsc::Receiver<io::Result<String>> {
    let (tx, rx) = mpsc::channel(16);
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0; 4096];
        let mut carry = Vec::new();
        loop {
            let n = match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            };
            carry.extend_from_slice(&buf[..n]);
            let len = match std::str::from_utf8(&carry) {
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                _ => carry.len(),
            };
            if len > 0 {
                let text = String::from_utf8_lossy(&carry[..len]).into_owned();
                carry.drain(..len);
                if tx.blocking_send(Ok(text)).is_err() {
                    break;
                }
            }
        }
    });
    rx
}

pub(super) async fn interactive(socket: &mut Socket, json_output: bool) -> Result<u8> {
    ensure!(
        io::stdin().is_terminal(),
        "cw shell needs an interactive terminal, use cw lab-exec for automation"
    );
    terminal::enable_raw_mode()?;
    let raw = RawMode;
    let mut output: Box<dyn Write> = if json_output {
        Box::new(io::stderr())
    } else {
        Box::new(io::stdout())
    };
    let mut input = input();
    #[cfg(unix)]
    let mut changes =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
    #[cfg(not(unix))]
    let mut changes = tokio::time::interval(std::time::Duration::from_millis(500));
    resize(socket).await?;
    let code = loop {
        tokio::select! {
            key = input.recv() => {
                let Some(key) = key else {break 0;};
                let text = key?;
                if text.contains('\x03') {break 130;}
                send(socket,json!({"type":"input","data":text})).await?;
            }
            _ = async {
                #[cfg(unix)]
                changes.recv().await;
                #[cfg(not(unix))]
                changes.tick().await;
            } => resize(socket).await?,
            event = receive(socket) => {
                match event? {
                    Event::Output {data} => output.write_all(data.as_bytes())?,
                    Event::Snapshot {session} => {
                        output.write_all(session.output.as_bytes())?;
                        if session.status != "running" {break session.exit_code.unwrap_or(1);}
                    }
                    Event::Status {session} if session.status != "running" => {
                        break session.exit_code.unwrap_or(if session.status == "stopped" {0} else {1});
                    }
                    Event::Error {message} => bail!("lab error: {message}"),
                    _ => (),
                }
                output.flush()?;
            }
        }
    };
    output.flush()?;
    drop(raw);
    if json_output {
        writeln!(io::stdout(), "{}", json!({"exit_code":code}))?;
    }
    Ok(code)
}
