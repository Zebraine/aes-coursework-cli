mod agent;
mod ai;
mod api;
mod cli;
mod config;
mod doctor;
mod events;
mod lab;
mod mirror;
mod render;
mod tui;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde_json::{Value, json};
use std::io::{self, IsTerminal, Read};
use std::process::ExitCode;
use std::time::Duration;

use api::field;
use cli::{AiCommand, Artifact, Cli, Command};
use config::State;
use lab::Operation;

#[tokio::main(worker_threads = 2)]
async fn main() -> ExitCode {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    match dispatch(Cli::parse()).await {
        Ok(status) => ExitCode::from(status),
        Err(error) if error.is::<events::Cancelled>() => ExitCode::from(130),
        Err(error) => {
            eprintln!("cw: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn watch_options(
    watch: cli::Watch,
    state: &State,
    detach_on_interrupt: bool,
) -> agent::WatchOptions {
    let mirror_dir = if watch.no_mirror {
        None
    } else {
        watch.mirror_dir.or_else(|| state.config.mirror_dir.clone())
    };
    agent::WatchOptions {
        interval: Duration::from_millis(watch.poll_ms),
        mirror_dir,
        detach_on_interrupt,
    }
}

async fn logout(state: &mut State, api: &api::Api, all: bool) -> Result<Value> {
    let warning = if api.has_token() {
        match tokio::time::timeout(Duration::from_secs(15), api.post_no_content("auth/logout"))
            .await
        {
            Ok(Ok(())) => None,
            Ok(Err(err)) => Some(format!("{err:#}")),
            Err(_) => Some("server logout timed out".to_owned()),
        }
    } else {
        Some("no token available for server logout".into())
    };
    state.clear_account(all)?;
    if let Some(message) = &warning {
        eprintln!("Warning: {message}. Cleared the local account.");
    }
    Ok(
        json!({"server_logout":warning.is_none(),"local_cleared":true,"config_removed":all,"warning":warning}),
    )
}

fn show_doctor(report: doctor::Report, json_output: bool) -> u8 {
    if json_output {
        println!("{}", json!(report));
    } else {
        report.display();
    }
    u8::from(!report.ok)
}

async fn dispatch(cli: Cli) -> Result<u8> {
    let json_output = cli.json;
    if matches!(cli.command, Command::Tui { .. }) {
        ensure!(
            !json_output,
            "cw tui is interactive and does not support --json"
        );
        ensure!(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            "cw tui requires an interactive TTY on stdin and stdout"
        );
    }
    let (mut state, api) = match State::load(&cli) {
        Err(err) if matches!(cli.command, Command::Doctor) => {
            return Ok(show_doctor(
                doctor::Report::unavailable(format!("{err:#}")),
                json_output,
            ));
        }
        result => result?,
    };
    let mut code = 0;
    let result = match cli.command {
        Command::Tui {
            mirror_dir,
            poll_ms,
            refresh_secs,
        } => {
            tui::run(
                api,
                state,
                mirror_dir,
                Duration::from_millis(poll_ms),
                Duration::from_secs(refresh_secs),
            )
            .await?;
            return Ok(0);
        }
        Command::Login(args) => return state.login(&api, args, json_output).await,
        Command::Logout { all } => logout(&mut state, &api, all).await?,
        Command::Doctor => {
            return Ok(show_doctor(
                doctor::diagnose(&api, state.config.mirror_dir).await,
                json_output,
            ));
        }
        Command::Ai { command } => {
            let command = command.unwrap_or(AiCommand::Status);
            let result = ai::execute(&api, &command).await?;
            if let AiCommand::Effort { level } = &command
                && let Some(actual) = result["settings"]["reasoningEffort"].as_str()
                && actual != level
            {
                eprintln!("Warning: requested {level}, AES returned {actual}.");
            }
            code = u8::from(result["ok"] == false);
            if !json_output {
                ai::display(&command, &result)?;
                return Ok(code);
            }
            result
        }
        Command::Whoami { init_workspace } => {
            let user = api.get("auth/me").await?;
            let mut status = api.get("workspace/status").await?;
            if init_workspace {
                status = api.post("workspace/initialize", json!({})).await?;
            }
            json!({"user":user,"workspace":status["workspace"]})
        }
        Command::Run(args) => {
            let text = if let Some(prompt) = args.prompt {
                prompt
            } else if let Some(path) = args.file {
                tokio::fs::read_to_string(&path)
                    .await
                    .with_context(|| format!("cannot read {}", path.display()))?
            } else {
                let mut input = String::new();
                io::stdin().read_to_string(&mut input)?;
                input
            };
            let prompt = agent::Prompt {
                text,
                attachments: args.attach,
                open_files: args.open_file,
                mode: args.run_mode,
                selection: args.selection,
            };
            let options = watch_options(args.watch, &state, false);
            let result = render::drive(|ctx| async move {
                agent::run(&api, &mut state, prompt, options, &ctx).await
            })
            .await?;
            return render::answer(result, json_output);
        }
        Command::Follow {
            run_id,
            watch,
            detach_on_interrupt,
        } => {
            let options = watch_options(watch, &state, detach_on_interrupt);
            let result = render::drive(|ctx| async move {
                agent::follow(&api, &mut state, run_id, options, &ctx).await
            })
            .await?;
            return render::answer(result, json_output);
        }
        Command::Runs { limit } => {
            let result = agent::list(&api, limit).await?;
            if !json_output {
                for run in result["runs"].as_array().context("missing runs")? {
                    let prompt = run["prompt"]
                        .as_str()
                        .unwrap_or_default()
                        .lines()
                        .next()
                        .unwrap_or_default();
                    println!(
                        "{}  {:<18} {}",
                        field(run, "id")?,
                        field(run, "status")?,
                        prompt.chars().take(90).collect::<String>()
                    );
                }
                return Ok(0);
            }
            result
        }
        Command::Trace { run_id } => {
            let id = agent::resolve(&api, &state, run_id).await?;
            let result = agent::trace(&api, &id).await?;
            if !json_output {
                for event in result["trace"].as_array().context("missing trace")? {
                    render::trace(event);
                }
                println!("{}", serde_json::to_string_pretty(&result["run"])?);
                return Ok(0);
            }
            result
        }
        Command::Stop { run_id } => {
            let id = agent::resolve(&api, &state, run_id).await?;
            agent::action(&api, &id, "stop").await?
        }
        Command::Build { ref run_id } | Command::Smoke { ref run_id } => {
            let kind = if matches!(cli.command, Command::Build { .. }) {
                Artifact::Build
            } else {
                Artifact::Smoke
            };
            let result = render::drive(|ctx| async move {
                kind.execute(&api, &state, run_id.clone(), &ctx).await
            })
            .await?;
            code = u8::from(field(&result[kind.key()], "status")? != "success");
            result
        }
        Command::Analyze {
            kind,
            artifact_id,
            run,
        } => {
            let result = kind.analyze(&api, &state, artifact_id, run).await?;
            if !json_output {
                println!("{}", field(&result[kind.key()], "analysisMarkdown")?);
                return Ok(0);
            }
            result
        }
        Command::Context => {
            let chat = api.get("agent/chat-sessions").await?;
            let usage = api.get("agent/chat-sessions/context-usage").await?;
            let task = api.get("agent/course-task").await?;
            json!({"chat":chat["chat"],"contextUsage":usage["contextUsage"],"courseTask":task["courseTask"]})
        }
        Command::Compact => {
            api.post("agent/chat-sessions/compact", json!({"mode":"work"}))
                .await?
        }
        Command::Checkpoints => api.get("agent/checkpoints").await?,
        Command::Restore { checkpoint_id, yes } => {
            if !yes {
                ensure!(
                    io::stdin().is_terminal(),
                    "restore replaces workspace content, pass --yes to confirm"
                );
                let answer = config::prompt(&format!(
                    "Restore {checkpoint_id} and replace current server files? [y/N] "
                ))?;
                ensure!(
                    matches!(answer.to_lowercase().as_str(), "y" | "yes"),
                    "cancelled"
                );
            }
            api.post(
                "agent/checkpoints/restore",
                json!({"checkpointId":checkpoint_id}),
            )
            .await?
        }
        Command::Tree => {
            let result = api.get("workspace/tree").await?;
            if !json_output {
                print_tree(&result["tree"])?;
                return Ok(0);
            }
            result
        }
        Command::Cat { remote_path } => {
            let result = api
                .query("workspace/file", &[("path", remote_path.as_str())])
                .await?;
            if !json_output {
                print!("{}", field(&result, "content")?);
                return Ok(0);
            }
            result
        }
        Command::Mirror {
            dir,
            no_commit,
            message,
        } => {
            let dir = dir
                .or_else(|| state.config.mirror_dir.clone())
                .unwrap_or_else(|| "cw-mirror".into());
            let message = (!no_commit)
                .then(|| message.unwrap_or_else(|| "Sync Courseworks workspace".into()));
            let path = &state.path;
            let report =
                render::drive(
                    |ctx| async move { mirror::sync(&api, dir, message, path, &ctx).await },
                )
                .await?;
            state.config.mirror_dir = Some(report.dir.clone());
            state.save_async().await?;
            json!(report)
        }
        Command::Shell => return lab::run(&api, Operation::Shell, json_output).await,
        Command::LabExec { cmd, timeout } => {
            return lab::run(
                &api,
                Operation::Exec {
                    cmd,
                    seconds: timeout,
                },
                json_output,
            )
            .await;
        }
        Command::VncProxy {
            bind,
            port,
            session_id,
        } => {
            return lab::run(
                &api,
                Operation::Vnc {
                    bind,
                    port,
                    session_id,
                },
                json_output,
            )
            .await;
        }
    };
    if json_output {
        println!("{result}");
    } else {
        println!("{}", serde_json::to_string_pretty(&result)?);
    }
    Ok(code)
}

fn print_tree(nodes: &Value) -> Result<()> {
    for node in nodes.as_array().context("missing file tree")? {
        let path = field(node, "path")?;
        if node["type"] == "directory" {
            println!("{path}/");
            print_tree(&node["children"])?;
        } else {
            println!("{path}");
        }
    }
    Ok(())
}
