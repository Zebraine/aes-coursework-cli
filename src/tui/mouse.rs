//! Hit targets are recorded by the renderer, in paint order. An overlay
//! intercepts the mouse even on blank cells between its actions.
use crossterm::event::{
    KeyCode as K, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};

use super::state::{App, Effect, Modal, Tab};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Tab(Tab),
    Model,
    Help,
    Shell,
    Edit,
    Refresh,
    Quit,
    Stop,
    View(K),
    Chat,
    Trace,
    Prompt,
    Input(usize),
    Suggestions,
    Suggestion(usize),
    Files,
    File(usize),
    Viewer,
    List,
    Run(usize),
    Checkpoint(usize),
    Detail,
    Modal,
    ModalKey(K),
    Profile(usize),
    Effort(usize),
}

#[derive(Default)]
pub struct LayoutAreas(Vec<(Rect, Target)>);

impl LayoutAreas {
    pub fn reset(&mut self) {
        self.0.clear();
    }

    pub fn add(&mut self, rect: Rect, target: Target) {
        if !rect.is_empty() {
            self.0.push((rect, target));
        }
    }

    fn at(&self, column: u16, row: u16) -> Option<(Rect, Target)> {
        self.0
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(Position::new(column, row)))
            .copied()
    }
}

fn key(code: K) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

impl App {
    pub(super) fn mouse(&mut self, m: MouseEvent) -> Effect {
        let hit = self.areas.at(m.column, m.row);
        match m.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = m.kind == MouseEventKind::ScrollUp;
                let dir = if up { K::Up } else { K::Down };
                let delta = if up { -3 } else { 3 };
                if self.modal == Modal::Model && hit.is_some() {
                    return self.modal_key(key(dir));
                }
                if self.modal != Modal::None {
                    return Effect::None;
                }
                match hit.map(|(_, target)| target) {
                    Some(Target::Suggestions | Target::Suggestion(_)) => {
                        return self.compose(key(dir));
                    }
                    Some(Target::Chat | Target::Viewer | Target::Detail) => self.scroll(delta),
                    Some(Target::Trace) => {
                        self.trace_scroll = self.trace_scroll.saturating_add_signed(-delta)
                    }
                    Some(
                        Target::Files
                        | Target::File(_)
                        | Target::List
                        | Target::Run(_)
                        | Target::Checkpoint(_),
                    ) => return self.view(dir),
                    _ => {}
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some((area, target)) = hit else {
                    self.modal = Modal::None;
                    return Effect::None;
                };
                if self.modal != Modal::None {
                    match target {
                        Target::ModalKey(k) => return self.modal_key(key(k)),
                        Target::Profile(i) if i <= self.profiles.len() => self.profile = i,
                        Target::Effort(i) if i < self.efforts().len() => self.effort = i,
                        _ => {}
                    }
                    return Effect::None;
                }
                match target {
                    Target::Tab(tab) => return self.switch(tab, tab == Tab::Chat),
                    Target::Model => self.open_model(),
                    Target::Help => self.modal = Modal::Help,
                    Target::Shell => return Effect::Shell,
                    Target::Edit if self.draft.is_none() => return Effect::Edit,
                    Target::Refresh => return Effect::Refresh,
                    Target::Quit => return self.request_quit(),
                    Target::Stop => return self.stop(),
                    Target::View(k) => return self.view(k),
                    Target::Chat | Target::Trace => self.typing = false,
                    Target::Prompt => self.typing = true,
                    Target::Input(skip) => {
                        self.typing = true;
                        self.composer.place(
                            area.width as usize,
                            skip + (m.row - area.y) as usize,
                            (m.column - area.x) as usize,
                        );
                        self.suggest();
                    }
                    Target::Suggestion(i) if i < self.composer.matches.len() => {
                        self.composer.choice = i;
                        return self.compose(key(K::Tab));
                    }
                    Target::File(i) if i < self.files.len() => {
                        let open = self.file == i || self.preview.is_some();
                        self.file = i;
                        if open {
                            return self.preview_selected();
                        }
                    }
                    Target::Run(i) if i < self.runs.len() => {
                        self.run = i;
                        self.report = None;
                        self.detail = None;
                        self.detail_scroll = 0;
                        return self.view(K::Enter);
                    }
                    Target::Checkpoint(i) if i < self.checkpoints.len() => {
                        self.checkpoint = i;
                        self.detail_scroll = 0;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Effect::None
    }
}
