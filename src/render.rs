//! CLI adapter for asynchronous service events.
use anyhow::{Context, Result};
use serde_json::Value;
use tokio::signal;

use crate::agent::Outcome;
use crate::events::{RunContext, RunEvent};

pub fn trace(event: &Value) {
    eprintln!(
        "[{}] {}",
        event["stepStatus"].as_str().unwrap_or("?"),
        event["stepName"].as_str().unwrap_or("?")
    );
    for key in [
        "inputSummaryMarkdown",
        "outputSummaryMarkdown",
        "errorMarkdown",
    ] {
        if let Some(summary) = event[key].as_str().filter(|s| !s.is_empty()) {
            eprintln!("{summary}");
        }
    }
}

fn render(event: RunEvent) {
    match event {
        RunEvent::Submitted { run_id } => eprintln!("Run {run_id}"),
        RunEvent::RunProgress { .. } => {} // The CLI prints the final answer once.
        RunEvent::TraceStep(step) => trace(&step),
        RunEvent::StatusChanged { run_id, status } => eprintln!("Run {run_id} {status}"),
        RunEvent::Stopping { run_id } => eprintln!("Stopping run {run_id}"),
        RunEvent::MirrorProgress { phase, bytes } => eprintln!("Mirror {phase} ({bytes} bytes)"),
        RunEvent::MirrorDone(report) => eprintln!(
            "{}: {} files, {} added, {} modified, {} deleted",
            report.dir.display(),
            report.files,
            report.added,
            report.modified,
            report.deleted
        ),
        RunEvent::MirrorFailed(error) => eprintln!("Mirror failed: {error}"),
        RunEvent::Warning(message) => eprintln!("Warning: {message}"),
        RunEvent::Finished { run, trace } => {
            if let Some(error) = run["errorMessage"].as_str() {
                eprintln!("{error}");
            }
            if trace.as_array().is_some_and(Vec::is_empty) {
                eprintln!("No trace events recorded.");
            }
        }
    }
}

pub async fn drive<T, F>(start: impl FnOnce(RunContext) -> F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let (ctx, mut events, cancel) = RunContext::channel();
    let work = start(ctx);
    let signal = signal::ctrl_c();
    tokio::pin!(work, signal);
    let mut listening = true;
    loop {
        tokio::select! {
            signal = &mut signal, if listening => {
                listening = false;
                match signal {
                    Ok(()) => {cancel.send_replace(true);}
                    Err(err) => eprintln!("Warning: cannot listen for Ctrl+C: {err}"),
                }
            }
            Some(event) = events.recv() => render(event),
            result = &mut work => {
                while let Ok(event) = events.try_recv() {render(event);}
                return result;
            }
        }
    }
}

pub fn answer(outcome: Outcome, json_output: bool) -> Result<u8> {
    let (payload, code) = match outcome {
        Outcome::Completed { payload, failed } => (payload, u8::from(failed)),
        Outcome::Interrupted(payload) => (payload, 130),
        Outcome::Command(payload) => (payload, 1),
    };
    if json_output {
        println!("{payload}");
    } else if code != 130 {
        if let Some(command) = payload.get("command") {
            println!(
                "{}",
                command["markdown"]
                    .as_str()
                    .context("missing command markdown")?
            );
        } else if let Some(answer) = payload["run"]["finalAnswerMarkdown"]
            .as_str()
            .or_else(|| payload["run"]["responseMarkdown"].as_str())
        {
            println!("{answer}");
        }
    }
    Ok(code)
}
