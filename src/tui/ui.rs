use crossterm::event::KeyCode as K;
use ratatui::{
    Frame,
    layout::{
        Constraint::{Length, Min, Percentage},
        Layout, Rect,
    },
    style::{Color, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph, Wrap},
};
use serde_json::Value;

use super::{
    mouse::{LayoutAreas, Target},
    state::{App, Modal, Tab, answer},
};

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

fn row(area: Rect, index: usize) -> Rect {
    if index >= area.height as usize {
        return Rect::default();
    }
    Rect::new(area.x, area.y + index as u16, area.width, 1)
}

/// Paint and register each button together. A clipped label never leaves
/// an invisible action on the next row or in the next pane.
fn buttons(f: &mut Frame, areas: &mut LayoutAreas, mut bar: Rect, actions: &[(&str, Target)]) {
    for &(label, target) in actions {
        let span = label.cyan().on_dark_gray().bold();
        let width = span.width() as u16;
        if width > bar.width || bar.height == 0 {
            continue;
        }
        let rect = Rect::new(bar.x, bar.y, width, 1);
        f.render_widget(span, rect);
        areas.add(rect, target);
        bar.x = bar.x.saturating_add(width + 1);
        bar.width = bar.width.saturating_sub(width + 1);
    }
}

fn header(f: &mut Frame, app: &mut App, area: Rect) {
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
    app.areas.add(left, Target::Model);
    f.render_widget(ctx.cyan(), right);
    let mut x = tabs.x;
    for (tab, name) in [
        (Tab::Chat, " F1  Chat & Trace "),
        (Tab::Files, " F2  Diff & Files "),
        (Tab::Runs, " F3  Runs & Checkpoints "),
    ] {
        let label = if app.tab == tab {
            name.black().on_cyan().bold()
        } else {
            name.gray()
        };
        let rect = Rect::new(x, tabs.y, label.width() as u16, 1).intersection(tabs);
        f.render_widget(label, rect);
        app.areas.add(rect, Target::Tab(tab));
        x = rect.right() + 1;
    }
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

fn live_message<'a>(
    lines: &mut Vec<Line<'a>>,
    run: &'a Value,
    trace: &'a [Value],
    persisted: Option<&'a str>,
) {
    let status = run["status"].as_str().unwrap_or("starting");
    let step = run["currentStep"].as_str().filter(|s| !s.is_empty());
    let label = if crate::agent::terminal(run) {
        status.to_owned()
    } else {
        format!(
            "running · {status}{}",
            step.map(|s| format!(" / {s}")).unwrap_or_default()
        )
    };
    lines.push(Line::from(format!("Courseworks ({label})")).green().bold());
    let body = answer(run).or(persisted);
    if let Some(body) = body {
        markdown(lines, body);
    }
    if let Some(last) = trace.last() {
        let latest = trace.iter().rev().find_map(|step| {
            [
                "errorMarkdown",
                "outputSummaryMarkdown",
                "inputSummaryMarkdown",
            ]
            .into_iter()
            .filter_map(|key| step[key].as_str())
            .find(|s| !s.trim().is_empty())
            .map(|s| (step, s))
        });
        let name = text(&latest.map_or(last, |(step, _)| step)["stepName"]);
        let mut row = vec![format!("› {name}").cyan()];
        if let Some((_, summary)) = latest.filter(|(_, s)| Some(*s) != body) {
            // Keep long tool output in Trace, leaving room for the answer.
            let first = summary.lines().find(|s| !s.trim().is_empty()).unwrap_or("");
            let short = first.trim().trim_start_matches('#').trim();
            let limit = short.floor_char_boundary(120);
            row.push(
                format!(
                    " · {}{}",
                    &short[..limit],
                    if short.len() > limit { "…" } else { "" }
                )
                .gray(),
            );
        }
        lines.push(Line::from(row));
    }
}

fn timeline(f: &mut Frame, app: &mut App, area: Rect) {
    let [chat, trace] = if area.width >= 110 {
        Layout::horizontal([Percentage(65), Percentage(35)]).areas(area)
    } else {
        Layout::vertical([Percentage(60), Percentage(40)]).areas(area)
    };
    app.areas.add(chat, Target::Chat);
    app.areas.add(trace, Target::Trace);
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
    let mut stored = None;
    let live = app.watching() && !app.live.is_null();
    for item in app
        .history
        .iter()
        .chain(&app.recent)
        .skip((app.history.len() + app.recent.len()).saturating_sub(take))
    {
        let user = item["role"] == "user";
        if live
            && !user
            && (item["runId"] == app.live["id"]
                || (item["runId"].is_null()
                    && item["content"]
                        .as_str()
                        .is_some_and(|s| Some(s) == answer(&app.live))))
        {
            stored = item["content"].as_str();
            continue;
        }
        lines.push(Line::from(if user {
            "You".cyan().bold()
        } else {
            "Courseworks".green().bold()
        }));
        markdown(&mut lines, text(&item["content"]));
        lines.push(Line::default());
    }
    if let Some((prompt, _)) = &app.draft {
        lines.push(Line::from("You").cyan().bold());
        markdown(&mut lines, prompt);
        lines.push(Line::from("Courseworks (submitting…)").green().bold());
    } else if live {
        live_message(&mut lines, &app.live, &app.trace, stored);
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
    app.areas.add(editor, Target::Prompt);
    app.areas.add(input, Target::Input(skip));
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
            app.areas.add(popup, Target::Suggestions);
            let offset = (app.composer.choice + 1).saturating_sub(inner.height as usize);
            let lines: Vec<_> = app
                .composer
                .matches
                .iter()
                .enumerate()
                .skip(offset)
                .take(inner.height as usize)
                .map(|(i, s)| {
                    app.areas
                        .add(self::row(inner, i - offset), Target::Suggestion(i));
                    highlighted(Line::from(s.as_str()), i == app.composer.choice)
                })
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
    app.areas.add(tree, Target::Files);
    app.areas.add(viewer, Target::Viewer);
    let tree = panel(f, tree, format!("Files · {}", app.files.len()), true);
    let mut paths = vec![];
    let mut file_rows = vec![];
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
        file_rows.push((paths.len(), i));
        paths.push(highlighted(line, i == app.file));
    }
    let offset = (selected + 1).saturating_sub(tree.height as usize);
    for (n, i) in file_rows {
        if n >= offset {
            app.areas.add(row(tree, n - offset), Target::File(i));
        }
    }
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
    app.areas.add(list, Target::List);
    app.areas.add(detail, Target::Detail);
    let checks = app.show_checkpoints;
    let title = if checks {
        "Checkpoints · R restore"
    } else {
        "Runs · Enter inspect"
    };
    let list = panel(f, list, title, true);
    let [toggle, list] = Layout::vertical([Length(1), Min(1)]).areas(list);
    buttons(
        f,
        &mut app.areas,
        toggle,
        &[
            ("[r] Runs", Target::View(K::Char('r'))),
            ("[c] Checkpoints", Target::View(K::Char('c'))),
        ],
    );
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
        let hit = Rect::new(list.x, list.y + lines.len() as u16, list.width, 3).intersection(list);
        app.areas.add(
            hit,
            if checks {
                Target::Checkpoint(i)
            } else {
                Target::Run(i)
            },
        );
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

fn model(f: &mut Frame, app: &mut App, area: Rect) {
    let settings = &app.ai["settings"];
    let provider = &app.ai["classProvider"]["assignment"];
    let [title, hint, list, effort, actions] =
        Layout::vertical([Length(1), Length(1), Min(1), Length(1), Length(1)]).areas(area);
    f.render_widget(
        format!(
            "Active   {} · {}",
            text(&settings["model"]),
            text(&settings["reasoningEffort"])
        )
        .cyan(),
        title,
    );
    f.render_widget("↑↓ choose · Enter select · class row tests active AI", hint);
    let start = (app.profile + 1).saturating_sub(list.height as usize);
    for i in (start..=app.profiles.len()).take(list.height as usize) {
        let (active, name) = if i == 0 {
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
        let mark = if active { "●" } else { " " };
        let rect = row(list, i - start);
        f.render_widget(
            highlighted(Line::from(format!("{mark} {name}")), i == app.profile),
            rect,
        );
        app.areas.add(rect, Target::Profile(i));
    }
    let mut x = effort.x;
    let levels = app
        .efforts()
        .into_iter()
        .map(|s| format!(" {s} "))
        .collect::<Vec<_>>();
    for (i, level) in levels.into_iter().enumerate() {
        let label = Span::from(level);
        let rect = Rect::new(x, effort.y, label.width() as u16, 1).intersection(effort);
        f.render_widget(
            if i == app.effort {
                label.black().on_cyan()
            } else {
                label
            },
            rect,
        );
        app.areas.add(rect, Target::Effort(i));
        x = rect.right();
    }
    buttons(
        f,
        &mut app.areas,
        actions,
        &[
            ("[Enter] Select", Target::ModalKey(K::Enter)),
            ("[t] Test", Target::ModalKey(K::Char('t'))),
            ("[e] Apply effort", Target::ModalKey(K::Char('e'))),
            ("[Esc] Close", Target::ModalKey(K::Esc)),
        ],
    );
}

fn modal(f: &mut Frame, app: &mut App, area: Rect) {
    let (title, height) = match &app.modal {
        Modal::None => return,
        Modal::Help => ("Help", HELP.len() as u16 + 3),
        Modal::Model => ("AI model & effort", 16),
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
    // No underlying controls are reachable, even under whitespace in a dialog.
    app.areas.reset();
    app.areas.add(popup, Target::Modal);
    let inner = panel(f, popup, title, true);
    let [body, bar] = Layout::vertical([Min(1), Length(1)]).areas(inner);
    let cancel = ("[Esc] Cancel", Target::ModalKey(K::Esc));
    let actions = match &app.modal {
        Modal::None => return,
        Modal::Help => {
            f.render_widget(
                Paragraph::new(HELP.iter().copied().map(Line::from).collect::<Vec<_>>()),
                body,
            );
            vec![("[Esc] Close", Target::ModalKey(K::Esc))]
        }
        Modal::Quit => {
            f.render_widget(
                Paragraph::new("Leave this run on Courseworks or request a stop?")
                    .wrap(Wrap { trim: true }),
                body,
            );
            vec![
                ("[d] Detach & quit", Target::ModalKey(K::Char('d'))),
                ("[s] Stop & quit", Target::ModalKey(K::Char('s'))),
                cancel,
            ]
        }
        Modal::Restore(id) => {
            f.render_widget(
                Paragraph::new(vec![
                    Line::from("Restore this checkpoint on Courseworks?"),
                    Line::from(id.as_str()).bold(),
                    Line::from(
                        "This replaces current server files and refreshes the configured mirror.",
                    )
                    .yellow(),
                ])
                .wrap(Wrap { trim: false }),
                body,
            );
            vec![
                ("[y] Restore", Target::ModalKey(K::Char('y'))),
                ("[N] Cancel", Target::ModalKey(K::Esc)),
            ]
        }
        Modal::Analyze(id) => {
            f.render_widget(Line::from(id.as_str()), body);
            vec![
                ("[b] Build", Target::ModalKey(K::Char('b'))),
                ("[s] QEMU smoke", Target::ModalKey(K::Char('s'))),
                cancel,
            ]
        }
        Modal::Model => return model(f, app, inner),
    };
    buttons(f, &mut app.areas, bar, &actions);
}

fn footer(f: &mut Frame, app: &mut App, area: Rect) {
    let mut actions = match app.tab {
        Tab::Chat => {
            let mut chat = vec![
                ("[Ctrl+L] Shell", Target::Shell),
                ("[Ctrl+E] Editor", Target::Edit),
            ];
            if app.watching() {
                chat.push(("[Stop]", Target::Stop));
            }
            chat
        }
        Tab::Files => vec![
            ("[d] Diff/Preview", Target::View(K::Char('d'))),
            ("[a] +Context", Target::View(K::Char('a'))),
            ("[m] Mirror", Target::View(K::Char('m'))),
        ],
        Tab::Runs if app.show_checkpoints => vec![("[R] Restore", Target::View(K::Char('R')))],
        Tab::Runs => vec![
            ("[b] Build", Target::View(K::Char('b'))),
            ("[s] Smoke", Target::View(K::Char('s'))),
            ("[A] Analyze", Target::View(K::Char('A'))),
        ],
    };
    actions.extend([
        ("[?] Help", Target::Help),
        ("[F5] Refresh", Target::Refresh),
        ("[Ctrl+Q] Quit", Target::Quit),
    ]);
    buttons(f, &mut app.areas, area, &actions);
}

pub fn render(f: &mut Frame, app: &mut App) {
    app.areas.reset();
    let area = f.area();
    if area.width < 50 || area.height < 16 {
        f.render_widget(
            Paragraph::new("cw · Resize terminal to 80×24 or larger. Ctrl+Q to quit.")
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }
    let [top, body, notice, bar] = Layout::vertical([
        Length(3),
        Min(1),
        Length(u16::from(app.toast.is_some())),
        Length(1),
    ])
    .areas(area);
    header(f, app, top);
    match app.tab {
        Tab::Chat => chat(f, app, body),
        Tab::Files => files(f, app, body),
        Tab::Runs => runs(f, app, body),
    }
    if let Some((message, _)) = &app.toast {
        f.render_widget(
            Line::from(format!(" {message}")).black().on_yellow(),
            notice,
        );
    }
    footer(f, app, bar);
    modal(
        f,
        app,
        Rect {
            height: area.height - 2,
            ..area
        },
    );
}
