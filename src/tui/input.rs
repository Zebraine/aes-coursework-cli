use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{agent, cli::Artifact};

#[derive(Default)]
pub struct Composer {
    pub text: String,
    // A byte offset at a grapheme boundary. Terminal columns are computed separately.
    cursor: usize,
    pub matches: Vec<String>,
    pub choice: usize,
}

impl Composer {
    pub fn set(&mut self, text: String) {
        *self = Self {
            cursor: text.len(),
            text,
            ..Default::default()
        };
    }

    pub fn insert(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
        // Combining marks can join the inserted text to the next grapheme.
        if self.cursor < self.text.len() {
            self.cursor = self
                .text
                .grapheme_indices(true)
                .map(|(i, _)| i)
                .find(|&i| i >= self.cursor)
                .unwrap_or(self.text.len());
        }
    }

    fn prev(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next(&self) -> usize {
        self.cursor
            + self.text[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }

    fn start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn end(&self) -> usize {
        self.cursor
            + self.text[self.cursor..]
                .find('\n')
                .unwrap_or(self.text.len() - self.cursor)
    }

    fn vertical(&mut self, up: bool) {
        let mut col = UnicodeWidthStr::width(&self.text[self.start()..self.cursor]);
        if up && self.start() > 0 {
            self.cursor = self.start() - 1;
            self.cursor = self.start();
        } else if !up && self.end() < self.text.len() {
            self.cursor = self.end() + 1;
        } else {
            return;
        }
        for ch in self.text[self.cursor..self.end()].graphemes(true) {
            let width = ch.width();
            if width > col {
                break;
            }
            self.cursor += ch.len();
            col -= width;
        }
    }

    pub fn edit(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Left => self.cursor = self.prev(),
            KeyCode::Right => self.cursor = self.next(),
            KeyCode::Home => self.cursor = self.start(),
            KeyCode::End => self.cursor = self.end(),
            KeyCode::Up => self.vertical(true),
            KeyCode::Down => self.vertical(false),
            KeyCode::Backspace => {
                let from = self.prev();
                self.text.drain(from..self.cursor);
                self.cursor = from;
            }
            KeyCode::Delete => {
                self.text.drain(self.cursor..self.next());
            }
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                self.insert("\n")
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert(&c.to_string())
            }
            _ => {}
        }
    }

    // Layout, keyboard cursor and mouse hit-testing share exactly the same
    // grapheme boundaries, tab expansion and soft wrapping.
    fn cells(&self, width: usize) -> impl Iterator<Item = (usize, usize, usize, &str)> {
        let (mut row, mut col) = (0, 0);
        self.text
            .grapheme_indices(true)
            .chain([(self.text.len(), "")])
            .map(move |(i, glyph)| {
                let glyph = if glyph == "\t" { "    " } else { glyph };
                let cells = glyph.width();
                let wrapped = col >= width.max(1) || (col > 0 && col + cells > width);
                if wrapped {
                    row += 1;
                    col = 0;
                }
                let point = (i, row, col, glyph);
                if glyph == "\n" {
                    if !wrapped {
                        row += 1;
                    }
                    col = 0;
                } else {
                    col += cells;
                }
                point
            })
    }

    /// Reserve a cell for a cursor after the last glyph.
    pub fn layout(&self, width: usize) -> (Vec<String>, usize, usize) {
        let mut lines = Vec::new();
        let mut cursor = (0, 0);
        for (i, row, col, glyph) in self.cells(width) {
            if row == lines.len() {
                lines.push(String::new());
            }
            if i == self.cursor {
                cursor = (row, col);
            }
            if glyph != "\n" {
                lines[row].push_str(glyph);
            }
        }
        (lines, cursor.0, cursor.1)
    }

    pub fn place(&mut self, width: usize, row: usize, col: usize) {
        let offset = self
            .cells(width)
            .take_while(|&(_, y, x, _)| (y, x) <= (row, col))
            .last()
            .map_or(0, |(i, _, _, _)| i);
        self.cursor = offset;
    }

    fn query(&self) -> Option<&str> {
        self.text[..self.cursor]
            .rsplit(char::is_whitespace)
            .next()?
            .strip_prefix('@')
    }

    pub fn suggest(&mut self, paths: &[String]) {
        self.choice = 0;
        self.matches.clear();
        let Some(query) = self.query() else {
            return;
        };
        let query = query.to_lowercase();
        let mut ranked = Vec::new();
        for path in paths {
            let lower = path.to_lowercase();
            let mut chars = lower.chars();
            if query.chars().all(|c| chars.any(|p| p == c)) {
                ranked.push((!lower.contains(&query), path.len(), path));
            }
        }
        ranked.sort_unstable();
        self.matches = ranked
            .into_iter()
            .take(8)
            .map(|(_, _, p)| p.clone())
            .collect();
    }

    pub fn complete(&mut self, path: &str) {
        if let Some(query) = self.query() {
            let start = self.cursor - query.len();
            self.text.drain(start..self.cursor);
            self.cursor = start;
            self.insert(&format!("{path} "));
        }
        self.matches.clear();
    }
}

pub enum Slash<'a> {
    Help,
    Model,
    Compact,
    Attach(&'a str),
    Detach,
    Open(&'a str),
    Unopen,
    Select(&'a str),
    Unselect,
    Execute(Artifact),
    Analyze(Artifact),
    Mirror,
    Shell,
    Stop,
    Quit,
}

pub fn parse(text: &str) -> Result<Option<Slash<'_>>, String> {
    let text = text.trim();
    if !text.starts_with('/') {
        return Ok(None);
    }
    let (name, arg) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let arg = arg.trim();
    if name.eq_ignore_ascii_case("/new") {
        return Err(
            "/new blocked: resetting the workspace would erase .eva_history and past sessions."
                .into(),
        );
    }
    Ok(Some(match (name, arg) {
        ("/help", "") => Slash::Help,
        ("/model", "") => Slash::Model,
        ("/compact", "") => Slash::Compact,
        ("/attach", s) if !s.is_empty() => Slash::Attach(s),
        ("/detach", "") => Slash::Detach,
        ("/open", s) if !s.is_empty() => Slash::Open(s),
        ("/unopen", "") => Slash::Unopen,
        ("/select", s) => {
            agent::selection_spec(s).map_err(|e| e.to_string())?;
            Slash::Select(s)
        }
        ("/unselect", "") => Slash::Unselect,
        ("/build", "") => Slash::Execute(Artifact::Build),
        ("/smoke", "") => Slash::Execute(Artifact::Smoke),
        ("/analyze", "build") => Slash::Analyze(Artifact::Build),
        ("/analyze", "smoke") => Slash::Analyze(Artifact::Smoke),
        ("/mirror", "") => Slash::Mirror,
        ("/shell", "") => Slash::Shell,
        ("/stop", "") => Slash::Stop,
        ("/quit", "") => Slash::Quit,
        _ => return Err("Unknown command or missing argument. See /help.".into()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn placement_tracks_graphemes_tabs_newlines_and_soft_wraps() {
        let mut input = Composer::default();
        input.insert("中文e\u{301}\n\t字");
        input.place(4, 0, 1);
        assert_eq!(input.cursor, 0);
        input.place(4, 0, 2);
        assert_eq!(&input.text[..input.cursor], "中");
        input.place(4, 1, 3);
        assert_eq!(&input.text[..input.cursor], "中文e\u{301}");
        input.place(4, 2, 3);
        assert_eq!(&input.text[..input.cursor], "中文e\u{301}\n");
        input.place(4, 3, 0);
        assert_eq!(&input.text[input.cursor..], "字");
        input.place(4, 3, 3);
        assert_eq!(input.cursor, input.text.len());
    }

    #[test]
    fn cursor_uses_terminal_cells_and_graphemes() {
        let mut input = Composer::default();
        input.insert("文e\u{301}本");
        assert_eq!(
            input.layout(4),
            (vec!["文e\u{301}".into(), "本".into()], 1, 2)
        );
        input.edit(key(KeyCode::Left));
        input.edit(key(KeyCode::Backspace));
        assert_eq!(input.text, "文本");
        assert_eq!(input.layout(10).2, 2);
        input.edit(key(KeyCode::Delete));
        input.edit(key(KeyCode::Right));
        assert_eq!(input.layout(2).1, 1);
    }

    #[test]
    fn paste_and_multiline_edit() {
        let mut input = Composer::default();
        input.insert("中文\r\nabc");
        input.edit(key(KeyCode::Up));
        assert_eq!(input.layout(10).2, 2);
        input.edit(key(KeyCode::Down));
        input.edit(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert_eq!(input.text, "中文\nab\nc");
        input.edit(key(KeyCode::Backspace));
        assert_eq!(input.text, "中文\nabc");
    }

    #[test]
    fn fuzzy_completion_only_replaces_current_query() {
        let mut input = Composer::default();
        input.insert("read @smc");
        input.suggest(&["lib.rs".into(), "src/main.c".into()]);
        assert_eq!(input.matches, ["src/main.c"]);
        input.complete("src/main.c");
        assert_eq!(input.text, "read @src/main.c ");
        assert!(input.matches.is_empty());
    }

    #[test]
    fn commands_never_forward_reset() {
        assert!(
            parse(" \n/new extra")
                .err()
                .unwrap()
                .contains(".eva_history")
        );
        assert!(parse("/select a:0").is_err());
        assert!(matches!(
            parse("/attach a b"),
            Ok(Some(Slash::Attach("a b")))
        ));
        assert!(matches!(
            parse("/analyze smoke"),
            Ok(Some(Slash::Analyze(Artifact::Smoke)))
        ));
        assert!(matches!(parse("plain text"), Ok(None)));
    }
}
