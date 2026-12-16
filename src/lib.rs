//! vm - thin CLI for managing KVM/QEMU VMs.
//!
//! Most logic is in the binary. This library surface exists so the
//! integration test suite can exercise individual modules directly
//! without touching QEMU or the network.

pub mod arch;
pub mod cloudinit;
pub mod cmd;
pub mod commands;
pub mod config;
pub mod error;
pub mod qemu;
pub mod style;
pub mod tui;
pub mod util;
