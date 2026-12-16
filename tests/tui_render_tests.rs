//! Render every TUI mode at several terminal sizes to catch layout panics.

use ratatui::backend::TestBackend;
use ratatui::Terminal;
use vm::tui::app::{App, Mode, ResizeForm, SnapshotConfirm, VmRow};
use vm::tui::forms::TextInput;
use vm::tui::ui;

fn sample_app() -> App {
    let mut app = App::new();
    app.rows = vec![
        VmRow {
            name: "web01".into(),
            state: "running".into(),
            ip: Some("10.1.1.25".into()),
            dominfo: Some("Name: web01\nCPU(s): 2\nMax memory: 2097152 KiB\n".into()),
        },
        VmRow {
            name: "db01".into(),
            state: "shut off".into(),
            ip: None,
            dominfo: None,
        },
    ];
    app.selected = 0;
    app
}

fn render(app: &mut App, width: u16, height: u16) {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| ui::draw(f, app))
        .unwrap_or_else(|e| panic!("render {width}x{height} failed: {e}"));
}

#[test]
fn renders_all_modes_across_terminal_sizes() {
    for (w, h) in [(120, 40), (80, 24), (79, 20), (60, 15), (40, 12), (20, 8)] {
        let mut app = sample_app();
        app.mode = Mode::Detail;
        render(&mut app, w, h);

        app.filter = "very-long-filter-value-that-exceeds-sidebar".into();
        app.mode = Mode::Filter;
        app.filter_input = TextInput::with_value("very-long-filter-value-that-exceeds-sidebar");
        render(&mut app, w, h);

        app.mode = Mode::EmptyState;
        app.filter = "nomatch".into();
        render(&mut app, w, h);

        app.filter.clear();
        app.mode = Mode::Help;
        render(&mut app, w, h);

        app.mode = Mode::ConfirmDelete;
        render(&mut app, w, h);

        app.mode = Mode::CreateForm;
        app.create.distros = vec!["debian:13".into(), "alpine:3.25".into()];
        app.create.distro_pulled = vec![true, false];
        app.create.name = TextInput::with_value("web02");
        app.create.user = TextInput::with_value("dev");
        app.create.password = TextInput::with_value("secret");
        app.create.scroll = 0;
        app.create.field = 13;
        render(&mut app, w, h);
        app.create.field = 2;
        app.create.network_mode = vm::config::NetworkMode::Bridge;
        app.create.bridge_hint = "br0".into();
        render(&mut app, w, h);

        app.mode = Mode::ResizeForm;
        app.resize = ResizeForm {
            field: 2,
            vm_name: "web01".into(),
            cpus: TextInput::with_value("2"),
            memory_gb: TextInput::with_value("4"),
            disk_gb: TextInput::with_value("50"),
            orig_cpus: 2,
            orig_memory_gb: 4,
            orig_disk_gb: 50,
        };
        render(&mut app, w, h);

        app.mode = Mode::Snapshots;
        app.snapshots.vm_name = "web01".into();
        app.snapshots.snaps = vec!["s1".into(), "s2".into(), "s3".into()];
        app.snapshots.selected = 2;
        app.snapshots.confirm = Some(SnapshotConfirm::Revert);
        render(&mut app, w, h);
    }
}
