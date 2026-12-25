//! Pure UI state and effects. Only the runtime performs I/O.
use anyhow::Result;
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, time::Instant};

use super::{
    diff::{Diff, Preview},
    input::Composer,
    mouse::LayoutAreas,
};
use crate::{
    agent::{self, Prompt},
    cli::{AiCommand, Artifact},
    events::RunEvent,
};

#[derive(Default, PartialEq, Eq, Clone, Copy, Debug)]
pub enum Tab {
    #[default]
    Chat,
    Files,
    Runs,
}

#[derive(Debug, PartialEq, Eq, Default)]
pub enum Modal {
    #[default]
    None,
    Help,
    Model,
    Quit,
    Restore(String),
    Analyze(String),
}

pub enum Job {
    Submit(Prompt),
    Follow(String),
    Execute(Artifact, String),
    Analyze(Artifact, String),
    Ai(AiCommand),
    Mirror,
    Compact,
    Restore(String),
}

pub enum Effect {
    None,
    Refresh,
    Reload,
    Preview(String),
    Detail(String),
    Start(Job),
    Stop,
    Edit,
    Shell,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Resource {
    Account,
    Workspace,
    Ai,
    Profiles,
    Chat,
    Usage,
    Runs,
    Tree,
    Checkpoints,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Fetch {
    Full,
    Background,
}

pub enum UiMessage {
    Data(u64, Resource, Result<Value>),
    Diff(u64, Result<Diff>),
    Preview(String, Result<Preview>),
    Detail(String, Result<Value>),
    Event(RunEvent),
    End(Result<Finished>),
}

pub enum Finished {
    Done,
    Stopped,
    Updated(String),
    Report(String, String),
}

#[derive(Default, Clone)]
pub struct Pending {
    pub files: Vec<String>,
    pub attachments: Vec<PathBuf>,
    pub selection: Option<String>,
}

pub struct Busy {
    pub watching: bool,
    pub status: String,
    pub since: Instant,
}

#[derive(Default)]
pub struct App {
    pub areas: LayoutAreas,
    pub tab: Tab,
    pub typing: bool,
    pub modal: Modal,
    pub composer: Composer,
    pub pending: Pending,
    pub draft: Option<(String, Pending)>,
    pub account: Value,
    pub workspace: Value,
    pub ai: Value,
    pub profiles: Vec<Value>,
    pub profile: usize,
    pub effort: usize,
    pub usage: Value,
    pub history: Vec<Value>,
    // The run endpoint can finish before chat-sessions includes the new turn.
    pub recent: Vec<Value>,
    pub live: Value,
    pub trace: Vec<Value>,
    pub chat_scroll: usize,
    pub trace_scroll: usize,
    pub files: Vec<String>,
    pub file: usize,
    pub mirror_dir: Option<PathBuf>,
    pub diff: Diff,
    pub preview: Option<Preview>,
    pub file_scroll: usize,
    pub file_col: u16,
    pub runs: Vec<Value>,
    pub run: usize,
    pub checkpoints: Vec<Value>,
    pub checkpoint: usize,
    pub show_checkpoints: bool,
    pub detail: Option<Value>,
    pub report: Option<(String, String)>,
    pub detail_scroll: usize,
    pub busy: Option<Busy>,
    pub current_id: Option<String>,
    pub quit_after_stop: bool,
    pub toast: Option<(String, Instant)>,
    pub generation: u64,
    pub reads: HashMap<Resource, Fetch>,
    pub workspace_dirty: bool,
    pub attach_on_refresh: bool,
    pub tick: usize,
}

pub fn array(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn flatten(tree: &Value, out: &mut Vec<String>) {
    for node in array(tree) {
        if node["type"] == "directory" {
            flatten(&node["children"], out);
        } else if let Some(path) = node["path"].as_str() {
            out.push(path.into());
        }
    }
}

impl App {
    pub fn new(mirror_dir: Option<PathBuf>) -> Self {
        Self {
            typing: true,
            mirror_dir,
            ..Default::default()
        }
    }

    pub fn notice(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    pub fn watching(&self) -> bool {
        self.busy.as_ref().is_some_and(|b| b.watching)
    }

    pub fn request_quit(&mut self) -> Effect {
        if self.watching() {
            self.modal = Modal::Quit;
            Effect::None
        } else {
            Effect::Quit
        }
    }

    pub fn stop(&mut self) -> Effect {
        if self.watching() {
            Effect::Stop
        } else {
            self.notice("No active run to stop.");
            Effect::None
        }
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.runs.get(self.run)?.get("id")?.as_str()
    }

    pub fn efforts(&self) -> Vec<&str> {
        let levels: Vec<_> = array(&self.ai["settings"]["reasoningEffortOptions"])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if levels.is_empty() {
            vec![
                "default", "minimal", "low", "medium", "high", "xhigh", "max",
            ]
        } else {
            levels
        }
    }

    pub fn set_effort(&mut self) {
        self.effort = self
            .efforts()
            .iter()
            .position(|s| Some(*s) == self.ai["settings"]["reasoningEffort"].as_str())
            .unwrap_or(0);
    }

    pub fn suggest(&mut self) {
        self.composer.suggest(&self.files);
    }

    pub fn preview_selected(&mut self) -> Effect {
        self.file_scroll = 0;
        self.file_col = 0;
        if let Some(path) = self.files.get(self.file) {
            self.preview = Some(Preview::new("loading", "Loading…"));
            Effect::Preview(path.clone())
        } else {
            self.preview = None;
            Effect::None
        }
    }

    pub fn begin(&mut self, job: Job) -> Effect {
        if self.busy.is_some() {
            self.notice("Another operation is in progress.");
            return Effect::None;
        }
        let watching = matches!(job, Job::Submit(_) | Job::Follow(_));
        if watching {
            self.live = Value::Null;
            self.trace.clear();
            self.trace_scroll = 0;
            self.chat_scroll = 0;
            self.attach_on_refresh = false;
            self.detail = None;
            self.report = None;
        }
        let status = match &job {
            Job::Submit(prompt) => {
                self.draft = Some((prompt.text.clone(), std::mem::take(&mut self.pending)));
                self.composer = Composer::default();
                "Submitting"
            }
            Job::Follow(id) => {
                self.current_id = Some(id.clone());
                if let Some(run) = self.runs.iter().find(|run| run["id"] == *id) {
                    // The listing often includes the prompt before detail/trace arrive.
                    self.progress(agent::snapshot(run, id));
                }
                "Following"
            }
            Job::Execute(Artifact::Build, _) => "Building",
            Job::Execute(Artifact::Smoke, _) => "Smoke test",
            Job::Analyze(..) => "Analyzing",
            Job::Ai(_) => "AI request",
            Job::Mirror => "Mirroring",
            Job::Compact => "Compacting",
            Job::Restore(_) => "Restoring",
        };
        self.busy = Some(Busy {
            watching,
            status: status.into(),
            since: Instant::now(),
        });
        Effect::Start(job)
    }

    pub fn update(&mut self, msg: UiMessage) -> Effect {
        match msg {
            UiMessage::Data(generation, resource, data) if generation == self.generation => {
                let background = self.reads.remove(&resource) == Some(Fetch::Background);
                match data {
                    Ok(data) => return self.load(resource, data, background),
                    Err(err) => self.notice(format!("{resource:?}: {err:#}")),
                }
            }
            UiMessage::Diff(generation, result) if generation == self.generation => {
                self.diff = result.unwrap_or_else(|err| Diff {
                    lines: vec![format!("{err:#}").into()],
                    ..Default::default()
                });
                self.file_scroll = 0;
            }
            UiMessage::Preview(path, result)
                if self.preview.is_some() && self.files.get(self.file) == Some(&path) =>
            {
                self.preview =
                    Some(result.unwrap_or_else(|err| Preview::new("error", &format!("{err:#}"))));
            }
            UiMessage::Detail(id, result) if self.selected_id() == Some(&id) => match result {
                Ok(data) => {
                    self.detail_scroll = 0;
                    self.report = None;
                    if !self.watching() {
                        self.trace = array(&data["trace"]).to_vec();
                        self.trace_scroll = 0;
                        self.current_id = Some(id);
                    }
                    self.detail = Some(data);
                }
                Err(e) => self.notice(format!("{e:#}")),
            },
            UiMessage::Event(event) => self.event(event),
            UiMessage::End(result) => {
                self.busy = None;
                self.live = Value::Null;
                if self.modal == Modal::Quit {
                    self.modal = Modal::None;
                }
                if let Some((prompt, pending)) = self.draft.take() {
                    self.composer.set(prompt);
                    self.pending = pending;
                }
                match result {
                    Ok(Finished::Stopped) => {
                        if self.quit_after_stop {
                            return Effect::Quit;
                        }
                        self.notice("Stop requested.");
                    }
                    Ok(Finished::Done) => {}
                    Ok(Finished::Updated(message)) => self.notice(message),
                    Ok(Finished::Report(title, text)) => {
                        self.tab = Tab::Runs;
                        self.typing = false;
                        self.show_checkpoints = false;
                        self.report = Some((title, text));
                        self.detail_scroll = 0;
                    }
                    Err(e) => {
                        // Pre-submission cancellation needs no remote stop.
                        if self.quit_after_stop && e.is::<crate::events::Cancelled>() {
                            return Effect::Quit;
                        }
                        self.quit_after_stop = false;
                        self.notice(format!("{e:#}"));
                        return Effect::None;
                    }
                }
                if self.quit_after_stop {
                    return Effect::Quit;
                }
                return Effect::Reload;
            }
            _ => {} // Earlier refresh or file selection.
        }
        Effect::None
    }

    fn load(&mut self, resource: Resource, data: Value, background: bool) -> Effect {
        match resource {
            Resource::Account => self.account = data,
            Resource::Workspace => self.workspace = data["workspace"].clone(),
            Resource::Ai => {
                self.ai = data;
                self.set_effort();
            }
            Resource::Profiles => {
                self.profiles = array(&data["profiles"]).to_vec();
                self.profile = self.profile.min(self.profiles.len());
            }
            Resource::Usage => self.usage = data["contextUsage"].clone(),
            Resource::Chat => {
                self.history = array(&data["chat"]["history"]).to_vec();
                self.reconcile();
            }
            Resource::Checkpoints => {
                self.checkpoints = array(&data["checkpoints"]).to_vec();
                self.checkpoint = self
                    .checkpoint
                    .min(self.checkpoints.len().saturating_sub(1));
            }
            Resource::Tree => {
                let selected = self.files.get(self.file).cloned();
                self.files.clear();
                flatten(&data["tree"], &mut self.files);
                self.file = self
                    .files
                    .iter()
                    .position(|p| Some(p) == selected.as_ref())
                    .unwrap_or(0);
                self.suggest();
                if self.preview.is_some() {
                    return self.preview_selected();
                }
            }
            Resource::Runs => {
                let active = agent::active(&data).ok().flatten().map(str::to_owned);
                let selected = self.selected_id().map(str::to_owned);
                self.workspace_dirty |= background
                    && array(&data["runs"]).iter().any(|run| {
                        agent::terminal(run)
                            && !self
                                .runs
                                .iter()
                                .any(|old| old["id"] == run["id"] && agent::terminal(old))
                    });
                self.runs = array(&data["runs"]).to_vec();
                self.run = self
                    .runs
                    .iter()
                    .position(|r| r["id"].as_str() == selected.as_deref())
                    .unwrap_or(0);
                if (self.attach_on_refresh || background)
                    && self.busy.is_none()
                    && let Some(id) = active
                {
                    return self.begin(Job::Follow(id));
                }
            }
        }
        Effect::None
    }

    fn remember(&mut self, role: &str, id: &Value, content: &str) {
        let msg = json!({"role":role,"content":content,"runId":id});
        if let Some(old) = self
            .recent
            .iter_mut()
            .find(|m| m["role"] == role && m["runId"] == *id)
        {
            *old = msg;
        } else {
            self.recent.push(msg);
        }
        self.reconcile();
    }

    fn reconcile(&mut self) {
        // A history refresh racing Finished can contain an older partial reply
        // with the same run ID. Keep the final answer until history catches up.
        self.recent.retain(|msg| !persisted(&self.history, msg));
        self.history.retain(|item| {
            item["role"] != "assistant"
                || item["runId"].is_null()
                || !self
                    .recent
                    .iter()
                    .any(|m| m["role"] == "assistant" && m["runId"] == item["runId"])
        });
    }

    fn progress(&mut self, run: Value) {
        if (run["id"] != self.live["id"] || run["prompt"] != self.live["prompt"])
            && let Some(prompt) = run["prompt"].as_str().filter(|s| !s.trim().is_empty())
        {
            self.remember("user", &run["id"], prompt);
        }
        self.live = run;
    }

    fn event(&mut self, event: RunEvent) {
        match event {
            RunEvent::Submitted { run_id } => {
                self.current_id = Some(run_id.clone());
                if let Some((text, _)) = self.draft.take() {
                    self.progress(json!({"id":run_id,"prompt":text,"status":"created"}));
                }
            }
            RunEvent::RunProgress { run } => self.progress(run),
            RunEvent::StatusChanged { run_id, status } => {
                if self.watching() {
                    self.current_id = Some(run_id);
                }
                if let Some(b) = self.busy.as_mut() {
                    b.status = status;
                }
            }
            RunEvent::TraceStep(step) => {
                if let Some(old) = self
                    .trace
                    .iter_mut()
                    .rev()
                    .find(|s| !step["id"].is_null() && s["id"] == step["id"])
                {
                    *old = step;
                } else {
                    self.trace.push(step);
                }
            }
            RunEvent::Stopping { run_id } => self.notice(format!("Stopping {run_id}…")),
            RunEvent::MirrorProgress { phase, bytes } => {
                if let Some(b) = self.busy.as_mut() {
                    b.status = format!("Mirror {phase} · {} KiB", bytes / 1024);
                }
            }
            RunEvent::MirrorDone(report) => {
                self.mirror_dir = Some(report.dir);
                self.notice(format!(
                    "Mirror synced · {} added · {} modified · {} removed",
                    report.added, report.modified, report.deleted
                ));
            }
            RunEvent::Warning(text) | RunEvent::MirrorFailed(text) => self.notice(text),
            RunEvent::Finished { run, trace } => {
                self.live = Value::Null;
                self.trace = array(&trace).to_vec();
                if let Some(text) = answer(&run) {
                    self.remember("assistant", &run["id"], text);
                }
                self.detail = Some(json!({"run":run,"trace":trace}));
                self.detail_scroll = 0;
            }
        }
    }
}

fn persisted(history: &[Value], msg: &Value) -> bool {
    history.iter().rev().enumerate().any(|(i, server)| {
        server["role"] == msg["role"]
            && match (server["runId"].as_str(), msg["runId"].as_str()) {
                (Some(a), Some(b)) => {
                    a == b && (msg["role"] == "user" || server["content"] == msg["content"])
                }
                // Some older histories omit runId. Only match a recent turn by text.
                _ => i < 4 && server["content"] == msg["content"],
            }
    })
}

pub fn answer(run: &Value) -> Option<&str> {
    ["finalAnswerMarkdown", "responseMarkdown", "errorMessage"]
        .into_iter()
        .filter_map(|key| run[key].as_str())
        .find(|text| !text.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{Event, KeyCode as K, KeyEvent, KeyModifiers as M};
    fn key(app: &mut App, key: K) -> Effect {
        app.input(Event::Key(KeyEvent::new(key, M::NONE)))
    }
    fn ctrl(app: &mut App, c: char) -> Effect {
        app.input(Event::Key(KeyEvent::new(K::Char(c), M::CONTROL)))
    }
    fn submit(app: &mut App, text: &str) -> Effect {
        app.composer.set(text.into());
        key(app, K::Enter)
    }
    #[test]
    fn tabs_focus_help_and_paste_do_not_submit() {
        let mut app = App::new(None);
        assert!(matches!(
            app.input(Event::Paste("一\r\n二\n".into())),
            Effect::None
        ));
        assert_eq!(app.composer.text, "一\n二\n");
        key(&mut app, K::Esc);
        key(&mut app, K::Tab);
        assert_eq!(app.tab, Tab::Files);
        key(&mut app, K::F(3));
        assert_eq!(app.tab, Tab::Runs);
        key(&mut app, K::Char('?'));
        assert_eq!(app.modal, Modal::Help);
        ctrl(&mut app, 'c');
        assert_eq!(app.modal, Modal::None);
        key(&mut app, K::Char('i'));
        assert!(app.typing && app.tab == Tab::Chat);
        ctrl(&mut app, 'c');
        assert!(app.composer.text.is_empty());
        assert!(matches!(ctrl(&mut app, 'c'), Effect::Quit));
    }

    #[test]
    fn restore_requires_explicit_yes_and_pins_checkpoint() {
        let mut app = App::new(None);
        app.checkpoints = vec![json!({"id":"checkpoint1"})];
        key(&mut app, K::F(3));
        key(&mut app, K::Char('c'));
        for no in [K::Esc, K::Enter, K::Char('N')] {
            assert!(matches!(key(&mut app, K::Char('R')), Effect::None));
            assert_eq!(app.modal, Modal::Restore("checkpoint1".into()));
            assert!(matches!(key(&mut app, no), Effect::None));
            assert_eq!(app.modal, Modal::None);
            assert!(app.busy.is_none());
        }
        key(&mut app, K::Char('R'));
        app.checkpoints.clear();
        assert!(
            matches!(key(&mut app,K::Char('y')),Effect::Start(Job::Restore(id)) if id=="checkpoint1")
        );
    }

    #[test]
    fn stale_data_ignored_and_only_active_run_attaches() {
        let mut app = App::new(None);
        app.generation = 1;
        app.attach_on_refresh = true;
        let runs = json!({"runs":[{"id":"past","status":"completed"},{"id":"active","status":"planning"}]});
        assert!(matches!(
            app.update(UiMessage::Data(0, Resource::Runs, Ok(runs.clone()))),
            Effect::None
        ));
        assert!(
            matches!(app.update(UiMessage::Data(1,Resource::Runs,Ok(runs.clone()))),Effect::Start(Job::Follow(id)) if id=="active")
        );
        assert!(app.watching());
        assert!(matches!(
            app.update(UiMessage::Data(1, Resource::Runs, Ok(runs))),
            Effect::None
        ));
        app.update(UiMessage::Event(RunEvent::StatusChanged {
            run_id: "active".into(),
            status: "editing".into(),
        }));
        assert_eq!(app.busy.as_ref().unwrap().status, "editing");
        for status in ["running", "success"] {
            app.update(UiMessage::Event(RunEvent::TraceStep(
                json!({"id":"step","stepStatus":status}),
            )));
        }
        assert_eq!(app.trace.len(), 1);
        assert_eq!(app.trace[0]["stepStatus"], "success");
        app.update(UiMessage::Event(RunEvent::Finished {
            run: json!({"id":"active","finalAnswerMarkdown":"done"}),
            trace: json!([]),
        }));
        app.update(UiMessage::Data(
            1,
            Resource::Chat,
            Ok(json!({"chat":{"history":[]}})),
        ));
        assert_eq!(app.recent.last().unwrap()["content"], "done");
        app.update(UiMessage::Data(1, Resource::Chat,Ok(json!({"chat":{"history":[{"role":"assistant","runId":"active","content":"done"}]}}))));
        assert!(app.recent.is_empty());
        assert!(matches!(
            app.update(UiMessage::End(Ok(Finished::Done))),
            Effect::Reload
        ));
        assert!(!app.watching());
    }

    #[test]
    fn detach_never_requests_stop_and_stop_waits_for_completion() {
        let mut app = App::new(None);
        app.begin(Job::Follow("live".into()));
        for choice in [K::Esc, K::Char('d'), K::Char('s')] {
            assert!(matches!(ctrl(&mut app, 'q'), Effect::None));
            assert_eq!(app.modal, Modal::Quit);
            let effect = key(&mut app, choice);
            match choice {
                K::Esc => assert!(matches!(effect, Effect::None)),
                K::Char('d') => assert!(matches!(effect, Effect::Quit)),
                _ => assert!(matches!(effect, Effect::Stop)),
            }
        }
        assert!(matches!(
            app.update(UiMessage::End(Ok(Finished::Stopped))),
            Effect::Quit
        ));
    }

    #[test]
    fn reset_block_context_and_retry() {
        let mut app = App::new(None);
        assert!(matches!(submit(&mut app, "/new"), Effect::None));
        assert!(app.toast.as_ref().unwrap().0.contains(".eva_history"));
        app.files = vec!["src/main.c".into()];
        app.composer.set("@smc".into());
        app.suggest();
        key(&mut app, K::Tab);
        assert_eq!(app.composer.text, "@src/main.c ");
        submit(&mut app, "/open src/main.c");
        submit(&mut app, "/select src/main.c:1-2");
        submit(&mut app, "/attach note.txt");
        let Effect::Start(Job::Submit(prompt)) = submit(&mut app, "explain") else {
            panic!()
        };
        assert_eq!(prompt.open_files, ["src/main.c"]);
        assert_eq!(prompt.selection.as_deref(), Some("src/main.c:1-2"));
        assert_eq!(prompt.attachments, [PathBuf::from("note.txt")]);
        app.update(UiMessage::End(Err(anyhow::anyhow!("offline"))));
        assert_eq!(app.composer.text, "explain");
        assert_eq!(app.pending.files, ["src/main.c"]);
    }

    #[test]
    fn model_actions_target_profile_and_effort() {
        let mut app = App::new(None);
        app.profiles = vec![json!({"id":"personal","selected":true})];
        app.ai = json!({"settings":{"reasoningEffort":"low","reasoningEffortOptions":["low","high"]},
            "classProvider":{"assignment":{"profileName":"Class"}}});
        submit(&mut app, "/model");
        assert_eq!(app.modal, Modal::Model);
        assert!(
            matches!(key(&mut app,K::Char('t')),Effect::Start(Job::Ai(AiCommand::Test{profile:Some(id)})) if id=="personal")
        );
        app.busy = None;
        key(&mut app, K::Right);
        assert!(
            matches!(key(&mut app,K::Char('e')),Effect::Start(Job::Ai(AiCommand::Effort{level})) if level=="high")
        );
        app.busy = None;
        key(&mut app, K::Up);
        assert!(matches!(
            key(&mut app, K::Enter),
            Effect::Start(Job::Ai(AiCommand::Use { class: true, .. }))
        ));
    }
}
