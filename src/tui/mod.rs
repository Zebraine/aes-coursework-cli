mod controls;
mod diff;
mod input;
mod mouse;
mod service;
mod state;
#[cfg(test)]
mod tests;
mod ui;

use anyhow::{Context, Result, ensure};
use crossterm::{
    cursor::Show,
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, EventStream, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use futures_util::StreamExt;
use ratatui::{Terminal, backend::CrosstermBackend};
use std::{
    io::{self, Write},
    panic,
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::sync::mpsc;

use self::{
    service::Service,
    state::{App, Effect},
};
use crate::{api::Api, config::State, lab};

type Hook = Arc<dyn Fn(&panic::PanicHookInfo<'_>) + Send + Sync>;

struct TerminalGuard {
    active: Arc<AtomicBool>,
    previous: Hook,
    panicked: Arc<tokio::sync::Notify>,
}

fn restore(active: &AtomicBool) {
    if active.swap(false, Ordering::SeqCst) {
        let _ = execute!(
            io::stdout(),
            Show,
            DisableMouseCapture,
            DisableBracketedPaste,
            LeaveAlternateScreen
        );
        let _ = disable_raw_mode();
    }
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        let previous: Hook = panic::take_hook().into();
        let active = Arc::new(AtomicBool::new(false));
        let panicked = Arc::new(tokio::sync::Notify::new());
        let guard = Self {
            active: active.clone(),
            previous: previous.clone(),
            panicked: panicked.clone(),
        };
        panic::set_hook(Box::new(move |info| {
            restore(&active);
            panicked.notify_one();
            previous(info);
        }));
        guard.resume()?;
        Ok(guard)
    }

    fn resume(&self) -> io::Result<()> {
        self.active.store(true, Ordering::SeqCst);
        enable_raw_mode()?;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableBracketedPaste,
            EnableMouseCapture
        )
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore(&self.active);
        if !std::thread::panicking() {
            let previous = self.previous.clone();
            panic::set_hook(Box::new(move |info| previous(info)));
        }
    }
}

fn editor(prompt: String) -> Result<String> {
    let command = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "vi".into());
    let args = shlex::split(&command).context("Invalid editor command")?;
    let (program, args) = args.split_first().context("Empty editor command")?;
    let mut file = NamedTempFile::with_suffix(".md")?;
    file.write_all(prompt.as_bytes())?;
    file.flush()?;
    let status = Command::new(program)
        .args(args)
        .arg(file.path())
        .status()
        .with_context(|| format!("Could not open {program}"))?;
    ensure!(
        status.success(),
        "Editor exited with {status}. Draft unchanged."
    );
    Ok(std::fs::read_to_string(file.path())?.replace("\r\n", "\n"))
}

async fn suspend(service: &Service, app: &mut App, shell: bool) -> Result<()> {
    if shell {
        lab::run(&service.api, lab::Operation::Shell, false).await?;
    } else {
        let prompt = app.composer.text.clone();
        let text = tokio::task::spawn_blocking(move || editor(prompt)).await??;
        app.composer.set(text);
        app.suggest();
    }
    Ok(())
}

#[cfg(unix)]
async fn terminated() -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut hup = signal(SignalKind::hangup())?;
    tokio::select! { _=term.recv()=>{}, _=hup.recv()=>{} }
    Ok(())
}
#[cfg(not(unix))]
async fn terminated() -> io::Result<()> {
    std::future::pending().await
}

// Mouse capture also reports every pointer movement. Only redraw for events
// that can change the display.
async fn next_input(input: &mut EventStream) -> Result<Event> {
    loop {
        let event = input.next().await.context("terminal input closed")??;
        if !matches!(&event,Event::Mouse(m) if m.kind==MouseEventKind::Moved) {
            return Ok(event);
        }
    }
}

pub async fn run(
    api: Api,
    state: State,
    dir: Option<PathBuf>,
    interval: Duration,
    idle_refresh: Duration,
) -> Result<()> {
    let mut app = App::new(dir.or_else(|| state.config.mirror_dir.clone()));
    let (tx, mut messages) = mpsc::unbounded_channel();
    let service = Service {
        api,
        state,
        interval,
        tx,
    };
    let guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut input = EventStream::new();
    let mut cancel: Option<tokio::sync::watch::Sender<bool>> = None;
    let mut preview: Option<tokio::task::JoinHandle<()>> = None;
    let termination = terminated();
    tokio::pin!(termination);
    service.refresh(&mut app, true);
    // Keep the deadline across redraws, user input and incoming trace events.
    let mut sync_period = idle_refresh;
    let sync = tokio::time::sleep(sync_period);
    tokio::pin!(sync);
    loop {
        let period = if app.watching() {
            Duration::from_secs(3)
        } else {
            idle_refresh
        };
        if period != sync_period {
            sync_period = period;
            sync.set(tokio::time::sleep(period));
        }
        if app
            .toast
            .as_ref()
            .is_some_and(|(_, time)| time.elapsed() >= Duration::from_secs(6))
        {
            app.toast = None;
        }
        terminal.draw(|frame| ui::render(frame, &mut app))?;
        let effect = tokio::select! {
            event=next_input(&mut input)=>app.input(event?),
            Some(msg)=messages.recv()=> {
                let mut effect=app.update(msg);
                for _ in 0..128 {
                    if !matches!(effect,Effect::None) { break; }
                    let Ok(msg)=messages.try_recv() else { break; };
                    effect=app.update(msg);
                }
                service.refresh_workspace_if_needed(&mut app);
                effect
            }
            signal=&mut termination=>{signal?;break;}
            _=guard.panicked.notified()=>anyhow::bail!("A TUI worker panicked"),
            signal=tokio::signal::ctrl_c()=>{signal?;app.interrupt()}
            _=&mut sync, if !sync_period.is_zero() => {
                service.poll_sync(&mut app);
                sync.set(tokio::time::sleep(sync_period));
                Effect::None
            }
            _=tokio::time::sleep(Duration::from_millis(125)),if app.busy.is_some() || app.toast.is_some()=>{
                app.tick=app.tick.wrapping_add(1);
                Effect::None
            }
        };
        match effect {
            Effect::None => {}
            Effect::Quit => break,
            Effect::Stop => {
                if let Some(sender) = &cancel {
                    sender.send_replace(true);
                }
            }
            Effect::Refresh | Effect::Reload => {
                sync.set(tokio::time::sleep(sync_period));
                service.refresh(&mut app, matches!(effect, Effect::Refresh))
            }
            Effect::Detail(id) => service.detail(id),
            Effect::Preview(path) => {
                if let Some(handle) = preview.take() {
                    handle.abort();
                }
                preview = Some(service.preview(app.mirror_dir.clone(), path));
            }
            Effect::Start(job) => cancel = Some(service.start(job, app.mirror_dir.clone())),
            Effect::Edit | Effect::Shell => {
                // Drop the event reader *before* switching screens or handing off stdin.
                drop(input);
                restore(&guard.active);
                let shell = matches!(effect, Effect::Shell);
                let result = suspend(&service, &mut app, shell).await;
                guard.resume()?;
                // Fullscreen resize invalidates the back buffer without issuing
                // a cursor-position query, which can eat keys on a PTY.
                terminal.resize(terminal.size()?.into())?;
                input = EventStream::new();
                if let Err(err) = result {
                    app.notice(format!("{err:#}"));
                }
                if shell {
                    service.refresh(&mut app, true);
                }
            }
        }
    }
    Ok(())
}
