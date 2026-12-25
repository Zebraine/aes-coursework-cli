use ratatui::{
    Frame,
    layout::{
        Constraint::{Length, Min, Percentage},
        Layout, Rect,
    },
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph, Wrap},
};
use serde_json::Value;

use super::state::{App, Modal, Tab, answer};

const ACCENT: Color = Color::Cyan;
const MUTED: Color = Color::DarkGray;
const SELECT: Color = Color::Indexed(24);

fn text(v: &Value) -> &str {
    v.as_str().filter(|s| !s.is_empty()).unwrap_or("—")
}
fn count(v: &Value) -> String {
    match v.as_u64() {
        Some(n) if n >= 1000 => format!("{:.1}k", n as f64 / 1000.0).replace(".0k", "k"),
        Some(n) => n.to_string(),
        None => "—".into(),
    }
}

fn panel(f: &mut Frame, area: Rect, title: impl Into<String>, active: bool) -> Rect {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if active { ACCENT } else { MUTED })
        .title(
            format!(" {} ", title.into())
                .bold()
                .fg(if active { ACCENT } else { Color::White }),
        );
    let inner = block.inner(area);
    f.render_widget(block, area);
    inner
}

fn header(f: &mut Frame, app: &App, area: Rect) {
    let [account, provider, tabs] = Layout::vertical([Length(1); 3]).areas(area);
    let user = &app.account;
    let class = [
        &user["currentClass"]["className"],
        &user["inviteCode"]["className"],
        &user["className"],
    ]
    .into_iter()
    .find_map(Value::as_str)
    .unwrap_or("—");
    let status = if let Some(b) = &app.busy {
        let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'][app.tick % 10];
        format!(
            " {spinner} {} · {}s ",
            b.status,
            b.since.elapsed().as_secs()
        )
        .yellow()
    } else {
        " ● Idle ".to_string().green()
    };
    let [left, right] =
        Layout::horizontal([Min(1), Length((status.width() as u16).min(area.width / 2))])
            .areas(account);
    f.render_widget(
        Line::from(vec![
            " cw ".black().on_cyan().bold(),
            format!("  {}  ·  {class}  ", text(&user["email"])).into(),
            text(&app.workspace["status"]).dark_gray(),
        ]),
        left,
    );
    f.render_widget(status.bold(), right);

    let s = &app.ai["settings"];
    let remaining = &app.ai["classProvider"]["assignment"]["quotaStatus"]["remainingTokens"];
    let usage = &app.usage;
    let pct = usage["percent"]
        .as_f64()
        .map_or("—".to_owned(), |p| format!("{p:.0}%"));
    let ctx = format!(
        " Ctx {pct} ({}/{}) ",
        count(&usage["tokens"]),
        count(&usage["contextWindow"])
    );
    let [left, right] = Layout::horizontal([Min(1), Length(ctx.len() as u16)]).areas(provider);
    let mut ai = vec![
        " AI ".cyan(),
        text(&s["model"]).bold(),
        format!(" · {}", text(&s["reasoningEffort"])).into(),
    ];
    if !remaining.is_null() {
        ai.push(format!(" · {} left", count(remaining)).yellow());
    }
    f.render_widget(Line::from(ai), left);
    f.render_widget(ctx.cyan(), right);
    let mut items = vec![];
    for (tab, name) in [
        (Tab::Chat, " F1  Chat & Trace "),
        (Tab::Files, " F2  Diff & Files "),
        (Tab::Runs, " F3  Runs & Checkpoints "),
    ] {
        items.push(if app.tab == tab {
            name.black().on_cyan().bold()
        } else {
            name.gray()
        });
        items.push(" ".into());
    }
    f.render_widget(Line::from(items), tabs);
}

fn markdown<'a>(out: &mut Vec<Line<'a>>, body: &'a str) {
    let mut code = false;
    for line in body.lines() {
        let trimmed = line.trim_start();
        let styled = if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            code = !code;
            line.dark_gray()
        } else if code {
            line.green()
        } else if trimmed.starts_with('#') {
            line.cyan().bold()
        } else if trimmed.starts_with('>') {
            line.italic().gray()
        } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            line.yellow()
        } else {
            line.into()
        };
        out.push(Line::from(styled));
    }
}

fn trace_step<'a>(out: &mut Vec<Line<'a>>, step: &'a Value) {
    let status = text(&step["stepStatus"]);
    let status = match status {
        "success" | "completed" => status.green(),
        "failed" | "error" => status.red(),
        _ => status.yellow(),
    };
    out.push(Line::from(vec![
        status,
        "  ".into(),
        text(&step["stepName"]).bold(),
    ]));
    for key in [
        "inputSummaryMarkdown",
        "outputSummaryMarkdown",
        "errorMarkdown",
    ] {
        if let Some(s) = step[key].as_str() {
            markdown(out, s);
        }
    }
    out.push(Line::default());
}

fn paragraph(f: &mut Frame, area: Rect, lines: Vec<Line<'_>>, scroll: &mut usize, tail: bool) {
    let view = Paragraph::new(lines).wrap(Wrap { trim: false });
    let max = view
        .line_count(area.width)
        .saturating_sub(area.height as usize);
    *scroll = (*scroll).min(max);
    let offset = if tail { max - *scroll } else { *scroll };
    f.render_widget(view.scroll((offset.min(u16::MAX as usize) as u16, 0)), area);
}

fn timeline(f: &mut Frame, app: &mut App, area: Rect) {
    let [chat, trace] = if area.width >= 110 {
        Layout::horizontal([Percentage(65), Percentage(35)]).areas(area)
    } else {
        Layout::vertical([Percentage(60), Percentage(40)]).areas(area)
    };
    let chat = panel(f, chat, "Conversation", !app.typing);
    let trace = panel(
        f,
        trace,
        format!("Trace · {}", app.current_id.as_deref().unwrap_or("no run")),
        app.watching(),
    );
    let mut lines = Vec::new();
    // A history entry always occupies at least two rows. Avoid formatting the
    // whole session when the user is following the tail.
    let take = app.chat_scroll + chat.height as usize + 2;
    for item in app
        .history
        .iter()
        .chain(&app.recent)
        .skip((app.history.len() + app.recent.len()).saturating_sub(take))
    {
        let user = item["role"] == "user";
        lines.push(Line::from(if user {
            "You".cyan().bold()
        } else {
            "Courseworks".green().bold()
        }));
        markdown(&mut lines, text(&item["content"]));
        lines.push(Line::default());
    }
    if lines.is_empty() {
        lines.push(
            "Write a prompt below. Use @ for files or /help for shortcuts."
                .dark_gray()
                .into(),
        );
    }
    paragraph(f, chat, lines, &mut app.chat_scroll, true);
    let mut lines = Vec::new();
    let take = app.trace_scroll + trace.height as usize + 2;
    for step in app.trace.iter().skip(app.trace.len().saturating_sub(take)) {
        trace_step(&mut lines, step);
    }
    if lines.is_empty() {
        lines.push("Trace steps appear here.".dark_gray().into());
    }
    paragraph(f, trace, lines, &mut app.trace_scroll, true);
}

fn highlighted(line: Line<'_>, selected: bool) -> Line<'_> {
    if selected {
        line.bg(SELECT).bold()
    } else {
        line
    }
}

fn chat(f: &mut Frame, app: &mut App, area: Rect) {
    let (lines, row, col) = app.composer.layout(area.width.saturating_sub(2) as usize);
    let height = (lines.len().clamp(1, if area.height >= 25 { 5 } else { 3 }) as u16) + 2;
    let [main, chips, editor] = Layout::vertical([Min(6), Length(1), Length(height)]).areas(area);
    timeline(f, app, main);

    let mut spans = vec![" Context ".dark_gray()];
    for path in &app.pending.files {
        spans.push(format!(" @{path} ").cyan().bg(SELECT));
        spans.push(" ".into());
    }
    for path in &app.pending.attachments {
        spans.push(format!(" +{} ", path.display()).yellow().bg(SELECT));
        spans.push(" ".into());
    }
    if let Some(spec) = &app.pending.selection {
        spans.push(format!(" `{spec} ").magenta().bg(SELECT));
    }
    if spans.len() == 1 {
        spans.push("none · @file  /attach  /select".dark_gray());
    }
    f.render_widget(Line::from(spans), chips);

    let title = if app.draft.is_some() {
        "Submitting…"
    } else if app.typing {
        "Prompt · Enter send · Alt+Enter newline"
    } else {
        "Prompt · i to compose"
    };
    let input = panel(f, editor, title, app.typing);
    let skip = (row + 1).saturating_sub(input.height as usize);
    for (i, s) in lines
        .iter()
        .skip(skip)
        .take(input.height as usize)
        .enumerate()
    {
        f.render_widget(
            Line::from(s.as_str()),
            Rect::new(input.x, input.y + i as u16, input.width, 1),
        );
    }
    if app.typing && app.modal == Modal::None && !input.is_empty() {
        f.set_cursor_position((input.x + col as u16, input.y + (row - skip) as u16));
        if !app.composer.matches.is_empty() {
            let height = (app.composer.matches.len() as u16 + 2).min(main.height);
            let popup = Rect::new(
                editor.x,
                main.bottom().saturating_sub(height),
                editor.width.min(72),
                height,
            );
            f.render_widget(Clear, popup);
            let inner = panel(f, popup, "@ Files · ↑↓ select · Tab add", true);
            let lines: Vec<_> = app
                .composer
                .matches
                .iter()
                .enumerate()
                .map(|(i, s)| highlighted(Line::from(s.as_str()), i == app.composer.choice))
                .collect();
            f.render_widget(Paragraph::new(lines), inner);
        }
    }
}

fn window(index: usize, area: Rect) -> std::ops::Range<usize> {
    let start = (index + 1).saturating_sub(area.height as usize);
    start..start + area.height as usize
}

fn files(f: &mut Frame, app: &mut App, area: Rect) {
    let [tree, viewer] = Layout::horizontal([Percentage(34), Percentage(66)]).areas(area);
    let tree = panel(f, tree, format!("Files · {}", app.files.len()), true);
    let mut paths = vec![];
    let mut previous = "";
    let mut selected = 0;
    for i in window(app.file, tree) {
        let Some(path) = app.files.get(i) else { break };
        let (folder, leaf) = path.rsplit_once('/').unwrap_or(("", path));
        if folder != previous && !folder.is_empty() {
            paths.push(Line::from(format!("▾ {folder}/")).cyan());
        }
        previous = folder;
        if i == app.file {
            selected = paths.len();
        }
        let changed = app.diff.changed.contains(path);
        let mark = if app.pending.files.contains(path) {
            "@ "
        } else if changed {
            "● "
        } else {
            "  "
        };
        let indent = if folder.is_empty() { "" } else { "  " };
        let name = format!("{indent}{mark}{leaf}");
        let line = if changed {
            Line::from(name).green()
        } else {
            Line::from(name)
        };
        paths.push(highlighted(line, i == app.file));
    }
    let offset = (selected + 1).saturating_sub(tree.height as usize);
    f.render_widget(Paragraph::new(paths).scroll((offset as u16, 0)), tree);
    if let Some(preview) = &app.preview {
        let path = app.files.get(app.file).map_or("", String::as_str);
        let inner = panel(
            f,
            viewer,
            format!("Read-only · {} · {path}", preview.source),
            false,
        );
        app.file_scroll = app
            .file_scroll
            .min(preview.lines.len().saturating_sub(inner.height as usize));
        let lines: Vec<_> = preview
            .lines
            .iter()
            .enumerate()
            .skip(app.file_scroll)
            .take(inner.height as usize)
            .map(|(i, s)| {
                Line::from(vec![
                    format!("{:>4}  ", i + 1).dark_gray(),
                    s.as_str().into(),
                ])
            })
            .collect();
        f.render_widget(Paragraph::new(lines).scroll((0, app.file_col)), inner);
    } else {
        let inner = panel(f, viewer, "Mirror Git Diff · HEAD", false);
        if app.mirror_dir.is_none() {
            f.render_widget(Paragraph::new("No mirror configured. Press m to sync ./cw-mirror or d for a read-only server preview.").wrap(Wrap{trim:true}),inner);
        } else {
            let lines = &app.diff.lines;
            app.file_scroll = app
                .file_scroll
                .min(lines.len().saturating_sub(inner.height as usize));
            let visible = lines
                .iter()
                .skip(app.file_scroll)
                .take(inner.height as usize)
                .cloned()
                .collect::<Vec<_>>();
            f.render_widget(Paragraph::new(visible).scroll((0, app.file_col)), inner);
        }
    }
}

fn runs(f: &mut Frame, app: &mut App, area: Rect) {
    let [list, detail] = Layout::horizontal([Percentage(45), Percentage(55)]).areas(area);
    let checks = app.show_checkpoints;
    let title = if checks {
        "Checkpoints · R restore"
    } else {
        "Runs · Enter inspect"
    };
    let list = panel(f, list, title, true);
    let (entries, selected) = if checks {
        (&app.checkpoints, app.checkpoint)
    } else {
        (&app.runs, app.run)
    };
    let mut lines = vec![];
    let rows = Rect {
        height: (list.height / 3).max(1),
        ..list
    };
    for i in window(selected, rows) {
        let Some(v) = entries.get(i) else {
            break;
        };
        let id = text(&v["id"]);
        let status = text(&v["status"]);
        let info = if checks {
            text(&v["createdAt"]).into()
        } else {
            format!(
                "B {} · S {}",
                text(&v["buildRuns"][0]["status"]),
                text(&v["qemuSmokeRuns"][0]["status"])
            )
        };
        let prompt = text(&v[if checks { "label" } else { "prompt" }])
            .lines()
            .next()
            .unwrap_or("");
        lines.push(highlighted(
            Line::from(format!("{status} · {id}")).cyan(),
            selected == i,
        ));
        lines.push(highlighted(Line::from(info), selected == i));
        lines.push(highlighted(Line::from(prompt).gray(), selected == i));
    }
    f.render_widget(Paragraph::new(lines), list);
    let mut lines = vec![];
    let title = if checks {
        if let Some(v) = entries.get(selected) {
            for key in ["id", "label", "status", "createdAt", "agentRunId"] {
                lines.push(Line::from(vec![
                    format!("{key}  ").cyan(),
                    text(&v[key]).into(),
                ]));
            }
        }
        "Checkpoint"
    } else if let Some((title, report)) = &app.report {
        markdown(&mut lines, report);
        title
    } else if let Some(data) = &app.detail
        && data["run"]["id"].as_str() == app.selected_id()
    {
        let run = &data["run"];
        lines.push(Line::from(text(&run["id"])).bold());
        markdown(&mut lines, text(&run["prompt"]));
        if let Some(body) = answer(run) {
            markdown(&mut lines, body);
        }
        for step in super::state::array(&data["trace"]) {
            trace_step(&mut lines, step);
        }
        "Run detail & trace"
    } else {
        if let Some(v) = entries.get(selected) {
            lines.push(Line::from(text(&v["id"])).cyan());
            markdown(&mut lines, text(&v["prompt"]));
            lines.push(Line::from("Enter · Load answer and trace").dark_gray());
        }
        "Run detail"
    };
    let inner = panel(f, detail, title, false);
    paragraph(f, inner, lines, &mut app.detail_scroll, false);
}

const HELP: &[&str] = &[
    "F1–F3 / Alt+1–3   Chat · Files · Runs      F5 / Ctrl+R   Refresh",
    "Esc   View   ·   i   Compose   ·   Tab   Next view   ·   ?   Help",
    "PgUp / PgDn   Scroll   ·   Shift+PgUp / PgDn   Scroll trace",
    "Enter   Send   ·   Alt/Shift+Enter   Newline   ·   Ctrl+E   Editor",
    "@path   ↑↓ choose, Tab/Enter add     Ctrl+L   Native lab shell",
    "Files   j/k move · d preview/diff · a context · m mirror · ← → pan",
    "Runs    r runs · c checkpoints · Enter detail · R confirm restore",
    "        b build · s smoke · A analyze      Ctrl+Q   Quit",
    "Ctrl+C   Close dialog / stop run / clear draft / quit",
    "",
    "/model    /compact   /mirror    /shell     /help    /stop   /quit",
    "/open PATH    /unopen    /attach LOCAL_PATH    /detach",
    "/select PATH:START[-END]    /unselect",
    "/build    /smoke    /analyze build    /analyze smoke",
    "All file views are read-only. /new is blocked to protect .eva_history.",
];

fn modal(f: &mut Frame, app: &App, area: Rect) {
    let (title, height) = match &app.modal {
        Modal::None => return,
        Modal::Help => ("Help · Esc close", HELP.len() as u16 + 2),
        Modal::Model => ("AI model & effort · Esc close", 16),
        Modal::Restore(_) => ("Confirm checkpoint restore", 8),
        Modal::Quit => ("Active run · quit?", 6),
        Modal::Analyze(_) => ("Analyze latest artifact", 6),
    };
    let width = area.width.saturating_sub(4).min(78);
    let height = height.min(area.height);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    f.render_widget(Clear, popup);
    let inner = panel(f, popup, title, true);
    let lines: Vec<Line> = match &app.modal {
        Modal::None => return,
        Modal::Help => HELP.iter().map(|s| Line::from(*s)).collect(),
        Modal::Quit => vec![
            "Leave this run on Courseworks or request a stop?".into(),
            "".into(),
            "[d] Detach & quit    [s] Stop run & quit    [Esc] Cancel"
                .yellow()
                .into(),
        ],
        Modal::Restore(id) => vec![
            "Restore this checkpoint on Courseworks?".into(),
            Line::from(id.as_str()).bold(),
            "This replaces current server files and refreshes the configured mirror."
                .yellow()
                .into(),
            "".into(),
            "[y] Restore    [N] Cancel".bold().into(),
        ],
        Modal::Analyze(id) => vec![
            Line::from(id.as_str()),
            "".into(),
            "[b] Build    [s] QEMU smoke    [Esc] Cancel".cyan().into(),
        ],
        Modal::Model => {
            let settings = &app.ai["settings"];
            let provider = &app.ai["classProvider"]["assignment"];
            let mut lines = vec![
                Line::from(format!(
                    "Active   {} · {}",
                    text(&settings["model"]),
                    text(&settings["reasoningEffort"])
                ))
                .cyan(),
                "↑↓ choose · Enter select · t test profile (class row tests active AI)".into(),
            ];
            let n = inner.height.saturating_sub(5) as usize;
            let start = (app.profile + 1).saturating_sub(n);
            for i in (start..=app.profiles.len()).take(n) {
                let (selected, name) = if i == 0 {
                    (
                        settings["managedByClass"] == true,
                        format!(
                            "Class · {}{}",
                            text(&provider["profileName"]),
                            if provider["enforced"] == true {
                                " (enforced)"
                            } else {
                                ""
                            }
                        ),
                    )
                } else {
                    let v = &app.profiles[i - 1];
                    (
                        settings["managedByClass"] != true && v["selected"] == true,
                        format!(
                            "{} · {} · {}",
                            text(&v["name"]),
                            text(&v["model"]),
                            text(&v["level"])
                        ),
                    )
                };
                let mark = if selected { "●" } else { " " };
                lines.push(highlighted(
                    Line::from(format!("{mark} {name}")),
                    app.profile == i,
                ));
            }
            lines.push(Line::default());
            lines.push("← → effort · e apply to active personal profile".into());
            lines.push(Line::from(
                app.efforts()
                    .into_iter()
                    .enumerate()
                    .map(|(i, s)| {
                        let label = Span::from(format!(" {s} "));
                        if i == app.effort {
                            label.black().on_cyan()
                        } else {
                            label
                        }
                    })
                    .collect::<Vec<_>>(),
            ));
            lines
        }
    };
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

pub fn render(f: &mut Frame, app: &mut App) {
    let area = f.area();
    if area.width < 50 || area.height < 16 {
        f.render_widget(
            Paragraph::new("cw · Resize terminal to 80×24 or larger. Ctrl+Q to quit.")
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }
    let [top, body, footer] = Layout::vertical([Length(3), Min(1), Length(1)]).areas(area);
    header(f, app, top);
    match app.tab {
        Tab::Chat => chat(f, app, body),
        Tab::Files => files(f, app, body),
        Tab::Runs => runs(f, app, body),
    }
    modal(
        f,
        app,
        Rect {
            height: area.height - 1,
            ..area
        },
    );
    let hint = match app.tab {
        Tab::Chat if app.typing => {
            " Esc view · F1 help · Ctrl+E editor · Ctrl+L shell · F5 refresh · Ctrl+Q quit"
        }
        Tab::Chat => " i compose · j/k scroll · Tab switch · ? help · F5 refresh · Ctrl+Q quit",
        Tab::Files => {
            " ↑↓ move · d diff/file · a context · m mirror · PgUp/Dn scroll · i chat · ? help"
        }
        Tab::Runs if app.show_checkpoints => " ↑↓ move · R restore · r runs · i chat · ? help",
        Tab::Runs => {
            " r runs · c checkpoints · Enter detail · b build · s smoke · A analyze · ? help"
        }
    };
    let bar = match &app.toast {
        Some((message, _)) => {
            Line::from(format!(" {message}")).style(Style::new().black().on_yellow())
        }
        None => Line::from(hint).gray(),
    };
    f.render_widget(bar, footer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        let frame = term.draw(|f| render(f, app)).unwrap();
        frame
            .buffer
            .content()
            .chunks(width as usize)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn wide_standard_and_small_layouts() {
        let mut app = App::new(None);
        app.history = vec![
            json!({"role":"user","content":"看一看"}),
            json!({"role":"assistant","content":"# Test\n> quote\n- item\n```\nlet x=1;\n```"}),
        ];
        app.trace = vec![
            json!({"stepStatus":"success","stepName":"compile","outputSummaryMarkdown":"passed"}),
        ];
        app.ai = json!({"settings":{"model":"model-a","reasoningEffort":"low"},"classProvider":{"assignment":{"profileName":"Course AI","quotaStatus":{"remainingTokens":12000}}}});
        app.usage = json!({"tokens":54000,"contextWindow":128000,"percent":42.1875});
        app.runs = vec![json!({"id":"run-one","status":"completed","prompt":"test"})];
        app.files = vec!["src/main.c".into()];
        app.profiles = vec![json!({"name":"Personal"})];
        app.composer.insert("draft 中文");
        for (w, h) in [(120, 36), (80, 24)] {
            app.modal = Modal::None;
            app.tab = Tab::Chat;
            let chat = screen(&mut app, w, h);
            for label in [
                "Conversation",
                "Trace ·",
                "compile",
                "draft",
                "model-a",
                "Ctx 42%",
                "12k left",
            ] {
                assert!(chat.contains(label), "missing {label}\n{chat}");
            }
            let split = chat
                .lines()
                .any(|l| l.contains("Conversation") && l.contains("Trace ·"));
            assert_eq!(split, w >= 110);
            app.tab = Tab::Files;
            let files = screen(&mut app, w, h);
            assert!(
                files.contains("Mirror Git Diff")
                    && files.contains("src/")
                    && files.contains("main.c")
            );
            app.tab = Tab::Runs;
            let runs = screen(&mut app, w, h);
            assert!(runs.contains("run-one") && runs.contains("Run detail"));
            for (modal, label) in [
                (Modal::Help, "/unselect"),
                (Modal::Model, "Course AI"),
                (Modal::Restore("cp1".into()), "[y] Restore"),
                (Modal::Quit, "Detach & quit"),
                (Modal::Analyze("run-one".into()), "QEMU smoke"),
            ] {
                app.modal = modal;
                let view = screen(&mut app, w, h);
                assert!(view.contains(label), "{view}");
            }
        }
        assert!(screen(&mut app, 30, 8).contains("Resize"));
    }
}
