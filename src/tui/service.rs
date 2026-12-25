//! Background work. Read requests are independent so a slow endpoint cannot
//! delay attaching to a running agent. Mutating jobs are serialized by App.
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{path::PathBuf, time::Duration};
use tokio::sync::{mpsc, watch};

use super::{
    diff,
    state::{App, Finished, Job, Resource, UiMessage},
};
use crate::{
    agent::{self, Outcome, WatchOptions},
    ai,
    api::{Api, check_id, field},
    cli::AiCommand,
    config::State,
    events::RunContext,
    mirror,
};

#[derive(Clone)]
pub struct Service {
    pub api: Api,
    pub state: State,
    pub interval: Duration,
    pub tx: mpsc::UnboundedSender<UiMessage>,
}

impl Service {
    pub fn refresh(&self, app: &mut App, attach: bool) {
        use Resource::*;
        app.generation += 1;
        app.attach_on_refresh = attach && !app.watching();
        let generation = app.generation;
        for resource in [
            Account,
            Workspace,
            Ai,
            Profiles,
            Chat,
            Usage,
            Runs,
            Tree,
            Checkpoints,
        ] {
            let api = self.api.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let result = match resource {
                    Account => api.get("auth/me").await,
                    Workspace => api.get("workspace/status").await,
                    Ai => ai::status(&api).await,
                    Profiles => ai::execute(&api, &AiCommand::Profiles).await,
                    Chat => api.get("agent/chat-sessions").await,
                    Usage => api.get("agent/chat-sessions/context-usage").await,
                    Runs => agent::list(&api, 20).await,
                    Tree => api.get("workspace/tree").await,
                    Checkpoints => api.get("agent/checkpoints").await,
                };
                let _ = tx.send(UiMessage::Data(generation, resource, result));
            });
        }
        if let Some(root) = app.mirror_dir.clone() {
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let result = tokio::task::spawn_blocking(move || diff::read(&root))
                    .await
                    .context("Git diff worker failed")
                    .and_then(|r| r);
                let _ = tx.send(UiMessage::Diff(generation, result));
            });
        }
    }

    pub fn preview(&self, dir: Option<PathBuf>, path: String) -> tokio::task::JoinHandle<()> {
        let api = self.api.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = async {
                if let Some(root) = dir {
                    let local = path.clone();
                    if let Ok(text) =
                        tokio::task::spawn_blocking(move || diff::preview(&root, local.as_ref()))
                            .await?
                    {
                        return Ok(diff::Preview::new("mirror", &text));
                    }
                }
                let file = api.query("workspace/file", &[("path", &path)]).await?;
                Ok(diff::Preview::new("server", field(&file, "content")?))
            }
            .await;
            let _ = tx.send(UiMessage::Preview(path, result));
        })
    }

    pub fn detail(&self, id: String) {
        let api = self.api.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = async { agent::trace(&api, check_id(&id)?).await }.await;
            let _ = tx.send(UiMessage::Detail(id, result));
        });
    }

    pub fn start(&self, job: Job, dir: Option<PathBuf>) -> watch::Sender<bool> {
        let (ctx, mut events, cancel) = RunContext::channel();
        let mut service = self.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let work = service.execute(job, dir, &ctx);
            tokio::pin!(work);
            let outcome = loop {
                tokio::select! {
                    Some(event)=events.recv()=>{let _=tx.send(UiMessage::Event(event));}
                    result=&mut work=>break result,
                }
            };
            // Do not let completion overtake the last trace, mirror or warning event.
            while let Ok(event) = events.try_recv() {
                let _ = tx.send(UiMessage::Event(event));
            }
            let _ = tx.send(UiMessage::End(outcome));
        });
        cancel
    }

    async fn execute(
        &mut self,
        job: Job,
        dir: Option<PathBuf>,
        ctx: &RunContext,
    ) -> Result<Finished> {
        let api = &self.api;
        let options = WatchOptions {
            interval: self.interval,
            mirror_dir: dir.clone(),
            detach_on_interrupt: false,
        };
        let outcome = match job {
            Job::Submit(prompt) => agent::run(api, &mut self.state, prompt, options, ctx).await?,
            Job::Follow(id) => agent::follow(api, &mut self.state, Some(id), options, ctx).await?,
            Job::Execute(kind, id) => {
                let payload = kind
                    .execute(api, &self.state, Some(id.clone()), ctx)
                    .await?;
                let artifact = &payload[kind.key()];
                let status = field(artifact, "status")?;
                let log = [
                    "logSummaryMarkdown",
                    "outputSummaryMarkdown",
                    "log",
                    "output",
                ]
                .into_iter()
                .filter_map(|key| artifact[key].as_str())
                .find(|s| !s.is_empty())
                .unwrap_or("No output returned.");
                let text = format!("Run {id}\n{} · {status}\n\n{log}", kind.key());
                return Ok(Finished::Report(
                    format!("{} · {status} · {id}", kind.key()),
                    text,
                ));
            }
            Job::Analyze(kind, id) => {
                let payload = kind
                    .analyze(api, &self.state, None, Some(id.clone()))
                    .await?;
                let text = field(&payload[kind.key()], "analysisMarkdown")?.to_owned();
                return Ok(Finished::Report(
                    format!("Analysis · {} · {id}", kind.key()),
                    text,
                ));
            }
            Job::Compact => {
                api.post("agent/chat-sessions/compact", json!({"mode":"work"}))
                    .await?;
                return Ok(Finished::Updated("Conversation compacted.".into()));
            }
            Job::Restore(id) => {
                api.post("agent/checkpoints/restore", json!({"checkpointId":id}))
                    .await?;
                if let Some(dir) = dir {
                    let sync = mirror::sync(
                        api,
                        dir,
                        Some(format!("Restore checkpoint {id}")),
                        &self.state.path,
                        ctx,
                    )
                    .await;
                    if let Err(err) = sync {
                        // The restore already succeeded. Reload remote data even if
                        // the local review copy could not be brought up to date.
                        return Ok(Finished::Updated(format!(
                            "Checkpoint restored, mirror sync failed: {err:#}"
                        )));
                    }
                }
                return Ok(Finished::Updated(format!("Restored checkpoint {id}.")));
            }
            Job::Mirror => {
                let dir = dir.unwrap_or_else(|| PathBuf::from("cw-mirror"));
                mirror::sync(
                    api,
                    dir,
                    Some("Sync Courseworks workspace".into()),
                    &self.state.path,
                    ctx,
                )
                .await?;
                return Ok(Finished::Done);
            }
            Job::Ai(command) => {
                let result = ai::execute(api, &command).await?;
                let text = match command {
                    AiCommand::Test { .. } => format!(
                        "{} ms · {}",
                        result["latencyMs"],
                        result["message"]
                            .as_str()
                            .or_else(|| result["error"].as_str())
                            .unwrap_or("Test finished")
                    ),
                    AiCommand::Effort { .. } => {
                        format!("Effort: {}", field(&result["settings"], "reasoningEffort")?)
                    }
                    _ => "Selected AI provider.".into(),
                };
                return Ok(Finished::Updated(text));
            }
        };
        Ok(match outcome {
            Outcome::Interrupted(result) if result["stopped"] == false => {
                bail!("Could not confirm stop: {}", result["error"])
            }
            Outcome::Interrupted(_) => Finished::Stopped,
            Outcome::Command(_) => {
                Finished::Updated("Server handled command without a run.".into())
            }
            Outcome::Completed { .. } => Finished::Done,
        })
    }
}
