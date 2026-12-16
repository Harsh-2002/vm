//! Pure render functions. No state mutation, no I/O.
//!
//! Layout (≥80 cols):
//!
//!   Header               (1 line)
//!   ┌──────────┬──────────────────┐
//!   │ Sidebar  │  Content pane    │   ← body, fills remaining height
//!   └──────────┴──────────────────┘
//!   Toast line           (1 line, only when a toast is active)
//!   ╭──────────────────────────────╮
//!   │ Action bar  (2 rows of keys) │   ← bordered panel, 4 lines incl. borders
//!   ╰──────────────────────────────╯
//!
//! Every render fn takes `&App`; styles come from `app.theme` exclusively.

use crate::tui::app::{App, CreateForm, FocusPane, Mode, Sort, Toast, VmRow};
use crate::tui::theme::Theme;
use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap},
    Frame,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let theme = app.theme.clone();

    // Build the action list once and decide the action-bar layout up front
    // so we know its exact height (and the body gets the leftover space).
    let actions = build_actions(app);
    let rows_of_actions = fit_action_rows(&actions, area.width.saturating_sub(4));
    let action_bar_h: u16 = (rows_of_actions.len() as u16).max(1) + 2; // rows + 2 border lines

    let toast_h: u16 = if app.current_toast().is_some() { 1 } else { 0 };

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // header
            Constraint::Min(3),    // body
            Constraint::Length(toast_h),
            Constraint::Length(action_bar_h),
        ])
        .split(area);

    draw_header(f, layout[0], app);

    if layout[1].width < 80 {
        draw_narrow_body(f, layout[1], app);
    } else {
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(28), Constraint::Min(40)])
            .split(layout[1]);
        draw_sidebar(f, body[0], app);
        draw_content(f, body[1], app);
    }

    if toast_h > 0 {
        draw_toast_line(f, layout[2], app);
    }
    draw_action_bar(f, layout[3], app, &rows_of_actions);

    // Modal overlay — confirm delete renders centered on top of everything.
    if let Mode::ConfirmDelete = app.mode {
        draw_confirm_dialog(f, area, app);
    }

    // Position the text cursor for active text-entry modes.
    match &app.mode {
        Mode::Filter => place_filter_cursor(f, app, layout[1], &theme),
        Mode::CreateForm => place_create_cursor(f, app, layout[1]),
        Mode::ResizeForm => place_resize_cursor(f, app, layout[1]),
        _ => {}
    }
}

// ── header ────────────────────────────────────────────────────────────────────

fn draw_header(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let running = app.rows.iter().filter(|r| r.state == "running").count();
    let total = app.rows.len();
    let summary = if app.filter.is_empty() {
        format!("{total} VMs · {running} running")
    } else {
        format!(
            "{}/{total} VMs · filter “{}”",
            app.visible_count(),
            app.filter
        )
    };

    let mut spans: Vec<Span<'_>> = vec![
        Span::raw(" "),
        Span::styled(format!("vm {VERSION}"), t.accent()),
        Span::styled("  •  ", Style::default().fg(t.text_faint)),
        Span::styled(app.host_label.clone(), t.text()),
        Span::styled("  •  ", Style::default().fg(t.text_faint)),
        Span::styled(summary, t.dim()),
    ];

    if app.orphan_count > 0 {
        spans.push(Span::styled("  •  ", Style::default().fg(t.text_faint)));
        spans.push(Span::styled(
            format!("! {} orphan · run `vm cleanup`", app.orphan_count),
            Style::default().fg(t.warn).add_modifier(Modifier::BOLD),
        ));
    }

    // Right-aligned context hint or spinner.
    let right_hint = if app.is_refreshing {
        format!("{} refreshing… ", t.spinner(app.tick))
    } else {
        match app.mode {
            Mode::Help => "any key to dismiss ".into(),
            _ => "[?] help  [Tab] focus  [q] quit ".into(),
        }
    };

    // Pad between left and right.
    let used_left: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    let pad = (area.width as usize).saturating_sub(used_left + right_hint.chars().count());
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(right_hint, t.faint()));

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

// ── sidebar ───────────────────────────────────────────────────────────────────

fn draw_sidebar(f: &mut Frame, area: Rect, app: &mut App) {
    let t = &app.theme;
    let focused = app.focused == FocusPane::Sidebar;

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.border_style(focused))
        .title(Span::styled(
            "  VIRTUAL MACHINES  ",
            Style::default()
                .fg(t.text_faint)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut cursor_y = inner.y;

    // Filter row (only when filtering or filter is set).
    if matches!(app.mode, Mode::Filter) || !app.filter.is_empty() {
        let active = matches!(app.mode, Mode::Filter);
        let val_width = inner.width.saturating_sub(3) as usize;
        let value = if active {
            app.filter_input.visible(val_width).0
        } else {
            app.filter.chars().take(val_width).collect()
        };
        let icon_style = if active { t.accent() } else { t.faint() };
        let line = Line::from(vec![
            Span::raw(" "),
            Span::styled("/", icon_style),
            Span::raw(" "),
            Span::styled(value, t.text()),
        ]);
        f.render_widget(
            Paragraph::new(line),
            Rect {
                x: inner.x,
                y: cursor_y,
                width: inner.width,
                height: 1,
            },
        );
        cursor_y = cursor_y.saturating_add(2); // blank line after filter
    }

    // Reserve 3 lines at the bottom for separator + "+ create new VM" row + blank.
    let reserved_bottom: u16 = 3;
    let avail_h = inner
        .height
        .saturating_sub(cursor_y - inner.y)
        .saturating_sub(reserved_bottom);

    let rows = app.visible();
    // Each item is 2 lines (name + state line) + 1 blank => 3 lines/item.
    let per_item: u16 = 3;
    let max_items = (avail_h / per_item) as usize;
    let scroll_start = if max_items > 0 && app.selected >= max_items {
        app.selected + 1 - max_items
    } else {
        0
    };
    let items: Vec<ListItem<'_>> = rows
        .iter()
        .enumerate()
        .skip(scroll_start)
        .take(max_items)
        .map(|(i, r)| {
            let selected = i == app.selected;
            let state_for_display = app.displayed_state(r);
            let sel_marker = if selected { "▶ " } else { "  " };
            let name_style = if selected {
                Style::default()
                    .fg(t.text)
                    .bg(t.surface)
                    .add_modifier(Modifier::BOLD)
            } else {
                t.text()
            };
            let line1 = Line::from(vec![
                Span::styled(sel_marker, t.accent()),
                Span::styled(
                    t.state_glyph(&state_for_display).to_string(),
                    Style::default().fg(t.state_color(&state_for_display)),
                ),
                Span::raw(" "),
                Span::styled(r.name.clone(), name_style),
            ]);
            let detail = match &r.ip {
                Some(ip) => format!("    {} · {}", state_for_display, ip),
                None => format!("    {}", state_for_display),
            };
            let line2 = Line::from(Span::styled(detail, t.faint()));
            ListItem::new(vec![line1, line2, Line::raw("")])
        })
        .collect();

    let list_h = (items.len() as u16) * per_item;
    let list_area = Rect {
        x: inner.x,
        y: cursor_y,
        width: inner.width,
        height: list_h,
    };
    f.render_widget(List::new(items), list_area);

    // [+] create new VM at the bottom of the sidebar.
    if inner.height >= 3 {
        let bottom_y = inner.y + inner.height - 2;
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" ─ ", t.faint()),
                Span::styled(
                    "─".repeat(inner.width.saturating_sub(4) as usize),
                    t.faint(),
                ),
                Span::raw(" "),
            ])),
            Rect {
                x: inner.x,
                y: bottom_y,
                width: inner.width,
                height: 1,
            },
        );
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw(" "),
                Span::styled("+", t.accent()),
                Span::raw(" "),
                Span::styled("create new VM", t.text()),
                Span::styled("    (c)", t.faint()),
            ])),
            Rect {
                x: inner.x,
                y: bottom_y + 1,
                width: inner.width,
                height: 1,
            },
        );
    }
}

// ── content pane ──────────────────────────────────────────────────────────────

fn draw_content(f: &mut Frame, area: Rect, app: &mut App) {
    let t = &app.theme;
    let focused = app.focused == FocusPane::Detail;
    let title = match &app.mode {
        Mode::CreateForm => "  CREATE VM  ".to_string(),
        Mode::ResizeForm => format!("  RESIZE {}  ", app.resize.vm_name),
        Mode::Help => "  HELP  ".to_string(),
        Mode::EmptyState => "".to_string(),
        Mode::Snapshots => format!("  SNAPSHOTS — {}  ", app.snapshots.vm_name),
        _ => app
            .selected_name()
            .map(|n| format!("  {n}  "))
            .unwrap_or_default(),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.border_style(focused))
        .title(Span::styled(
            title,
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    f.render_widget(block, area);

    match app.mode.clone() {
        Mode::Detail | Mode::ConfirmDelete | Mode::Filter => draw_detail(f, inner, app),
        Mode::CreateForm => draw_create(f, inner, app),
        Mode::ResizeForm => draw_resize(f, inner, app),
        Mode::Help => draw_help(f, inner, t),
        Mode::EmptyState => draw_empty(f, inner, app),
        Mode::Snapshots => draw_snapshots(f, inner, app),
    }
}

fn draw_snapshots(f: &mut Frame, area: Rect, app: &App) {
    use crate::tui::app::SnapshotConfirm;
    let t = &app.theme;
    let sv = &app.snapshots;

    if sv.snaps.is_empty() {
        let p = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled("  no snapshots yet.", t.dim())),
            Line::from(""),
            Line::from(vec![
                Span::raw("  Press "),
                Span::styled("[n]", t.accent()),
                Span::raw(" to create one (auto-named with timestamp)."),
            ]),
        ])
        .wrap(Wrap { trim: false });
        f.render_widget(p, area);
        return;
    }

    // Reserve a 2-line footer when a confirm is pending so the user sees
    // exactly which action they're about to commit to.
    let footer_h: u16 = if sv.confirm.is_some() { 2 } else { 0 };
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(footer_h)])
        .split(area);
    let visible_rows = (area.height.saturating_sub(footer_h)).max(1) as usize;
    let scroll_start = if sv.selected >= visible_rows {
        sv.selected + 1 - visible_rows
    } else {
        0
    };
    let items: Vec<ListItem> = sv
        .snaps
        .iter()
        .enumerate()
        .skip(scroll_start)
        .take(visible_rows)
        .map(|(i, name)| {
            let prefix = if i == sv.selected { "› " } else { "  " };
            let style = if i == sv.selected {
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD)
            } else {
                t.text()
            };
            ListItem::new(Line::from(vec![
                Span::styled(prefix, t.dim()),
                Span::styled(name.clone(), style),
            ]))
        })
        .collect();

    let list = List::new(items);
    f.render_widget(list, layout[0]);

    if let Some(c) = sv.confirm {
        let (verb, name) = match c {
            SnapshotConfirm::Revert => ("Revert", sv.selected_snap().unwrap_or("?")),
            SnapshotConfirm::Delete => ("Delete", sv.selected_snap().unwrap_or("?")),
        };
        let msg = Line::from(vec![
            Span::styled(" ", t.text()),
            Span::styled(
                verb,
                Style::default().fg(t.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" snapshot "),
            Span::styled(
                format!("'{name}'"),
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ),
            Span::raw("? "),
            Span::styled("[y]", t.accent()),
            Span::raw("es / "),
            Span::styled("[n]", t.accent()),
            Span::raw("o"),
        ]);
        f.render_widget(Paragraph::new(vec![Line::from(""), msg]), layout[1]);
    }
}

fn draw_detail(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let Some(row) = app.selected_row() else {
        draw_empty(f, area, app);
        return;
    };

    let inner = area.inner(Margin {
        horizontal: 2,
        vertical: 1,
    });
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    // Status banner (1 line, colored).
    let state = app.displayed_state(row);
    f.render_widget(
        Paragraph::new(Line::from(t.status_banner_span(&state))),
        Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        },
    );

    // Metadata rows or raw dominfo, depending on toggle.
    if app.show_raw_dominfo {
        let raw = row
            .dominfo
            .clone()
            .unwrap_or_else(|| "(loading dominfo…)".into());
        f.render_widget(
            Paragraph::new(raw)
                .style(t.dim())
                .scroll((app.detail_scroll, 0))
                .wrap(Wrap { trim: false }),
            Rect {
                x: inner.x,
                y: inner.y.saturating_add(2),
                width: inner.width,
                height: inner.height.saturating_sub(2),
            },
        );
        // Footer hint
        if inner.height >= 2 {
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("Press ", t.faint()),
                    Span::styled("[Shift+R]", t.accent()),
                    Span::styled(" to show structured view", t.faint()),
                ])),
                Rect {
                    x: inner.x,
                    y: inner.y + inner.height - 1,
                    width: inner.width,
                    height: 1,
                },
            );
        }
        return;
    }

    // Structured metadata table.
    let rows_meta = build_metadata_rows(row, t);
    let table_limit = inner.y + inner.height.saturating_sub(2);
    let mut y = inner.y.saturating_add(2); // skip status + 1 blank line
    for (label, value_span) in rows_meta {
        if y >= table_limit {
            break;
        }
        let label_padded = format!("{:<12}", label);
        let line = Line::from(vec![
            Span::raw("  "),
            Span::styled(label_padded, t.dim()),
            value_span,
        ]);
        f.render_widget(
            Paragraph::new(line),
            Rect {
                x: inner.x,
                y,
                width: inner.width,
                height: 1,
            },
        );
        y += 1;
    }

    // Section separator + heading for the secondary metadata.
    if inner.height > 5 && y < inner.y + inner.height - 4 {
        y += 1;
        f.render_widget(
            Paragraph::new(Line::from(t.section_heading_span("details"))),
            Rect {
                x: inner.x.saturating_add(2),
                y,
                width: inner.width.saturating_sub(4),
                height: 1,
            },
        );
        y += 1;
        for (label, value) in extract_secondary_meta(row) {
            if y >= table_limit {
                break;
            }
            let label_padded = format!("{:<12}", label);
            let line = Line::from(vec![
                Span::raw("  "),
                Span::styled(label_padded, t.dim()),
                Span::styled(value, t.text()),
            ]);
            f.render_widget(
                Paragraph::new(line),
                Rect {
                    x: inner.x,
                    y,
                    width: inner.width,
                    height: 1,
                },
            );
            y += 1;
        }
    }

    // Bottom hint
    if inner.height >= 2 {
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("Press ", t.faint()),
                Span::styled("[Shift+R]", t.accent()),
                Span::styled(" for raw  ", t.faint()),
                Span::styled("[Tab]", t.accent()),
                Span::styled(" focus", t.faint()),
            ])),
            Rect {
                x: inner.x,
                y: inner.y + inner.height - 1,
                width: inner.width,
                height: 1,
            },
        );
    }
}

fn build_metadata_rows<'a>(row: &'a VmRow, t: &'a Theme) -> Vec<(&'a str, Span<'a>)> {
    vec![
        (
            "IP",
            Span::styled(
                row.ip.clone().unwrap_or_else(|| "—".into()),
                if row.ip.is_some() {
                    t.text()
                } else {
                    t.faint()
                },
            ),
        ),
        ("Name", Span::styled(row.name.clone(), t.text())),
        (
            "State",
            Span::styled(
                row.state.clone(),
                Style::default().fg(t.state_color(&row.state)),
            ),
        ),
    ]
}

fn extract_secondary_meta(row: &VmRow) -> Vec<(String, String)> {
    let Some(raw) = &row.dominfo else {
        return vec![];
    };
    let mut keep: Vec<(String, String)> = Vec::new();
    let interesting: &[&str] = &[
        "UUID",
        "OS Type",
        "CPU(s)",
        "CPU time",
        "Max memory",
        "Used memory",
        "Persistent",
        "Autostart",
        "Network",
        "SSH target",
        "Distro",
    ];
    for line in raw.lines() {
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = line[..colon].trim();
        if !interesting.contains(&key) {
            continue;
        }
        let val = line[colon + 1..].trim();
        let pretty = match key {
            "Max memory" | "Used memory" => humanize_kib(val),
            "CPU(s)" => format!("{val} CPU"),
            _ => val.to_string(),
        };
        keep.push((key.to_string(), pretty));
    }
    keep
}

fn humanize_kib(s: &str) -> String {
    let trimmed = s.trim_end_matches(" KiB");
    if let Ok(n) = trimmed.parse::<u64>() {
        let gib = n as f64 / 1024.0 / 1024.0;
        if gib >= 1.0 {
            return format!("{gib:.2} GiB");
        }
        let mib = n as f64 / 1024.0;
        if mib >= 1.0 {
            return format!("{mib:.0} MiB");
        }
    }
    s.to_string()
}

fn draw_create(f: &mut Frame, area: Rect, app: &mut App) {
    let t = app.theme.clone();
    let inner = area.inner(Margin {
        horizontal: 2,
        vertical: 1,
    });
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let visible_rows = inner.height.saturating_sub(2) as usize;
    if visible_rows == 0 {
        return;
    }
    let c = &mut app.create;
    if c.field < c.scroll {
        c.scroll = c.field;
    }
    if c.field >= c.scroll + visible_rows {
        c.scroll = c.field + 1 - visible_rows;
    }
    let scroll = c.scroll;
    let c: &CreateForm = c;

    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("Tab/↑↓", t.accent()),
            Span::styled(" move · ", t.faint()),
            Span::styled("←/→ Space", t.accent()),
            Span::styled(" cycle/toggle · ", t.faint()),
            Span::styled("Enter", t.accent()),
            Span::styled(" create · ", t.faint()),
            Span::styled("Esc", t.accent()),
            Span::styled(" cancel", t.faint()),
        ])),
        Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        },
    );

    let labels = [
        "Name",
        "Distro",
        "Network",
        "CPUs",
        "RAM (GB)",
        "Disk (GB)",
        "User",
        "Password",
        "Nested virt",
        "Upgrade",
        "Swap",
        "Static IP",
        "Gateway",
        "Autostart",
    ];
    // Available width for the value column: total - bullet (2) - label
    // (11) - right margin (2).
    let val_width = (inner.width as usize).saturating_sub(2 + 11 + 2);
    let end = labels.len().min(scroll + visible_rows);
    for (row, i) in (scroll..end).enumerate() {
        let focused = i == c.field;
        let bullet = if focused { "▸ " } else { "  " };
        let label_pad = format!("{:<11}", labels[i]);
        let value = field_value(c, i, val_width);
        let label_style = if focused { t.accent() } else { t.dim() };
        let line = Line::from(vec![
            Span::styled(bullet, label_style),
            Span::styled(label_pad, label_style),
            Span::styled(value, t.text()),
        ]);
        f.render_widget(
            Paragraph::new(line),
            Rect {
                x: inner.x,
                y: inner.y + 2 + row as u16,
                width: inner.width,
                height: 1,
            },
        );
    }
}

fn draw_resize(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let inner = area.inner(Margin {
        horizontal: 2,
        vertical: 1,
    });
    let r = &app.resize;

    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("Tab/Shift-Tab", t.accent()),
            Span::styled(" move · ", t.faint()),
            Span::styled("Enter", t.accent()),
            Span::styled(" apply · ", t.faint()),
            Span::styled("Esc", t.accent()),
            Span::styled(" cancel", t.faint()),
        ])),
        Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        },
    );

    // CPU + RAM metadata changes take effect on next start; disk grow stops
    // the VM and leaves it stopped until started again.
    let note = Line::from(vec![Span::styled(
        "CPU/RAM apply after stop+start · disk grow stops the VM (start it after) · shrink unsupported.",
        t.faint(),
    )]);
    f.render_widget(
        Paragraph::new(note).wrap(Wrap { trim: true }),
        Rect {
            x: inner.x,
            y: inner.y + 1,
            width: inner.width,
            height: 2,
        },
    );

    let labels = ["CPUs", "RAM (GB)", "Disk (GB)"];
    let originals = [r.orig_cpus, r.orig_memory_gb, r.orig_disk_gb];
    let inputs = [&r.cpus, &r.memory_gb, &r.disk_gb];
    for (i, label) in labels.iter().enumerate() {
        let y = inner.y.saturating_add(4 + i as u16);
        if y >= inner.y + inner.height {
            break;
        }
        let focused = i == r.field;
        let bullet = if focused { "▸ " } else { "  " };
        let label_pad = format!("{:<11}", label);
        let value = inputs[i].value.clone();
        let label_style = if focused { t.accent() } else { t.dim() };
        let delta = match value.trim().parse::<u32>() {
            Ok(n) if n == originals[i] => String::new(),
            Ok(n) if n > originals[i] => format!("  (+{}, was {})", n - originals[i], originals[i]),
            Ok(n) => format!("  (-{}, was {})", originals[i] - n, originals[i]),
            Err(_) => format!("  (was {})", originals[i]),
        };
        let line = Line::from(vec![
            Span::styled(bullet, label_style),
            Span::styled(label_pad, label_style),
            Span::styled(value, t.text()),
            Span::styled(delta, t.faint()),
        ]);
        f.render_widget(
            Paragraph::new(line),
            Rect {
                x: inner.x,
                y,
                width: inner.width,
                height: 1,
            },
        );
    }
}

fn field_value(c: &CreateForm, i: usize, width: usize) -> String {
    match i {
        0 => c.name.visible(width).0,
        1 => match c.distros.get(c.distro_idx) {
            Some(name) => {
                let pulled = c.distro_pulled.get(c.distro_idx).copied().unwrap_or(false);
                let badge = if pulled {
                    "● pulled"
                } else {
                    "○ not pulled (auto-download)"
                };
                format!(
                    "{name}  ({}/{})   {badge}",
                    c.distro_idx + 1,
                    c.distros.len()
                )
            }
            None => String::new(),
        },
        2 => match c.network_mode {
            crate::config::NetworkMode::User => {
                "‹ user ›  NAT, no bridge needed (SSH via localhost port)".into()
            }
            crate::config::NetworkMode::Bridge => format!(
                "‹ bridge ›  LAN via {} (DHCP, or static IP below)",
                c.bridge_hint
            ),
            crate::config::NetworkMode::None => "‹ none ›  isolated, no network device".into(),
        },
        3 => c.cpus.visible(width).0,
        4 => c.memory_gb.visible(width).0,
        5 => c.disk_gb.visible(width).0,
        6 => {
            let v = &c.user.value;
            if v.trim().is_empty() {
                "(required — no default)".into()
            } else {
                c.user.visible(width).0
            }
        }
        7 => {
            // Mask the password as bullets so onlookers can't read it.
            let n = c.password.value.chars().count();
            if n == 0 {
                "(required — no default)".into()
            } else {
                "•".repeat(n.min(width))
            }
        }
        8 => {
            // Nested virt checkbox. `Space` / `←` / `→` toggle it.
            if c.nested {
                "[x] enabled  (host-passthrough)".into()
            } else {
                "[ ] disabled (host-model -vmx -svm)".into()
            }
        }
        9 => {
            // Run package_upgrade on first boot. `Space` toggles.
            if c.upgrade {
                "[x] enabled  (apt/dnf/apk/pacman upgrade — slower boot)".into()
            } else {
                "[ ] disabled (skip upgrade — default)".into()
            }
        }
        10 => {
            if c.swap.value.trim().is_empty() {
                "(blank = no swap; e.g. 1G, 512M, 2GB)".into()
            } else {
                c.swap.visible(width).0
            }
        }
        11 => {
            if c.ip.value.trim().is_empty() {
                "(bridge mode only; blank = DHCP; e.g. 10.1.1.50/24)".into()
            } else {
                c.ip.visible(width).0
            }
        }
        12 => {
            if c.gateway.value.trim().is_empty() {
                "(bridge mode only; required when Static IP is set)".into()
            } else {
                c.gateway.visible(width).0
            }
        }
        13 => {
            if c.autostart {
                "[x] enabled  (start at boot via systemd)".into()
            } else {
                "[ ] disabled (do not autostart)".into()
            }
        }
        _ => String::new(),
    }
}

fn place_create_cursor(f: &mut Frame, app: &App, body: Rect) {
    let narrow = body.width < 80;
    let c = &app.create;
    // Wide: sidebar 28 + border 1 + horizontal margin 2*2 + bullet 2 +
    // label 11 + right margin 2 = 49 columns of chrome.
    let (base_x, val_width) = if narrow {
        (body.x, (body.width as usize).saturating_sub(21))
    } else {
        (body.x + 28, (body.width as usize).saturating_sub(49))
    };
    let off: usize = match c.field {
        0 => c.name.visible(val_width).1,
        3 => c.cpus.visible(val_width).1,
        4 => c.memory_gb.visible(val_width).1,
        5 => c.disk_gb.visible(val_width).1,
        6 => c.user.visible(val_width).1,
        7 => c.password.visible(val_width).1,
        10 => c.swap.visible(val_width).1,
        11 => c.ip.visible(val_width).1,
        12 => c.gateway.visible(val_width).1,
        // 1 (distro), 2 (network), 8 (nested), 9 (upgrade),
        // 13 (autostart) — no text cursor.
        _ => return,
    };
    let inner_height = body.height.saturating_sub(4);
    let visible_rows = inner_height.saturating_sub(2) as usize;
    let row = c.field.saturating_sub(c.scroll);
    if visible_rows == 0 || row >= visible_rows {
        return;
    }
    let cx = base_x + 1 + 2 + 2 + 11 + off as u16;
    let cy = body.y + 4 + row as u16;
    f.set_cursor_position((cx, cy));
}

fn place_resize_cursor(f: &mut Frame, app: &App, body: Rect) {
    let narrow = body.width < 80;
    let r = &app.resize;
    let (base_x, val_width) = if narrow {
        (body.x, (body.width as usize).saturating_sub(21))
    } else {
        (body.x + 28, (body.width as usize).saturating_sub(49))
    };
    let off = match r.field {
        0 => r.cpus.visible(val_width).1,
        1 => r.memory_gb.visible(val_width).1,
        2 => r.disk_gb.visible(val_width).1,
        _ => return,
    };
    let inner_height = body.height.saturating_sub(4);
    let row = 4 + r.field;
    if inner_height as usize <= row {
        return;
    }
    let cx = base_x + 1 + 2 + 2 + 11 + off as u16;
    let cy = body.y + 2 + row as u16;
    f.set_cursor_position((cx, cy));
}

fn place_filter_cursor(f: &mut Frame, app: &App, body: Rect, _t: &Theme) {
    // Wide layout reserves 28 columns for the sidebar; narrow layout gives
    // the sidebar the whole body width.
    let inner_w = if body.width < 80 {
        body.width.saturating_sub(2)
    } else {
        26
    };
    let val_width = inner_w.saturating_sub(3) as usize;
    let off = app.filter_input.visible(val_width).1;
    let cx = body.x + 1 + 3 + off as u16;
    let cy = body.y + 1;
    f.set_cursor_position((cx, cy));
}

fn draw_help(f: &mut Frame, area: Rect, t: &Theme) {
    let inner = area.inner(Margin {
        horizontal: 3,
        vertical: 1,
    });
    let sections: &[(&str, &[(&str, &str)])] = &[
        (
            "Navigation",
            &[
                ("↑ ↓ / k j", "select VM in the sidebar"),
                ("Tab", "switch focus between sidebar and detail"),
                ("PgUp / PgDn", "scroll the detail pane"),
                ("/", "filter VMs by name (Esc clears in empty state)"),
                ("o", "cycle sort (name / state / ip)"),
            ],
        ),
        (
            "VM lifecycle",
            &[
                ("s · t · r", "start · stop · restart selected"),
                ("c", "create a new VM"),
                ("m", "modify CPU / RAM / disk"),
                ("p", "snapshots (list / create / revert / delete)"),
                ("d", "delete selected (with confirmation)"),
            ],
        ),
        (
            "View the console",
            &[
                ("e", "attach serial console (Ctrl-] to exit)"),
                ("v", "show native VNC connect info as a toast"),
                ("b", "open VNC in a browser (with QR for mobile)"),
            ],
        ),
        (
            "View toggles",
            &[("Shift+R", "structured view ↔ raw VM info")],
        ),
        (
            "General",
            &[
                ("?", "this screen"),
                ("q · Esc", "go back / quit"),
                ("Ctrl-C", "force quit"),
            ],
        ),
    ];

    let mut y = inner.y;
    for (title, rows) in sections {
        if y >= inner.y + inner.height {
            break;
        }
        f.render_widget(
            Paragraph::new(Line::from(t.section_heading_span(title))),
            Rect {
                x: inner.x,
                y,
                width: inner.width,
                height: 1,
            },
        );
        y += 1;
        for (key, label) in *rows {
            if y >= inner.y + inner.height {
                break;
            }
            let line = Line::from(vec![
                Span::raw("  "),
                Span::styled(format!("{key:<14}"), t.accent()),
                Span::styled((*label).to_string(), t.text()),
            ]);
            f.render_widget(
                Paragraph::new(line),
                Rect {
                    x: inner.x,
                    y,
                    width: inner.width,
                    height: 1,
                },
            );
            y += 1;
        }
        y += 1;
    }
}

fn draw_empty(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let filtered = !app.filter.is_empty() && !app.rows.is_empty();
    let art = [
        "                                    ",
        "       ╔═══════════════╗            ",
        "       ║  ▁▁▁▁▁▁▁▁▁▁▁  ║            ",
        "       ║  ▍ ▍ ▍ ▍ ▍ ▍  ║            ",
        "       ║  ▔▔▔▔▔▔▔▔▔▔▔  ║            ",
        "       ╚═══════════════╝            ",
        "                                    ",
    ];
    let mut lines: Vec<Line<'_>> = art
        .iter()
        .map(|s| Line::from(Span::styled(s.to_string(), t.faint())))
        .collect();
    lines.push(Line::raw(""));
    if filtered {
        lines.push(
            Line::from(Span::styled(
                format!("No VMs match \"/{}\".", app.filter),
                t.bold(),
            ))
            .alignment(Alignment::Center),
        );
        lines.push(Line::raw(""));
        lines.push(
            Line::from(vec![
                Span::styled("Press ", t.dim()),
                Span::styled("[Esc]", t.accent()),
                Span::styled(" to clear the filter or ", t.dim()),
                Span::styled("[/]", t.accent()),
                Span::styled(" to edit it.", t.dim()),
            ])
            .alignment(Alignment::Center),
        );
    } else {
        lines.push(
            Line::from(Span::styled("No virtual machines yet.", t.bold()))
                .alignment(Alignment::Center),
        );
        lines.push(Line::raw(""));
        lines.push(
            Line::from(vec![
                Span::styled("Press ", t.dim()),
                Span::styled("[c]", t.accent()),
                Span::styled(" to create your first VM.", t.dim()),
            ])
            .alignment(Alignment::Center),
        );
        lines.push(
            Line::from(vec![
                Span::styled("Or run ", t.faint()),
                Span::styled("vm doctor", t.accent()),
                Span::styled(" in a shell to check the host setup.", t.faint()),
            ])
            .alignment(Alignment::Center),
        );
    }

    let total = lines.len() as u16;
    let pad_top = area.height.saturating_sub(total) / 2;
    let rect = Rect {
        x: area.x,
        y: area.y + pad_top,
        width: area.width,
        height: total.min(area.height),
    };
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .alignment(Alignment::Center),
        rect,
    );
}

fn draw_narrow_body(f: &mut Frame, area: Rect, app: &mut App) {
    match app.mode {
        Mode::CreateForm | Mode::ResizeForm | Mode::Help | Mode::Snapshots => {
            draw_content(f, area, app);
        }
        _ => draw_sidebar(f, area, app),
    }
}

// ── toast + action bar ────────────────────────────────────────────────────────

fn draw_toast_line(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    if let Some(toast) = app.current_toast() {
        let (text, style) = match toast {
            Toast::Ok(m) => (
                m.clone(),
                Style::default().fg(t.ok).add_modifier(Modifier::BOLD),
            ),
            Toast::Err(m) => (
                m.clone(),
                Style::default().fg(t.err).add_modifier(Modifier::BOLD),
            ),
        };
        let line = Line::from(vec![
            Span::raw(" "),
            Span::styled("●", style),
            Span::raw(" "),
            Span::styled(text, t.text()),
        ]);
        f.render_widget(Paragraph::new(line), area);
    }
}

/// All actions surfaced in the action bar for the current mode, in display
/// order. Returns owned tuples of static strings so the caller can reflow.
fn build_actions(app: &App) -> Vec<(&'static str, &'static str, bool)> {
    // Use the *displayed* state so when the user presses Start, the row
    // immediately shows "starting…" and the Start button dims without a
    // wrong-direction flicker before the real state catches up.
    let state = app
        .selected_row()
        .map(|r| app.displayed_state(r))
        .unwrap_or_default();
    let active = !state.is_empty() && state != "shut off";
    let in_transition = state.ends_with('…');
    let has_selection = !app.rows.is_empty();

    if matches!(app.mode, Mode::CreateForm) {
        vec![
            ("Tab", "Move", true),
            ("Space/←→", "Cycle/Toggle", true),
            ("Enter", "Create", true),
            ("Esc", "Cancel", true),
        ]
    } else if matches!(app.mode, Mode::Snapshots) {
        let has_sel = !app.snapshots.snaps.is_empty();
        if app.snapshots.confirm.is_some() {
            vec![
                ("y", "Confirm", true),
                ("n", "Cancel", true),
                ("Esc", "Cancel", true),
            ]
        } else {
            vec![
                ("n", "New", true),
                ("r", "Revert", has_sel),
                ("d", "Delete", has_sel),
                ("Esc", "Back", true),
            ]
        }
    } else if matches!(app.mode, Mode::ResizeForm) {
        vec![
            ("Tab", "Move", true),
            ("Enter", "Apply", true),
            ("Esc", "Cancel", true),
        ]
    } else if matches!(app.mode, Mode::ConfirmDelete) {
        vec![
            ("y", "Confirm Delete", true),
            ("n", "Cancel", true),
            ("Esc", "Cancel", true),
        ]
    } else {
        // Order matters: lifecycle first, then create/view/utility.
        vec![
            ("s", "Start", has_selection && !active && !in_transition),
            ("t", "Stop", has_selection && active && !in_transition),
            ("r", "Restart", has_selection && active && !in_transition),
            ("e", "Console", has_selection && active && !in_transition),
            ("b", "Browser", has_selection && active && !in_transition),
            ("d", "Delete", has_selection),
            ("c", "Create", true),
            ("m", "Modify", has_selection),
            ("p", "Snapshots", has_selection),
            ("v", "VNC info", has_selection && active && !in_transition),
            ("/", "Filter", true),
            ("o", "Sort", true),
            ("?", "Help", true),
            ("q", "Quit", true),
        ]
    }
}

/// `[k] Label` button width in terminal cells.
fn button_width(key: &str, label: &str) -> u16 {
    // `[` `key` `]` ` ` `label`
    (1 + key.chars().count() + 1 + 1 + label.chars().count()) as u16
}

/// Greedily pack action buttons into rows that each fit `max_w` cells.
/// Most terminals show the action bar on a single line; very narrow ones
/// wrap to 2 or 3 rows automatically.
fn fit_action_rows<'a>(
    items: &[(&'a str, &'a str, bool)],
    max_w: u16,
) -> Vec<Vec<(&'a str, &'a str, bool)>> {
    const GAP: u16 = 3; // separator between buttons
    const LEAD: u16 = 2; // leading indent inside the action bar
    let mut rows: Vec<Vec<(&str, &str, bool)>> = vec![];
    let mut current: Vec<(&str, &str, bool)> = vec![];
    let mut width: u16 = LEAD;
    for item in items {
        let bw = button_width(item.0, item.1);
        let extra = if current.is_empty() { bw } else { GAP + bw };
        if !current.is_empty() && width + extra > max_w {
            rows.push(std::mem::take(&mut current));
            width = LEAD + bw;
            current.push(*item);
        } else {
            current.push(*item);
            width += extra;
        }
    }
    if !current.is_empty() {
        rows.push(current);
    }
    rows
}

fn draw_action_bar(f: &mut Frame, area: Rect, app: &mut App, rows: &[Vec<(&str, &str, bool)>]) {
    let t = &app.theme;

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.border_style(false));
    let inner = block.inner(area);
    f.render_widget(block, area);

    for (i, row) in rows.iter().enumerate() {
        if i as u16 >= inner.height {
            break;
        }
        let row_area = Rect {
            x: inner.x,
            y: inner.y + i as u16,
            width: inner.width,
            height: 1,
        };
        draw_action_row(f, row_area, t, row);
    }
}

fn draw_action_row(f: &mut Frame, area: Rect, t: &Theme, items: &[(&str, &str, bool)]) {
    let mut spans: Vec<Span<'_>> = vec![Span::raw("  ")];
    for (i, (key, label, enabled)) in items.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("   "));
        }
        let key_style = if *enabled {
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.text_faint)
        };
        let lbl_style = if *enabled {
            t.text()
        } else {
            t.faint().add_modifier(Modifier::DIM)
        };
        spans.push(Span::styled("[", t.faint()));
        spans.push(Span::styled((*key).to_string(), key_style));
        spans.push(Span::styled("]", t.faint()));
        spans.push(Span::raw(" "));
        spans.push(Span::styled((*label).to_string(), lbl_style));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

// ── confirm-delete modal ──────────────────────────────────────────────────────

fn draw_confirm_dialog(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let name = app.selected_name().unwrap_or_default();

    // Wide enough that the explanation doesn't wrap, with room for two
    // visually-distinct yes/no buttons drawn as their own bordered boxes.
    let dialog_w: u16 = 64;
    let dialog_h: u16 = 13;
    let r = centered(area, dialog_w, dialog_h);

    f.render_widget(Clear, r);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.err))
        .title(Span::styled(
            "  ⚠  Delete VM  ",
            Style::default().fg(t.err).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(r);
    f.render_widget(block, r);

    if inner.width < 40 || inner.height < 8 {
        let compact = vec![
            Line::from(vec![
                Span::styled("Delete ", t.text()),
                Span::styled(
                    format!("'{name}'"),
                    Style::default().fg(t.err).add_modifier(Modifier::BOLD),
                ),
                Span::styled("?", t.text()),
            ]),
            Line::from(vec![
                Span::styled(
                    "[y]",
                    Style::default().fg(t.err).add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Delete   ", t.text()),
                Span::styled("[n]", t.accent()),
                Span::styled(" Cancel", t.text()),
            ]),
        ];
        f.render_widget(
            Paragraph::new(compact).wrap(Wrap { trim: false }),
            Rect {
                x: inner.x,
                y: inner.y,
                width: inner.width,
                height: inner.height.min(2),
            },
        );
        return;
    }

    // Top: question + explanation. Interior width = dialog_w - 2 = 62 cols.
    let body = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled("  Delete ", t.text()),
            Span::styled(
                format!("'{name}'"),
                Style::default().fg(t.err).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ?", t.text()),
        ]),
        Line::raw(""),
        Line::from(Span::styled(
            "  This permanently removes the VM's disk, metadata",
            t.dim(),
        )),
        Line::from(Span::styled(
            "  and cloud-init seed. It cannot be undone.",
            t.dim(),
        )),
        Line::raw(""),
    ];
    f.render_widget(
        Paragraph::new(body).wrap(Wrap { trim: false }),
        Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 7,
        },
    );

    // Buttons: two boxed regions side by side near the bottom of the modal.
    // Delete is destructive (err palette); Cancel is neutral (accent).
    let row_y = inner.y + inner.height - 3;
    let btn_h: u16 = 3;
    let btn1_w: u16 = 18;
    let btn2_w: u16 = 14;
    let gap: u16 = 4;
    let total_w = btn1_w + gap + btn2_w;
    let row_x = inner.x + (inner.width.saturating_sub(total_w)) / 2;

    let btn1 = Rect {
        x: row_x,
        y: row_y,
        width: btn1_w,
        height: btn_h,
    };
    f.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(t.err)),
        btn1,
    );
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                "[y]",
                Style::default().fg(t.err).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " Delete",
                Style::default().fg(t.err).add_modifier(Modifier::BOLD),
            ),
        ]))
        .alignment(Alignment::Center),
        Rect {
            x: btn1.x,
            y: btn1.y + 1,
            width: btn1.width,
            height: 1,
        },
    );

    let btn2 = Rect {
        x: row_x + btn1_w + gap,
        y: row_y,
        width: btn2_w,
        height: btn_h,
    };
    f.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(t.border)),
        btn2,
    );
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("[n]", t.accent()),
            Span::styled(" Cancel", t.text()),
        ]))
        .alignment(Alignment::Center),
        Rect {
            x: btn2.x,
            y: btn2.y + 1,
            width: btn2.width,
            height: 1,
        },
    );
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect {
        x,
        y,
        width: w.min(area.width),
        height: h.min(area.height),
    }
}

// Keep Sort referenced so import isn't unused.
#[allow(dead_code)]
fn _sort_export(_: Sort) {}
