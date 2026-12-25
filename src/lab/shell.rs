use std::io::{self, IsTerminal, Read, Write};

use anyhow::{Result, bail, ensure};
use crossterm::terminal;
use serde_json::json;
#[cfg(not(unix))]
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

fn decode(carry: &mut Vec<u8>, data: &[u8]) -> Option<String> {
    carry.extend_from_slice(data);
    let len = match std::str::from_utf8(carry) {
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        _ => carry.len(),
    };
    if len == 0 {
        return None;
    }
    let text = String::from_utf8_lossy(&carry[..len]).into_owned();
    carry.drain(..len);
    Some(text)
}

// A separate nonblocking descriptor leaves stdin's flags untouched. Dropping
// this reader on shell exit immediately returns keyboard ownership to the TUI.
#[cfg(unix)]
struct Input {
    fd: tokio::io::unix::AsyncFd<std::fs::File>,
    carry: Vec<u8>,
}

#[cfg(unix)]
impl Input {
    fn open() -> io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let tty = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/dev/tty")?;
        Ok(Self {
            // SAFETY: AsyncFd takes sole ownership of the open File. It never
            // exposes a mutable handle or replaces the descriptor.
            fd: unsafe { tokio::io::unix::AsyncFd::register(tty)? },
            carry: Vec::new(),
        })
    }

    async fn recv(&mut self) -> Option<io::Result<String>> {
        let mut buf = [0; 4096];
        loop {
            let mut ready = match self.fd.readable().await {
                Ok(r) => r,
                Err(e) => return Some(Err(e)),
            };
            match ready.try_io(|fd| fd.get_ref().read(&mut buf)) {
                Err(_) => continue,
                Ok(Ok(0)) => return None,
                Ok(Ok(n)) => {
                    if let Some(text) = decode(&mut self.carry, &buf[..n]) {
                        return Some(Ok(text));
                    }
                }
                Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => continue,
                Ok(Err(e)) => return Some(Err(e)),
            }
        }
    }
}

// Keep the blocking terminal read off Tokio's blocking pool. A pending stdin read
// must not keep the runtime alive when the other end disconnects.
#[cfg(not(unix))]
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
            if let Some(text) = decode(&mut carry, &buf[..n])
                && tx.blocking_send(Ok(text)).is_err()
            {
                break;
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
    #[cfg(unix)]
    let mut input = Input::open()?;
    #[cfg(not(unix))]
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
