mod agent;
mod api;
mod cli;
mod config;
mod lab;
mod mirror;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde_json::{Value, json};
use std::io::{self, IsTerminal};
use std::process::ExitCode;

use api::field;
use cli::{Cli, Command};
use config::State;
use lab::Operation;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    match dispatch(Cli::parse()).await {
        Ok(status) => ExitCode::from(status),
        Err(error) => {
            eprintln!("cw: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn dispatch(cli: Cli) -> Result<u8> {
    let (mut state, api) = State::load(&cli)?;
    let json_output = cli.json;
    let mut code = 0;
    let result = match cli.command {
        Command::Login(args) => return state.login(&api, args, json_output).await,
        Command::Whoami { init_workspace } => {
            let user = api.get("auth/me").await?;
            let mut status = api.get("workspace/status").await?;
            if init_workspace {
                status = api.post("workspace/initialize", json!({})).await?;
            }
            json!({"user":user,"workspace":status["workspace"]})
        }
        Command::Run(args) => return agent::run(&api, &mut state, args, json_output).await,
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
                    agent::display_trace(event);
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
            let id = agent::resolve(&api, &state, run_id.clone()).await?;
            let (action, key) = if matches!(cli.command, Command::Build { .. }) {
                ("build", "buildRun")
            } else {
                ("qemu-smoke", "qemuSmokeRun")
            };
            let result = agent::action(&api, &id, action).await?;
            code = u8::from(field(&result[key], "status")? != "success");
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
            let report = mirror::sync(&api, dir, message, &state.path).await?;
            state.config.mirror_dir = Some(report.dir.clone());
            state.save()?;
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
