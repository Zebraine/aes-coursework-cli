use crate::{
    agent::Prompt,
    cli::{AiCommand, Artifact, RunMode},
};
use crossterm::event::{
    Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M, MouseEventKind,
};

use super::{
    input::{self, Slash},
    state::{App, Effect, Job, Modal, Tab},
};

fn shift(index: &mut usize, delta: isize, length: usize) {
    *index = index
        .saturating_add_signed(delta)
        .min(length.saturating_sub(1));
}

impl App {
    fn switch(&mut self, tab: Tab, typing: bool) -> Effect {
        self.tab = tab;
        self.typing = typing;
        Effect::None
    }

    pub fn input(&mut self, event: Event) -> Effect {
        match event {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.key(k),
            Event::Paste(text)
                if self.typing && self.modal == Modal::None && self.draft.is_none() =>
            {
                self.composer.insert(&text);
                self.suggest();
                Effect::None
            }
            Event::Mouse(m) if self.modal == Modal::None => {
                match m.kind {
                    MouseEventKind::ScrollUp => self.scroll(-3),
                    MouseEventKind::ScrollDown => self.scroll(3),
                    _ => {}
                }
                Effect::None
            }
            _ => Effect::None,
        }
    }

    fn scroll(&mut self, delta: isize) {
        let (offset, delta) = match self.tab {
            Tab::Chat => (&mut self.chat_scroll, -delta),
            Tab::Files => (&mut self.file_scroll, delta),
            Tab::Runs => (&mut self.detail_scroll, delta),
        };
        *offset = offset.saturating_add_signed(delta);
    }

    pub fn interrupt(&mut self) -> Effect {
        if self.modal != Modal::None {
            self.modal = Modal::None;
        } else if self.watching() {
            return self.stop();
        } else if self.composer.text.is_empty() {
            return self.request_quit();
        } else {
            self.composer = Default::default();
        }
        Effect::None
    }

    fn key(&mut self, key: KeyEvent) -> Effect {
        use K::*;
        let ctrl = key.modifiers.contains(M::CONTROL);
        let alt = key.modifiers.contains(M::ALT);
        if key.code == Char('q') && ctrl {
            return self.request_quit();
        }
        if key.code == Char('c') && ctrl {
            return self.interrupt();
        }
        if self.modal != Modal::None {
            return self.modal_key(key);
        }
        match key.code {
            Char('r') if ctrl => return Effect::Refresh,
            Char('l') if ctrl => return Effect::Shell,
            Char('e') if ctrl && self.typing && self.draft.is_none() => return Effect::Edit,
            F(5) => return Effect::Refresh,
            F(1) if self.tab == super::state::Tab::Chat && self.typing => {
                self.modal = Modal::Help;
                return Effect::None;
            }
            F(1) => return self.switch(super::state::Tab::Chat, true),
            F(2) => return self.switch(super::state::Tab::Files, false),
            F(3) => return self.switch(super::state::Tab::Runs, false),
            Char('1') if alt => return self.switch(super::state::Tab::Chat, true),
            Char('2') if alt => return self.switch(super::state::Tab::Files, false),
            Char('3') if alt => return self.switch(super::state::Tab::Runs, false),
            PageUp | PageDown => {
                let delta = if key.code == PageUp { -6 } else { 6 };
                if self.tab == super::state::Tab::Chat
                    && key.modifiers.intersects(M::SHIFT | M::ALT)
                {
                    self.trace_scroll = self.trace_scroll.saturating_add_signed(-delta);
                } else {
                    self.scroll(delta);
                }
                return Effect::None;
            }
            _ if self.typing => return self.compose(key),
            Char('i') => return self.switch(super::state::Tab::Chat, true),
            Char('?') => self.modal = Modal::Help,
            Tab => {
                use super::state::Tab::*;
                return self.switch(
                    match self.tab {
                        Chat => Files,
                        Files => Runs,
                        Runs => Chat,
                    },
                    false,
                );
            }
            _ => return self.view(key.code),
        }
        Effect::None
    }

    fn view(&mut self, key: K) -> Effect {
        let delta = match key {
            K::Up | K::Char('k') => -1,
            K::Down | K::Char('j') => 1,
            _ => 0,
        };
        match self.tab {
            Tab::Chat => self.scroll(delta),
            Tab::Files => {
                if delta != 0 {
                    shift(&mut self.file, delta, self.files.len());
                    if self.preview.is_some() {
                        return self.preview_selected();
                    }
                }
                match key {
                    K::Left => self.file_col = self.file_col.saturating_sub(8),
                    K::Right => self.file_col = self.file_col.saturating_add(8),
                    K::Home => self.file_col = 0,
                    K::Char('d') | K::Enter => {
                        self.file_scroll = 0;
                        self.file_col = 0;
                        if self.preview.is_none() || key == K::Enter {
                            return self.preview_selected();
                        }
                        self.preview = None;
                    }
                    K::Char('a') => {
                        if let Some(path) = self.files.get(self.file).cloned() {
                            if self.pending.files.contains(&path) {
                                self.pending.files.retain(|p| p != &path);
                            } else {
                                self.add_file(&path);
                            }
                        }
                    }
                    K::Char('m') => return self.begin(Job::Mirror),
                    _ => {}
                }
            }
            Tab::Runs => {
                match key {
                    K::Char('c') => self.show_checkpoints = true,
                    K::Char('r') => self.show_checkpoints = false,
                    _ => {}
                }
                if self.show_checkpoints {
                    shift(&mut self.checkpoint, delta, self.checkpoints.len());
                    if key == K::Char('R')
                        && let Some(id) = self
                            .checkpoints
                            .get(self.checkpoint)
                            .and_then(|c| c["id"].as_str())
                    {
                        self.modal = Modal::Restore(id.into());
                    }
                } else {
                    if delta != 0 {
                        shift(&mut self.run, delta, self.runs.len());
                        self.report = None;
                        self.detail = None;
                        self.detail_scroll = 0;
                    }
                    if let Some(id) = self.selected_id().map(str::to_owned) {
                        match key {
                            K::Enter => return Effect::Detail(id),
                            K::Char('b') => return self.begin(Job::Execute(Artifact::Build, id)),
                            K::Char('s') => return self.begin(Job::Execute(Artifact::Smoke, id)),
                            K::Char('A') => self.modal = Modal::Analyze(id),
                            _ => {}
                        }
                    }
                }
            }
        }
        Effect::None
    }

    fn add_file(&mut self, path: &str) -> bool {
        if !self.pending.files.iter().any(|p| p == path) {
            if self.pending.files.len() >= 12 {
                self.notice("At most 12 open files.");
                return false;
            }
            self.pending.files.push(path.into());
        }
        true
    }

    fn compose(&mut self, key: KeyEvent) -> Effect {
        if self.draft.is_some() {
            return Effect::None;
        }
        if !self.composer.matches.is_empty() {
            let len = self.composer.matches.len();
            match key.code {
                K::Up => {
                    shift(&mut self.composer.choice, -1, len);
                    return Effect::None;
                }
                K::Down => {
                    shift(&mut self.composer.choice, 1, len);
                    return Effect::None;
                }
                K::Tab | K::Enter if key.modifiers.is_empty() => {
                    let path = self.composer.matches[self.composer.choice].clone();
                    if self.add_file(&path) {
                        self.composer.complete(&path);
                    }
                    return Effect::None;
                }
                K::Esc => {
                    self.composer.matches.clear();
                    return Effect::None;
                }
                _ => {}
            }
        }
        match key.code {
            K::Esc => self.typing = false,
            K::Enter if key.modifiers.is_empty() => return self.submit(),
            _ => {
                self.composer.edit(key);
                self.suggest();
            }
        }
        Effect::None
    }

    fn submit(&mut self) -> Effect {
        let text = self.composer.text.clone();
        if text.trim().is_empty() {
            return Effect::None;
        }
        match input::parse(&text) {
            Err(e) => {
                self.notice(e);
                Effect::None
            }
            Ok(None) => self.begin(Job::Submit(Prompt {
                text,
                open_files: self.pending.files.clone(),
                attachments: self.pending.attachments.clone(),
                mode: RunMode::ContinueSubtask,
                selection: self.pending.selection.clone(),
            })),
            Ok(Some(command)) => {
                self.composer = Default::default();
                match command {
                    Slash::Help => self.modal = Modal::Help,
                    Slash::Model => {
                        self.modal = Modal::Model;
                        self.profile = if self.ai["settings"]["managedByClass"] == true {
                            0
                        } else {
                            self.profiles
                                .iter()
                                .position(|p| p["selected"] == true)
                                .map_or(0, |i| i + 1)
                        };
                        self.set_effort();
                    }
                    Slash::Compact => return self.begin(Job::Compact),
                    Slash::Attach(path) => {
                        if self.pending.attachments.len() >= 12 {
                            self.notice("At most 12 attachments.");
                        } else {
                            self.pending.attachments.push(path.into());
                        }
                    }
                    Slash::Detach => self.pending.attachments.clear(),
                    Slash::Open(path) => {
                        self.add_file(path);
                    }
                    Slash::Unopen => self.pending.files.clear(),
                    Slash::Select(spec) => self.pending.selection = Some(spec.into()),
                    Slash::Unselect => self.pending.selection = None,
                    Slash::Execute(kind) | Slash::Analyze(kind) => {
                        let Some(id) = self
                            .current_id
                            .clone()
                            .or_else(|| self.runs.first()?.get("id")?.as_str().map(str::to_owned))
                        else {
                            self.notice("No recent runs available.");
                            return Effect::None;
                        };
                        return self.begin(if matches!(command, Slash::Analyze(_)) {
                            Job::Analyze(kind, id)
                        } else {
                            Job::Execute(kind, id)
                        });
                    }
                    Slash::Mirror => return self.begin(Job::Mirror),
                    Slash::Shell => return Effect::Shell,
                    Slash::Stop => return self.stop(),
                    Slash::Quit => return self.request_quit(),
                }
                Effect::None
            }
        }
    }

    fn modal_key(&mut self, key: KeyEvent) -> Effect {
        let modal = std::mem::take(&mut self.modal);
        if key.code == K::Esc {
            return Effect::None;
        }
        match (modal, key.code) {
            (Modal::Help, K::Char('?') | K::F(1) | K::Enter) => {}
            (Modal::Restore(id), K::Char('y' | 'Y'))
                if !key.modifiers.intersects(M::ALT | M::CONTROL) =>
            {
                return self.begin(Job::Restore(id));
            }
            (Modal::Restore(_), K::Char('n' | 'N') | K::Enter) => {}
            (Modal::Quit, K::Char('d')) => return Effect::Quit,
            (Modal::Quit, K::Char('s')) => {
                self.quit_after_stop = true;
                return self.stop();
            }
            (Modal::Analyze(id), K::Char('b')) => {
                return self.begin(Job::Analyze(Artifact::Build, id));
            }
            (Modal::Analyze(id), K::Char('s')) => {
                return self.begin(Job::Analyze(Artifact::Smoke, id));
            }
            (Modal::Model, code) => {
                self.modal = Modal::Model;
                let id = self
                    .profile
                    .checked_sub(1)
                    .and_then(|i| self.profiles.get(i))
                    .and_then(|p| p["id"].as_str())
                    .map(str::to_owned);
                let count = self.efforts().len();
                match code {
                    K::Up | K::Char('k') => shift(&mut self.profile, -1, self.profiles.len() + 1),
                    K::Down | K::Char('j') => shift(&mut self.profile, 1, self.profiles.len() + 1),
                    K::Left => shift(&mut self.effort, -1, count),
                    K::Right => shift(&mut self.effort, 1, count),
                    K::Enter => {
                        if self.profile == 0 && self.ai["classProvider"]["assignment"].is_null() {
                            self.notice("No class provider assigned.");
                        } else {
                            return self.begin(Job::Ai(AiCommand::Use {
                                profile_id: id,
                                class: self.profile == 0,
                            }));
                        }
                    }
                    K::Char('e') => {
                        return self.begin(Job::Ai(AiCommand::Effort {
                            level: self.efforts()[self.effort].into(),
                        }));
                    }
                    K::Char('t') => return self.begin(Job::Ai(AiCommand::Test { profile: id })),
                    _ => {}
                }
            }
            (other, _) => self.modal = other,
        }
        Effect::None
    }
}
