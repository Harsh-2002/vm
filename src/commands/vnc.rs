use crate::cmd::{exec, have, require, run as cmd_run};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::qemu::{Vm, VncEndpoint};
use std::path::Path;
use std::process::Command;

const DEFAULT_WS_PORT: u16 = 6080;
const NOVNC_DIRS: &[&str] = &[
    "/usr/share/novnc",         // Debian, Ubuntu
    "/usr/share/webapps/novnc", // Alpine
    "/usr/share/noVNC",         // Fedora, Rocky
];

pub fn run(cfg: &Config, name: &str, open: bool, browser: bool) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_running(name)?;
    let ep = vm
        .vnc_endpoint(name)
        .ok_or_else(|| Error::User(format!("'{name}' has no VNC display configured.")))?;
    let vmcfg = vm.load_config(name)?;
    let bind = {
        let stored = vmcfg.vnc_bind.trim();
        if stored.is_empty() {
            cfg.vnc.bind.clone()
        } else {
            stored.to_string()
        }
    };
    let bind = bind.as_str();

    if browser {
        return run_browser(name, bind, ep);
    }

    print_info(name, bind, ep);

    if open {
        // 0.0.0.0 means "listen on all interfaces" — a local viewer should
        // still dial loopback, not the literal 0.0.0.0.
        let target_host = if bind == "0.0.0.0" || bind == "::" {
            "127.0.0.1"
        } else {
            bind
        };
        // Use the double-colon explicit-port form — every modern viewer
        // accepts it, where `host:port` is misread as `host:display`.
        let target = format!("{target_host}::{}", ep.port);

        for prog in ["remote-viewer", "vncviewer", "tigervnc-viewer", "vinagre"] {
            if have(prog) {
                let _ = Command::new(prog).arg(&target).spawn();
                return Ok(());
            }
        }
        eprintln!("(no local viewer found — copy a command above to your laptop)");
    }
    Ok(())
}

/// Spin up a noVNC websocket bridge in the foreground and print a URL the
/// user can open in any browser on the LAN. Ctrl-C tears the bridge down.
fn run_browser(name: &str, bind: &str, ep: VncEndpoint) -> Result<()> {
    require("websockify")?;
    let novnc = NOVNC_DIRS
        .iter()
        .find(|p| Path::new(p).join("vnc_lite.html").exists())
        .copied()
        .ok_or_else(|| {
            Error::User(
                "noVNC not installed. Try: apt-get install novnc  (or your distro's equivalent)"
                    .into(),
            )
        })?;

    let dial = if bind == "0.0.0.0" || bind == "::" {
        "127.0.0.1"
    } else {
        bind
    };
    let host_ip = detect_host_ip().unwrap_or_else(|| "<this-host>".into());

    let url = format!(
        "http://{host_ip}:{DEFAULT_WS_PORT}/vnc_lite.html?host={host_ip}&port={DEFAULT_WS_PORT}&autoconnect=true&resize=scale&reconnect=true",
    );

    println!("Browser VNC for '{name}':");
    println!("  Open in any browser on this LAN:");
    println!("    {url}");
    println!();
    print_qr(&url);
    println!();
    println!("Press Ctrl-C to stop the bridge.");
    println!();

    // exec replaces vm with websockify; on Ctrl-C the shell gets SIGINT
    // and websockify exits cleanly. exec only returns on error.
    exec(
        "websockify",
        [
            "--web",
            novnc,
            &format!("0.0.0.0:{DEFAULT_WS_PORT}"),
            &format!("{dial}:{}", ep.port),
        ],
    )
}

/// Best-effort: first non-loopback IPv4 from `hostname -I`.
fn detect_host_ip() -> Option<String> {
    let out = cmd_run("hostname", ["-I"]).ok()?;
    out.split_whitespace()
        .find(|s| !s.starts_with("127.") && s.contains('.'))
        .map(str::to_string)
}

/// Render an ASCII QR of the given URL using Unicode half-block glyphs.
/// Lets the user scan the URL from a phone instead of typing it.
/// Errors are tolerated silently — the URL above is the authoritative copy.
fn print_qr(url: &str) {
    use qrcode::render::unicode::Dense1x2;
    use qrcode::{EcLevel, QrCode, Version};

    // Use M error correction and let the encoder pick the version — keeps
    // the QR compact (a typical 65-char URL fits in version 4 ≈ 33×33,
    // rendered with Dense1x2 that's ~33 cols × 17 rows of terminal cells).
    let code = match QrCode::with_error_correction_level(url, EcLevel::M) {
        Ok(c) => c,
        Err(_) => return, // too long or other rendering issue
    };
    let _ = Version::Normal; // referenced only to ensure import is used
    let art = code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        // ↑ inverted so the QR is bright on a dark terminal. Most VNC
        // homelab users run dark themes; this scans cleanly.
        .quiet_zone(true)
        .build();
    for line in art.lines() {
        println!("    {line}");
    }
}

fn print_info(name: &str, bind: &str, ep: VncEndpoint) {
    use crate::style as s;
    let host = host_label().unwrap_or_else(|| "this-host".into());
    let display_host = if bind == "0.0.0.0" || bind == "::" {
        host.as_str()
    } else {
        bind
    };

    println!(
        "{} {}",
        s::accent("VNC for"),
        s::accent(format!("'{name}'"))
    );
    println!("  {}     {bind}", s::label("bind"));
    println!("  {}  :{}", s::label("display"), ep.display);
    println!("  {}     {}", s::label("port"), ep.port);
    println!();
    println!("{}", s::label("From a VNC viewer:"));
    println!(
        "  {} {display_host}:{}           {}",
        s::cmd("vncviewer"),
        ep.display,
        s::dim("# canonical: host:display")
    );
    println!(
        "  {} {display_host}::{}        {}",
        s::cmd("vncviewer"),
        ep.port,
        s::dim("# explicit port form (always works)")
    );
    println!();
    println!("{}", s::label("From macOS Screen Sharing:"));
    println!("  {} vnc://{display_host}:{}", s::cmd("open"), ep.port);

    if bind == "127.0.0.1" {
        println!();
        println!("{}", s::label("Loopback bind — first tunnel via SSH:"));
        println!(
            "  {} -L {p}:127.0.0.1:{p} root@{host}",
            s::cmd("ssh"),
            p = ep.port
        );
        println!("  {}", s::dim("# then on your laptop:"));
        println!("  {} vnc://127.0.0.1:{p}", s::cmd("open"), p = ep.port);
    } else {
        println!();
        println!(
            "{}",
            s::dim(format!(
                "(no VNC password by default — only expose '{name}' on trusted networks)"
            ))
        );
    }
}

fn host_label() -> Option<String> {
    let s = cmd_run("hostname", std::iter::empty::<&str>()).ok()?;
    let s = s.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}
