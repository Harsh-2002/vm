//! Pure-logic tests for the TUI app state machine. No TTY, no QEMU.

use vm::tui::{App, Mode};

#[test]
fn fresh_app_starts_in_empty_state() {
    // With no rows yet, the app's default Mode is EmptyState — the friendly
    // "no VMs, press c to create" pane. Once refresh() loads rows, Detail
    // takes over.
    let app = App::new();
    assert_eq!(app.mode, Mode::EmptyState);
    assert_eq!(app.selected, 0);
    assert!(app.rows.is_empty());
    assert!(!app.should_quit);
    assert!(app.filter.is_empty());
}

#[test]
fn tick_due_initially_true_then_false_after_refresh_stamp() {
    let mut app = App::new();
    assert!(app.tick_due(), "first tick should always be due");
    // Mark "just refreshed" — we can't call refresh() without QEMU, so emulate.
    app.last_refresh = Some(std::time::Instant::now());
    assert!(
        !app.tick_due(),
        "tick should not be due immediately after refresh"
    );
}

#[test]
fn toast_ok_and_err_distinguish() {
    use vm::tui::app::Toast;
    let mut app = App::new();
    app.toast_ok("ok message".into());
    assert!(matches!(app.current_toast(), Some(Toast::Ok(_))));
    app.toast_err("err message".into());
    assert!(matches!(app.current_toast(), Some(Toast::Err(_))));
}

#[test]
fn snapshots_view_starts_empty() {
    let app = App::new();
    assert!(app.snapshots.vm_name.is_empty());
    assert!(app.snapshots.snaps.is_empty());
    assert_eq!(app.snapshots.selected, 0);
    assert!(app.snapshots.confirm.is_none());
}

#[test]
fn snapshots_selected_snap_returns_none_when_list_empty() {
    let app = App::new();
    assert!(app.snapshots.selected_snap().is_none());
}

#[test]
fn create_form_navigation_wraps_and_keeps_input_on_error() {
    use vm::config::Config;
    use vm::tui::events::Action;
    let cfg = Config::default();
    let mut app = App::new();
    app.apply(Action::OpenCreate, &cfg);
    assert_eq!(app.mode, Mode::CreateForm);
    assert_eq!(app.create.autostart, cfg.defaults.autostart);

    app.apply(Action::CreatePrev, &cfg);
    assert_eq!(
        app.create.field, 13,
        "14 fields, wraps backwards to autostart"
    );
    app.apply(Action::CreateNext, &cfg);
    assert_eq!(app.create.field, 0);

    app.create.name = vm::tui::forms::TextInput::with_value("web01");
    app.create.user = vm::tui::forms::TextInput::with_value("BAD USER");
    app.create.password = vm::tui::forms::TextInput::with_value("secret");
    let err = app
        .take_create_args()
        .expect_err("invalid username rejected");
    assert!(err.contains("invalid username"), "{err}");
    assert_eq!(app.mode, Mode::CreateForm, "form must stay open on error");

    app.create.user = vm::tui::forms::TextInput::with_value("dev");
    app.create.field = 13;
    app.apply(Action::CreateInsert(' '), &cfg);
    let args = app.take_create_args().expect("valid form");
    assert!(args.no_autostart);
    assert_eq!(args.network, Some(vm::config::NetworkMode::User));
    assert_eq!(app.mode, Mode::CreateForm, "caller closes after success");

    // Static IP with user networking is rejected before touching files.
    app.create.ip = vm::tui::forms::TextInput::with_value("10.1.1.50/24");
    app.create.gateway = vm::tui::forms::TextInput::with_value("10.1.1.1");
    let err = app.take_create_args().expect_err("static IP needs bridge");
    assert!(err.contains("bridge"), "{err}");
    app.create.field = 2;
    app.apply(Action::CreateRight, &cfg);
    assert_eq!(app.create.network_mode, vm::config::NetworkMode::Bridge);
    assert!(app.take_create_args().is_ok());
}

#[test]
fn clear_filter_action_restores_list_state() {
    use vm::config::Config;
    use vm::tui::events::Action;
    let cfg = Config::default();
    let mut app = App::new();
    app.filter = "missing".into();
    app.mode = Mode::EmptyState;
    app.apply(Action::ClearFilter, &cfg);
    assert!(app.filter.is_empty());
    assert_eq!(app.mode, Mode::EmptyState);
}

#[test]
fn empty_state_esc_clears_filter_and_slash_edits_it() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use vm::tui::events::{map_key, Action};
    let mut app = App::new();
    app.mode = Mode::EmptyState;
    let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
    assert_eq!(map_key(&app, slash), Action::OpenFilter);
    app.filter = "ghost".into();
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(map_key(&app, esc), Action::ClearFilter);
    app.filter.clear();
    assert_eq!(map_key(&app, esc), Action::Quit);
}

#[test]
fn stale_async_refresh_does_not_overwrite_newer_state() {
    use vm::tui::refresh::RefreshResult;
    let mut app = App::new();
    app.refresh_generation = 5;
    let stale = RefreshResult {
        generation: 4,
        rows: vec![vm::tui::app::VmRow {
            name: "old".into(),
            state: "shut off".into(),
            ip: None,
            dominfo: None,
        }],
        selected_dominfo: None,
        error: None,
    };
    app.apply_async_refresh(stale);
    assert!(app.rows.is_empty(), "stale refresh must be ignored");
    let fresh = RefreshResult {
        generation: 5,
        rows: vec![vm::tui::app::VmRow {
            name: "web".into(),
            state: "running".into(),
            ip: None,
            dominfo: None,
        }],
        selected_dominfo: None,
        error: None,
    };
    app.apply_async_refresh(fresh);
    assert_eq!(app.rows.len(), 1);
    assert_eq!(app.rows[0].name, "web");
}

#[test]
fn lifecycle_rejects_empty_or_ambiguous_selection() {
    use vm::commands::lifecycle::{batch, Verb};
    use vm::config::Config;
    let cfg = Config::default();
    assert!(batch(&cfg, Verb::Start, &[], false, false).is_err());
    assert!(batch(&cfg, Verb::Start, &["web".into()], true, false).is_err());
}
