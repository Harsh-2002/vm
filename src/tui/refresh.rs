//! Background refresh worker for the TUI.
//!
//! Direct QMP queries are cheap Unix-socket round trips, so refreshing the
//! list no longer spawns helper processes. A dedicated thread still keeps the
//! main render loop non-blocking.

use crate::config::Config;
use crate::qemu::{Domain, Vm};
use crate::tui::app::VmRow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Cadence between refreshes.
pub const TICK: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub enum RefreshMsg {
    Starting,
    Result(RefreshResult),
}

#[derive(Debug, Default)]
pub struct RefreshResult {
    pub rows: Vec<VmRow>,
    pub selected_dominfo: Option<(String, String)>,
    pub error: Option<String>,
    /// App generation when this refresh started; stale results are ignored.
    pub generation: u64,
}

pub fn spawn(
    cfg: Config,
    selected: Arc<Mutex<Option<String>>>,
    tx: Sender<RefreshMsg>,
    generation: Arc<AtomicU64>,
) -> JoinHandle<()> {
    thread::spawn(move || worker_loop(cfg, selected, tx, generation))
}

fn worker_loop(
    cfg: Config,
    selected: Arc<Mutex<Option<String>>>,
    tx: Sender<RefreshMsg>,
    generation: Arc<AtomicU64>,
) {
    let mut ip_cache: HashMap<String, String> = HashMap::new();

    loop {
        if tx.send(RefreshMsg::Starting).is_err() {
            return;
        }
        let started_gen = generation.load(Ordering::SeqCst);
        let vm = Vm::new(&cfg);
        let domains: Vec<Domain> = match vm.domains() {
            Ok(d) => d,
            Err(e) => {
                if tx
                    .send(RefreshMsg::Result(RefreshResult {
                        rows: Vec::new(),
                        selected_dominfo: None,
                        error: Some(e.to_string()),
                        generation: started_gen,
                    }))
                    .is_err()
                {
                    return;
                }
                thread::sleep(TICK);
                continue;
            }
        };
        let live_running: std::collections::HashSet<&str> = domains
            .iter()
            .filter(|d| d.state == "running")
            .map(|d| d.name.as_str())
            .collect();
        ip_cache.retain(|k, _| live_running.contains(k.as_str()));

        let rows: Vec<VmRow> = domains
            .into_iter()
            .map(|d| {
                let ip = if d.state == "running" {
                    if let Some(cached) = ip_cache.get(&d.name) {
                        Some(cached.clone())
                    } else if let Some(fresh) = vm.ipv4(&d.name) {
                        ip_cache.insert(d.name.clone(), fresh.clone());
                        Some(fresh)
                    } else {
                        None
                    }
                } else {
                    None
                };
                VmRow {
                    ip,
                    name: d.name,
                    state: d.state,
                    dominfo: None,
                }
            })
            .collect();

        let selected_name: Option<String> = selected.lock().ok().and_then(|g| g.clone());
        let selected_dominfo = selected_name.and_then(|n| vm.dominfo(&n).ok().map(|raw| (n, raw)));

        if tx
            .send(RefreshMsg::Result(RefreshResult {
                rows,
                selected_dominfo,
                error: None,
                generation: started_gen,
            }))
            .is_err()
        {
            return;
        }
        thread::sleep(TICK);
    }
}
