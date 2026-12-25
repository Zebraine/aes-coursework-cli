use super::{
    state::{App, Effect, Fetch, Job, Modal, Resource, Tab, UiMessage},
    ui::render,
};
use crate::{
    cli::{AiCommand, Artifact},
    events::RunEvent,
};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Mouse};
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
    app.trace =
        vec![json!({"stepStatus":"success","stepName":"compile","outputSummaryMarkdown":"passed"})];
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
            files.contains("Mirror Git Diff") && files.contains("src/") && files.contains("main.c")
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

// Use the visible label to locate a cell, independently of the hit map.
fn locate(view: &str, label: &str) -> (u16, u16) {
    for (y, line) in view.lines().enumerate() {
        if let Some(x) = line.find(label) {
            return (line[..x].chars().count() as u16, y as u16);
        }
    }
    panic!("missing {label}\n{view}");
}

const CLICK: Mouse = Mouse::Down(MouseButton::Left);

fn mouse(app: &mut App, kind: Mouse, (column, row): (u16, u16)) -> Effect {
    app.input(Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }))
}

fn on(app: &mut App, label: &str, kind: Mouse) -> Effect {
    let point = locate(&screen(app, 80, 24), label);
    mouse(app, kind, point)
}

fn click(app: &mut App, label: &str) -> Effect {
    on(app, label, CLICK)
}

#[test]
fn follow_shows_prompt_live_answer_and_mutating_trace_without_duplicates() {
    let mut app = App::new(None);
    app.reads.insert(Resource::Runs, Fetch::Background);
    let run = json!({"id":"r","prompt":"Check queue","status":"planning"});
    let effect = app.update(UiMessage::Data(
        0,
        Resource::Runs,
        Ok(json!({"runs":[run,{"id":"finished-in-another-client","status":"completed"}]})),
    ));
    assert!(matches!(effect,Effect::Start(Job::Follow(id)) if id=="r"));
    assert!(app.workspace_dirty);
    assert!(screen(&mut app, 80, 24).contains("Check queue"));
    for updated in ["Loading file", "Inspecting lock"] {
        app.update(UiMessage::Event(RunEvent::TraceStep(json!({"id":"t","stepName":"inspect","stepStatus":"running","outputSummaryMarkdown":updated}))));
        let rendered = screen(&mut app, 80, 24);
        let chat = rendered.split("Trace ·").next().unwrap();
        assert!(
            chat.contains(updated) && chat.contains("inspect"),
            "{rendered}"
        );
    }
    let mut live = run;
    live["currentStep"] = json!("read");
    live["responseMarkdown"] = json!("Partial response");
    live["finalAnswerMarkdown"] = json!(" ");
    app.update(UiMessage::Event(RunEvent::RunProgress {
        run: live.clone(),
    }));
    let posted = json!({"chat":{"history":[
        {"role":"user","runId":"r","content":"Check queue"},
        {"role":"assistant","runId":"r","content":"Partial response"}]}});
    app.update(UiMessage::Data(0, Resource::Chat, Ok(posted.clone())));
    let rendered = screen(&mut app, 120, 36);
    assert_eq!(rendered.matches("Check queue").count(), 1);
    assert_eq!(rendered.matches("Partial response").count(), 1);
    assert!(rendered.contains("Courseworks (running · planning / read)"));
    live["finalAnswerMarkdown"] = json!("Final text");
    app.update(UiMessage::Event(RunEvent::RunProgress {
        run: live.clone(),
    }));
    let rendered = screen(&mut app, 80, 24);
    assert!(rendered.contains("Final text") && !rendered.contains("Partial response"));
    app.update(UiMessage::Event(RunEvent::Finished {
        run: live,
        trace: json!([]),
    }));
    app.update(UiMessage::Data(0, Resource::Chat, Ok(posted)));
    let rendered = screen(&mut app, 80, 24);
    assert_eq!(rendered.matches("Final text").count(), 1);
    assert!(!rendered.contains("Partial response"));
}

#[test]
fn submitted_prompt_is_visible_before_first_poll_and_later_deduplicated() {
    let mut app = App::new(None);
    app.composer.insert("Look here");
    let enter =
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(
        app.input(Event::Key(enter)),
        Effect::Start(Job::Submit(_))
    ));
    assert!(screen(&mut app, 80, 24).contains("Look here"));
    app.update(UiMessage::Event(RunEvent::Submitted {
        run_id: "new-run".into(),
    }));
    app.update(UiMessage::Event(RunEvent::RunProgress{run:json!({"id":"new-run","prompt":"Look here","status":"planning","responseMarkdown":"Live text"})}));
    let view = screen(&mut app, 80, 24);
    assert_eq!(view.matches("Look here").count(), 1);
    assert!(view.contains("Live text"));
    app.update(UiMessage::Data(
        0,
        Resource::Chat,
        Ok(json!({"chat":{"history":[
        {"role":"user","runId":"prior","content":"Look here"},
        {"role":"user","runId":"new-run","content":"Look here"}]}})),
    ));
    assert_eq!(screen(&mut app, 80, 24).matches("Look here").count(), 2);
}

#[test]
fn mouse_browses_the_hovered_pane_and_clicks_cjk_draft() {
    for (width, height) in [(80, 24), (120, 36)] {
        let mut app = App::new(None);
        app.history = vec![json!({"role":"user","content":"abc\n".repeat(45)})];
        app.trace = vec![json!({"stepName":"read","inputSummaryMarkdown":"abc\n".repeat(45)})];
        app.composer.insert("before\n中文XYZ");
        let view = screen(&mut app, width, height);
        let chat = locate(&view, "Conversation");
        let trace = locate(&view, "Trace ·");
        mouse(&mut app, Mouse::ScrollUp, chat);
        assert_eq!((app.chat_scroll, app.trace_scroll), (3, 0));
        mouse(&mut app, Mouse::ScrollUp, trace);
        mouse(&mut app, Mouse::ScrollDown, chat);
        assert_eq!((app.chat_scroll, app.trace_scroll), (0, 3));
        mouse(&mut app, CLICK, trace);
        assert!(!app.typing);
        let (_, y) = locate(&view, "XYZ");
        mouse(&mut app, CLICK, (3, y)); // Left border plus one double-width grapheme.
        assert!(app.typing);
        app.composer.insert("!");
        assert_eq!(app.composer.text, "before\n中!文XYZ");
    }
}

#[test]
fn mouse_clicks_scrolled_prompt_and_popup_before_underlying_trace() {
    let mut app = App::new(None);
    app.composer.insert("A\nB\nC\nD\nE");
    click(&mut app, "│D");
    let (_, y) = locate(&screen(&mut app, 80, 24), "│D");
    mouse(&mut app, CLICK, (1, y));
    app.composer.insert("!");
    assert_eq!(app.composer.text, "A\nB\nC\n!D\nE");
    app.files = vec!["one.c".into(), "two.c".into()];
    app.composer.set("review @".into());
    app.suggest();
    on(&mut app, "one.c", Mouse::ScrollDown);
    assert_eq!(app.composer.choice, 1);
    click(&mut app, "two.c");
    assert_eq!(app.pending.files, ["two.c"]);
    assert_eq!(app.composer.text, "review @two.c ");
    assert!(app.composer.matches.is_empty() && app.typing);
}

#[test]
fn mouse_tabs_files_and_hitboxes_match_scrolled_tree() {
    let mut app = App::new(None);
    app.files = (0..40).map(|i| format!("dir{i}/item{i}.c")).collect();
    click(&mut app, "Diff & Files");
    assert_eq!(app.tab, Tab::Files);
    app.file = 24;
    click(&mut app, "item22.c");
    assert_eq!(app.file, 22);
    click(&mut app, "+Context");
    assert_eq!(app.pending.files, ["dir22/item22.c"]);
    assert!(matches!(click(&mut app,"item22.c"),Effect::Preview(s) if s=="dir22/item22.c"));
    assert!(matches!(click(&mut app,"item21.c"),Effect::Preview(s) if s=="dir21/item21.c"));
    assert!(
        matches!(on(&mut app," item21.c",Mouse::ScrollUp),Effect::Preview(s) if s=="dir20/item20.c")
    );
    assert_eq!(app.file, 20);
    on(&mut app, "Read-only", Mouse::ScrollDown);
    assert_eq!(app.file_scroll, 3);
    click(&mut app, "Diff/Preview");
    assert!(app.preview.is_none());
    assert!(matches!(
        click(&mut app, "[m] Mirror"),
        Effect::Start(Job::Mirror)
    ));
    click(&mut app, "Chat & Trace");
    assert!(app.typing && app.tab == Tab::Chat);
    assert!(matches!(click(&mut app, "[Ctrl+L] Shell"), Effect::Shell));
}

#[test]
fn mouse_runs_checkpoints_and_modal_confirmation_gate() {
    let mut app = App::new(None);
    app.runs = vec![
        json!({"id":"run0","prompt":"first"}),
        json!({"id":"run1","prompt":"second"}),
    ];
    app.checkpoints = vec![json!({"id":"check0"}), json!({"id":"check1"})];
    click(&mut app, "Runs & Checkpoints");
    assert!(matches!(click(&mut app,"second"),Effect::Detail(id) if id=="run1"));
    on(&mut app, "Run detail", Mouse::ScrollDown);
    assert_eq!(app.detail_scroll, 3);
    on(&mut app, "· run1", Mouse::ScrollUp);
    assert_eq!(app.run, 0);
    click(&mut app, "[c] Checkpoints");
    click(&mut app, "check1");
    assert_eq!(app.checkpoint, 1);
    assert!(matches!(click(&mut app, "[R] Restore"), Effect::None));
    assert_eq!(app.modal, Modal::Restore("check1".into()));
    click(&mut app, "[N] Cancel");
    assert!(app.busy.is_none());
    click(&mut app, "[R] Restore");
    click(&mut app, "Diff & Files"); // Outside dismisses without changing tabs.
    assert_eq!(app.modal, Modal::None);
    assert_eq!(app.tab, Tab::Runs);
    click(&mut app, "[r] Runs");
    click(&mut app, "[A] Analyze");
    assert!(
        matches!(click(&mut app,"QEMU smoke"),Effect::Start(Job::Analyze(Artifact::Smoke,id)) if id=="run0")
    );
    app.busy = None;
    click(&mut app, "[c] Checkpoints");
    click(&mut app, "[R] Restore");
    assert!(
        matches!(click(&mut app,"[y] Restore"),Effect::Start(Job::Restore(id)) if id=="check1")
    );
}

#[test]
fn mouse_model_effort_actions_help_and_quit() {
    let mut app = App::new(None);
    app.ai = json!({"settings":{"model":"model-a","reasoningEffort":"low","reasoningEffortOptions":["low","high"]},
        "classProvider":{"assignment":{"profileName":"Class model"}}});
    app.profiles = vec![json!({"id":"p","name":"Personal"})];
    app.composer.insert("preserved");
    click(&mut app, "model-a");
    assert_eq!(app.modal, Modal::Model);
    on(&mut app, "Class model", Mouse::ScrollDown);
    assert_eq!(app.profile, 1);
    click(&mut app, "Class model");
    assert_eq!(app.profile, 0);
    click(&mut app, "Personal");
    assert_eq!(app.profile, 1);
    click(&mut app, "high");
    assert_eq!(app.effort, 1);
    assert!(
        matches!(click(&mut app,"[e] Apply"),Effect::Start(Job::Ai(AiCommand::Effort{level})) if level=="high")
    );
    app.busy = None;
    assert!(
        matches!(click(&mut app,"[t] Test"),Effect::Start(Job::Ai(AiCommand::Test{profile:Some(id)})) if id=="p")
    );
    app.busy = None;
    assert!(
        matches!(click(&mut app,"[Enter] Select"),Effect::Start(Job::Ai(AiCommand::Use{profile_id:Some(id),class:false})) if id=="p")
    );
    app.busy = None;
    click(&mut app, "[Esc] Close");
    assert_eq!(app.composer.text, "preserved");
    click(&mut app, "[?] Help");
    assert_eq!(app.modal, Modal::Help);
    click(&mut app, "[Esc] Close");
    assert_eq!(app.modal, Modal::None);
    app.begin(Job::Follow("r".into()));
    click(&mut app, "[Ctrl+Q] Quit");
    assert!(matches!(click(&mut app, "Detach & quit"), Effect::Quit));
    click(&mut app, "[Ctrl+Q] Quit");
    assert!(matches!(click(&mut app, "Stop & quit"), Effect::Stop));
    assert!(app.quit_after_stop);
}
