use std::io::{self, Write};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use uuid::Uuid;

use super::{Event, Socket, receive, send};

// Match complete lines, never the marker text in the PTY's echo of the command.
// Delay one newline so the separator before the end marker is not part of stdout.
struct Capture {
    start: String,
    end: String,
    pending: String,
    started: bool,
    newline: bool,
}

impl Capture {
    fn new() -> Self {
        let nonce = Uuid::new_v4();
        Self {
            start: format!("__CW_START_{nonce}__"),
            end: format!("__CW_END_{nonce}__:"),
            pending: String::new(),
            started: false,
            newline: false,
        }
    }

    fn script(&self, cmd: &str) -> String {
        // Send a single line to interactive Bash, keeping arbitrary user text out of
        // readline, history expansion and the outer shell's quoting rules.
        format!(
            r#"printf '\n{}\n'; bash -c "$(printf %s '{}' | base64 -d)" </dev/null; printf '\n{}%d\n' "$?""#,
            self.start,
            STANDARD.encode(cmd),
            self.end
        ) + "\r"
    }

    fn feed(&mut self, chunk: &str, output: &mut impl Write) -> Result<Option<u8>> {
        self.pending.push_str(chunk);
        let mut consumed = 0;
        for line in self.pending.split_inclusive('\n') {
            let Some(text) = line.strip_suffix('\n') else {
                break;
            };
            consumed += line.len();
            let text = text.strip_suffix('\r').unwrap_or(text);
            if !self.started {
                self.started = text == self.start;
                continue;
            }
            if let Some(code) = text.strip_prefix(&self.end) {
                return Ok(Some(code.parse().context("invalid lab exit code")?));
            }
            if self.newline {
                output.write_all(b"\n")?;
            }
            output.write_all(text.as_bytes())?;
            self.newline = true;
        }
        self.pending.drain(..consumed);
        ensure!(
            self.pending.len() <= 16 * 1024 * 1024,
            "lab output line too long"
        );
        output.flush()?;
        Ok(None)
    }
}

pub(super) async fn execute(socket: &mut Socket, cmd: &str, json_output: bool) -> Result<u8> {
    let mut capture = Capture::new();
    let input = json!({"type":"input","data":capture.script(cmd)});
    ensure!(
        input.to_string().len() <= 65536,
        "lab command exceeds the 64 KiB WebSocket limit"
    );
    send(socket, input).await?;
    let mut bytes = Vec::new();
    loop {
        let chunk = match receive(socket).await? {
            Event::Output { data } => data,
            Event::Snapshot { session } if session.status == "running" => session.output,
            Event::Status { session } if session.status == "running" => continue,
            Event::Snapshot { session } | Event::Status { session } => {
                bail!("lab shell {} before command completed", session.status)
            }
            Event::Error { message } => bail!("lab error: {message}"),
            Event::Resized => continue,
        };
        let code = if json_output {
            let code = capture.feed(&chunk, &mut bytes)?;
            ensure!(
                bytes.len() <= 128 * 1024 * 1024,
                "lab output exceeds 128 MiB JSON limit"
            );
            code
        } else {
            capture.feed(&chunk, &mut io::stdout().lock())?
        };
        if let Some(code) = code {
            if json_output {
                writeln!(
                    io::stdout(),
                    "{}",
                    json!({"exit_code":code,"stdout":String::from_utf8(bytes)?})
                )?;
            }
            return Ok(code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_crlf_and_arbitrary_frame_boundaries() {
        for expected in ["", "hello", "hello\n", "\n\n", "a\nb\n\n"] {
            let mut cap = Capture::new();
            let data = format!(
                "{}$ prompt\r\n{}\r\n{}\r\n{}42\r\n$ ",
                cap.script("exit 42"),
                cap.start,
                expected.replace('\n', "\r\n"),
                cap.end
            );
            let mut output = Vec::new();
            let code = data
                .chars()
                .find_map(|ch| cap.feed(&ch.to_string(), &mut output).unwrap());
            assert_eq!(code, Some(42));
            assert_eq!(output, expected.as_bytes());
        }
    }
}
