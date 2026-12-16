use clap::{Args, Parser, Subcommand};
use clap_complete::Shell;
use std::path::PathBuf;
use std::process::ExitCode;
use vm::commands;
use vm::config::{Config, NetworkMode};
use vm::error::Result;
use vm::util;

#[derive(Parser)]
#[command(
    name = "vm",
    version,
    about = "Thin, opinionated CLI for managing KVM/QEMU VMs.",
    long_about = None,
)]
struct Cli {
    /// Path to config file (defaults to /etc/vm/config.yml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// Subcommand (omit to launch the interactive TUI).
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
#[allow(clippy::enum_variant_names)]
enum Cmd {
    /// First-run setup: launches the TUI onboarding wizard. Writes
    /// /etc/vm/config.yml and prepares dirs.
    Init {
        /// Non-interactive: skip the wizard and write default config.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Overwrite an existing config file.
        #[arg(long)]
        force: bool,
    },

    /// Create and start a VM.
    #[command(alias = "run")]
    Create {
        /// VM name.
        name: String,
        /// Distro tag (e.g. ubuntu:24.04, debian:13). Uses default if omitted.
        distro: Option<String>,
        /// CPU count (no hyperthreading involved — each is a full CPU thread).
        #[arg(short = 'c', long)]
        cpus: Option<u32>,
        /// RAM in GB.
        #[arg(short = 'm', long = "memory")]
        memory_gb: Option<u32>,
        /// Disk in GB.
        #[arg(short = 's', long = "disk")]
        disk_gb: Option<u32>,
        /// Login user (required — vm has no default).
        #[arg(short = 'u', long)]
        user: Option<String>,
        /// Plaintext password (required — vm has no default).
        #[arg(short = 'p', long)]
        password: Option<String>,
        /// Do NOT autostart on host boot.
        #[arg(long)]
        no_autostart: bool,
        /// Disable nested virtualization for this VM (host-model -vmx -svm).
        /// Default is enabled (host-passthrough).
        #[arg(long)]
        no_nested: bool,
        /// Run `apt/dnf/apk/pacman upgrade` on first boot. Adds 1–5 min
        /// to boot time; off by default.
        #[arg(long)]
        upgrade: bool,
        /// Create a persistent swap file (e.g. 1G, 512M, 2GB).
        #[arg(long, value_name = "SIZE")]
        swap: Option<String>,
        /// Static IPv4 in CIDR form (e.g. 10.1.1.50/24). Default = DHCP.
        #[arg(long, value_name = "CIDR")]
        ip: Option<String>,
        /// IPv4 default gateway. Required when --ip is given.
        #[arg(long, value_name = "IP")]
        gateway: Option<String>,
        /// Network mode: user (NAT, no bridge needed), bridge (LAN), or none.
        /// Defaults to `network.mode` from config (user, or bridge if --bridge is given).
        #[arg(long, value_name = "MODE")]
        network: Option<String>,
        /// Linux bridge name for bridge networking (overrides config bridge).
        #[arg(long, value_name = "BRIDGE")]
        bridge: Option<String>,
    },

    /// Delete a VM and all its data.
    #[command(alias = "delete")]
    Rm {
        name: String,
        /// Skip the confirmation prompt.
        #[arg(short = 'f', long)]
        force: bool,
    },

    /// Clone an existing VM into a new one (live or offline).
    ///
    /// Auto-detects mode: live (snapshot + blockcommit, zero downtime)
    /// when the source is running with a responsive qemu-guest-agent;
    /// offline when the source is stopped. Pass `--stop` to allow a
    /// brief downtime instead. Recovers source's user + password hash
    /// from its cloud-init seed; regenerates the seed with a fresh
    /// instance-id so cloud-init re-runs (new hostname, fresh SSH host
    /// keys, new machine-id).
    Clone {
        /// Source VM name.
        src: String,
        /// Destination VM name.
        dst: String,
        /// Force live clone via snapshot + blockcommit. Fails if the
        /// source is stopped or qemu-guest-agent is not responsive.
        #[arg(long, conflicts_with = "stop")]
        live: bool,
        /// Stop the source before cloning, restart after. Use this if
        /// you want a clean offline clone of a running VM that doesn't
        /// have qemu-guest-agent installed.
        #[arg(long)]
        stop: bool,
        /// CPU count for the clone (defaults to source's).
        #[arg(short = 'c', long)]
        cpus: Option<u32>,
        /// RAM in GB for the clone (defaults to source's).
        #[arg(short = 'm', long = "memory")]
        memory_gb: Option<u32>,
        /// Disk in GB for the clone (defaults to source's; must be >= source).
        #[arg(short = 's', long = "disk")]
        disk_gb: Option<u32>,
        /// Do NOT autostart on host boot.
        #[arg(long)]
        no_autostart: bool,
        /// Disable nested virtualization for the clone.
        #[arg(long)]
        no_nested: bool,
        /// Network mode for the clone (defaults to source VM's mode).
        #[arg(long, value_name = "MODE")]
        network: Option<String>,
        /// Linux bridge name for bridge networking (defaults to source/config).
        #[arg(long, value_name = "BRIDGE")]
        bridge: Option<String>,
    },

    /// Start one or more stopped VMs (or `--all`).
    Start {
        names: Vec<String>,
        #[arg(long)]
        all: bool,
    },
    /// Graceful shutdown of one or more VMs (or `--all`; add `--wait` to
    /// block until the VM actually exits).
    Stop {
        names: Vec<String>,
        #[arg(long)]
        all: bool,
        /// Wait until the VM actually exits (force power-off after timeout).
        #[arg(long)]
        wait: bool,
    },
    /// Reboot one or more VMs (or `--all`).
    #[command(alias = "reboot")]
    Restart {
        names: Vec<String>,
        #[arg(long)]
        all: bool,
    },
    /// Force power-off one or more VMs (or `--all`).
    Kill {
        names: Vec<String>,
        #[arg(long)]
        all: bool,
    },

    /// Attach to the VM's serial console (Ctrl-] to detach).
    Console { name: String },

    /// SSH into a VM directly (resolves login user + IP, then execs ssh).
    Ssh { name: String },

    /// Run a one-off command in a VM over SSH. Use `--` to separate vm
    /// flags from the command, e.g. `vm exec web01 -- uptime -p`.
    Exec {
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        cmd: Vec<String>,
    },

    /// List all VMs.
    #[command(alias = "ps")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    /// Show VM details.
    Inspect { name: String },
    /// Show VM IPv4.
    Ip { name: String },
    /// Print a ready-to-use ssh command.
    SshCmd { name: String },

    /// Print VNC connection info (and optionally open a viewer or browser bridge).
    Vnc {
        name: String,
        /// Try to launch a local VNC viewer (remote-viewer, vncviewer, ...).
        #[arg(long)]
        open: bool,
        /// Spawn a noVNC websocket bridge on port 6080 and print a browser URL.
        /// Requires `websockify` and `novnc` to be installed.
        #[arg(short = 'b', long)]
        browser: bool,
    },

    /// List configured distros.
    Distros {
        #[arg(long)]
        json: bool,
    },
    /// List downloaded base images.
    Images {
        #[arg(long)]
        json: bool,
    },
    /// Download or update base images. Explicit distro names are always
    /// re-downloaded atomically; `--all` pulls missing images (add `--force`
    /// to refresh every image after built-in URLs change).
    Pull {
        /// Distro tag(s) to download/update (e.g. debian:13).
        distros: Vec<String>,
        /// Pull every configured distro for this architecture.
        #[arg(long)]
        all: bool,
        /// With --all, re-download images that already exist.
        #[arg(long)]
        force: bool,
    },

    /// Change CPU count (stop and start the VM to apply).
    SetCpu { name: String, vcpus: u32 },
    /// Change RAM in GB (stop and start the VM to apply).
    SetRam { name: String, gb: u32 },
    /// Grow the disk (e.g. +50G or 200G).
    ResizeDisk { name: String, size: String },

    /// Reclaim space from VMs deleted out-of-band (metadata removed).
    /// Lists orphan disks, seed files, and stale runtime sockets/pidfiles.
    Cleanup {
        /// Skip the confirmation prompt.
        #[arg(short = 'f', long)]
        force: bool,
    },

    /// Manage VM snapshots (create, list, revert, rm, rotate).
    Snap {
        #[command(subcommand)]
        sub: SnapCmd,
    },

    /// Package a VM into a portable .vm.tar archive.
    Export {
        /// VM name.
        name: String,
        /// Destination tarball path.
        out: PathBuf,
        /// Force live mode (--quiesce snapshot, no downtime).
        /// Requires qemu-guest-agent to be responsive.
        #[arg(long, conflicts_with = "stop")]
        live: bool,
        /// Force offline mode: stop the VM, convert, restart.
        #[arg(long, conflicts_with = "live")]
        stop: bool,
        /// After export, prune older tarballs in this directory.
        #[arg(long, requires = "keep")]
        rotate_dir: Option<PathBuf>,
        /// Keep N newest tarballs (used with --rotate-dir).
        #[arg(long, requires = "rotate_dir")]
        keep: Option<u32>,
    },

    /// Restore a VM from a .vm.tar archive.
    Import {
        /// Tarball path.
        tarball: PathBuf,
        /// New VM name (overrides the name baked into the tarball).
        #[arg(long)]
        name: Option<String>,
        /// Bridge to attach (implies bridge network mode when --network is omitted).
        #[arg(long)]
        bridge: Option<String>,
        /// Network mode for the imported VM (defaults to tarball/config).
        #[arg(long, value_name = "MODE")]
        network: Option<String>,
        /// Skip sha256 verification of disk.qcow2.
        #[arg(long)]
        skip_verify: bool,
    },

    /// Check host dependencies (and optionally install them).
    Doctor {
        /// After listing what's missing, install it.
        #[arg(long)]
        install: bool,
        /// Non-interactive: assume yes to the install prompt.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Print shell completion script (bash | zsh | fish | elvish | powershell).
    Completions { shell: Shell },
}

#[derive(Subcommand)]
enum SnapCmd {
    /// Take a snapshot of a VM.
    Create(SnapCreateArgs),
    /// List a VM's snapshots.
    List { name: String },
    /// Revert a VM to a named snapshot.
    Revert(SnapRevertArgs),
    /// Delete a named snapshot.
    Rm { name: String, snap: String },
    /// Keep only the newest N snapshots, deleting the rest.
    Rotate {
        name: String,
        #[arg(long)]
        keep: u32,
    },
}

#[derive(Args)]
struct SnapCreateArgs {
    name: String,
    snap: String,
    /// Use qemu-guest-agent to flush guest filesystems before snapshotting.
    #[arg(long)]
    quiesce: bool,
}

#[derive(Args)]
struct SnapRevertArgs {
    name: String,
    snap: String,
    /// Force the VM running after revert (regardless of snapshot's recorded state).
    #[arg(long)]
    running: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    // `completions` and `doctor` are diagnostic/informational and can run
    // without root; `doctor --install` checks root itself.
    let needs_root = !matches!(
        cli.cmd,
        Some(Cmd::Completions { .. }) | Some(Cmd::Doctor { .. })
    );
    if needs_root && !util::is_root() {
        eprintln!("vm: must run as root.");
        return ExitCode::from(1);
    }

    let cfg_path = cli
        .config
        .clone()
        .unwrap_or_else(|| PathBuf::from("/etc/vm/config.yml"));

    match dispatch(&cli, &cfg_path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // Stderr is the canonical place for error output. The Error:
            // prefix is colored red+bold if the parent process attached a
            // TTY; piped/redirected stderr gets plain text automatically.
            eprintln!("{} {e}", vm::style::err("Error:"));
            ExitCode::from(1)
        }
    }
}

fn dispatch(cli: &Cli, cfg_path: &std::path::Path) -> Result<()> {
    // No subcommand → launch the interactive TUI.
    let Some(cmd) = &cli.cmd else {
        if !cfg_path.exists() {
            // First-run experience. Guides through bridge, SSH keys,
            // storage paths and (optionally) a first image pull, then
            // writes /etc/vm/config.yml. Falls back to the old
            // text-only error if the TUI can't open (no PTY, etc).
            if let Err(e) = vm::tui::onboard::run(cfg_path) {
                return Err(vm::error::Error::User(format!(
                    "onboarding failed: {e}\nFall back to: sudo vm init --yes"
                )));
            }
        }
        let cfg = Config::load(Some(cfg_path))?;
        return vm::tui::run(&cfg);
    };

    // Commands handled before general config-dependent dispatch (doctor
    // still loads the config so custom QEMU/firmware paths are honored).
    match cmd {
        Cmd::Init { yes, force } => return commands::init::run(cfg_path, *yes, *force),
        Cmd::Doctor { install, yes } => {
            let cfg = Config::load(Some(cfg_path))?;
            return commands::doctor::run_doctor(&cfg, *install, *yes);
        }
        Cmd::Completions { shell } => return commands::completions::run::<Cli>(*shell),
        _ => {}
    }

    let cfg = Config::load(Some(cfg_path))?;

    match cmd {
        Cmd::Init { .. } | Cmd::Doctor { .. } | Cmd::Completions { .. } => {
            unreachable!("handled above")
        }

        Cmd::Create {
            name,
            distro,
            cpus,
            memory_gb,
            disk_gb,
            user,
            password,
            no_autostart,
            no_nested,
            upgrade,
            swap,
            ip,
            gateway,
            network,
            bridge,
        } => commands::create::run(
            &cfg,
            commands::create::Args {
                name: name.clone(),
                distro: distro.clone(),
                cpus: *cpus,
                memory_gb: *memory_gb,
                disk_gb: *disk_gb,
                user: user.clone(),
                password: password.clone(),
                no_autostart: *no_autostart,
                nested: if *no_nested { Some(false) } else { None },
                upgrade: *upgrade,
                swap: swap.clone(),
                ip: ip.clone(),
                gateway: gateway.clone(),
                network: parse_network(network.as_deref())?,
                bridge: bridge.clone(),
            },
        ),

        Cmd::Rm { name, force } => commands::delete::run(&cfg, name, *force),

        Cmd::Clone {
            src,
            dst,
            live,
            stop,
            cpus,
            memory_gb,
            disk_gb,
            no_autostart,
            no_nested,
            network,
            bridge,
        } => {
            let mode = if *live {
                commands::clone::Mode::Live
            } else if *stop {
                commands::clone::Mode::Stop
            } else {
                commands::clone::Mode::Auto
            };
            commands::clone::run(
                &cfg,
                commands::clone::Args {
                    src: src.clone(),
                    dst: dst.clone(),
                    mode,
                    cpus: *cpus,
                    memory_gb: *memory_gb,
                    disk_gb: *disk_gb,
                    no_autostart: *no_autostart,
                    nested: if *no_nested { Some(false) } else { None },
                    network: parse_network(network.as_deref())?,
                    bridge: bridge.clone(),
                },
            )
        }

        Cmd::Start { names, all } => {
            commands::lifecycle::batch(&cfg, commands::lifecycle::Verb::Start, names, *all, false)
        }
        Cmd::Stop { names, all, wait } => {
            commands::lifecycle::batch(&cfg, commands::lifecycle::Verb::Stop, names, *all, *wait)
        }
        Cmd::Restart { names, all } => {
            commands::lifecycle::batch(&cfg, commands::lifecycle::Verb::Restart, names, *all, false)
        }
        Cmd::Kill { names, all } => {
            commands::lifecycle::batch(&cfg, commands::lifecycle::Verb::Kill, names, *all, false)
        }
        Cmd::Console { name } => commands::console::run(&cfg, name),
        Cmd::Ssh { name } => commands::info::ssh_exec(&cfg, name),
        Cmd::Exec { name, cmd } => commands::info::ssh_exec_cmd(&cfg, name, cmd),

        Cmd::Ls { json } => commands::info::ls(&cfg, *json),
        Cmd::Inspect { name } => commands::info::inspect(&cfg, name),
        Cmd::Ip { name } => commands::info::ip(&cfg, name),
        Cmd::SshCmd { name } => commands::info::ssh_cmd(&cfg, name),

        Cmd::Vnc {
            name,
            open,
            browser,
        } => commands::vnc::run(&cfg, name, *open, *browser),

        Cmd::Distros { json } => commands::images::distros(&cfg, *json),
        Cmd::Images { json } => commands::images::images(&cfg, *json),
        Cmd::Pull {
            distros,
            all,
            force,
        } => commands::pull::run(&cfg, distros, *all, *force),

        Cmd::SetCpu { name, vcpus } => commands::resources::set_cpu(&cfg, name, *vcpus),
        Cmd::SetRam { name, gb } => commands::resources::set_ram(&cfg, name, *gb),
        Cmd::ResizeDisk { name, size } => commands::resources::resize_disk(&cfg, name, size),

        Cmd::Cleanup { force } => commands::cleanup::run(&cfg, *force),

        Cmd::Snap { sub } => match sub {
            SnapCmd::Create(a) => commands::snap::create(&cfg, &a.name, &a.snap, a.quiesce),
            SnapCmd::List { name } => commands::snap::list(&cfg, name),
            SnapCmd::Revert(a) => commands::snap::revert(&cfg, &a.name, &a.snap, a.running),
            SnapCmd::Rm { name, snap } => commands::snap::remove(&cfg, name, snap),
            SnapCmd::Rotate { name, keep } => commands::snap::rotate(&cfg, name, *keep),
        },

        Cmd::Export {
            name,
            out,
            live,
            stop,
            rotate_dir,
            keep,
        } => {
            let mode = if *live {
                commands::export::Mode::Live
            } else if *stop {
                commands::export::Mode::Stop
            } else {
                commands::export::Mode::Auto
            };
            commands::export::run(
                &cfg,
                commands::export::Args {
                    name: name.clone(),
                    out: out.clone(),
                    mode,
                    rotate_dir: rotate_dir.clone(),
                    keep: *keep,
                },
            )
        }
        Cmd::Import {
            tarball,
            name,
            bridge,
            network,
            skip_verify,
        } => commands::import::run(
            &cfg,
            commands::import::Args {
                tarball: tarball.clone(),
                name: name.clone(),
                bridge: bridge.clone(),
                network: parse_network(network.as_deref())?,
                skip_verify: *skip_verify,
            },
        ),
    }
}

fn parse_network(value: Option<&str>) -> Result<Option<NetworkMode>> {
    match value {
        Some(raw) => NetworkMode::parse(raw).map(Some),
        None => Ok(None),
    }
}
