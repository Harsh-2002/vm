use crate::config::Config;
use crate::error::{Error, Result};
use crate::qemu::Vm;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

pub fn run(cfg: &Config, name: &str) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_running(name)?;
    let socket_path = vm.serial_socket(name);
    let stream = UnixStream::connect(&socket_path).map_err(|e| {
        Error::User(format!(
            "cannot attach to serial console {}: {e}",
            socket_path.display()
        ))
    })?;
    attach(stream)
}

fn attach(stream: UnixStream) -> Result<()> {
    let mut writer = stream
        .try_clone()
        .map_err(|e| Error::User(format!("serial socket clone: {e}")))?;
    let mut reader = stream;
    let stop = Arc::new(AtomicBool::new(false));

    // Serial reader thread: copy guest output to stdout and signal EOF.
    // Poll with a short read timeout so detaching stops it cleanly instead of
    // leaking a thread that keeps writing into the restored TUI/terminal.
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let reader_stop = Arc::clone(&stop);
    let reader_thread = std::thread::spawn(move || {
        let _ = reader.set_read_timeout(Some(Duration::from_millis(100)));
        let mut buf = [0u8; 1024];
        loop {
            if reader_stop.load(Ordering::Relaxed) {
                break;
            }
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let _ = io::stdout().write_all(&buf[..n]);
                    let _ = io::stdout().flush();
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(_) => break,
            }
        }
        let _ = done_tx.send(());
    });

    // Stdin reader thread: poll stdin so the thread exits promptly on detach
    // and never competes with a later console/TUI read.
    let (in_tx, in_rx) = mpsc::channel::<io::Result<Vec<u8>>>();
    let input_stop = Arc::clone(&stop);
    let input_thread = std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        loop {
            if input_stop.load(Ordering::Relaxed) {
                break;
            }
            let mut pfd = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll(2) reads/writes the single pollfd we own.
            let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
            if rc < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                let _ = in_tx.send(Err(e));
                break;
            }
            if rc == 0 {
                continue;
            }
            if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                break;
            }
            if pfd.revents & libc::POLLIN == 0 {
                continue;
            }
            match io::stdin().read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if in_tx.send(Ok(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = in_tx.send(Err(e));
                    break;
                }
            }
        }
    });

    enable_raw_mode().map_err(|e| Error::User(format!("terminal raw mode: {e}")))?;
    let result = forward_input(&mut writer, &in_rx, &done_rx);
    stop.store(true, Ordering::Relaxed);
    // Join both helper threads before returning to the TUI/shell so they
    // cannot write over restored terminal state or steal later input.
    let _ = reader_thread.join();
    let _ = input_thread.join();
    let _ = disable_raw_mode();
    let _ = io::stdout().flush();
    result
}

fn forward_input(
    writer: &mut UnixStream,
    in_rx: &mpsc::Receiver<io::Result<Vec<u8>>>,
    done_rx: &mpsc::Receiver<()>,
) -> Result<()> {
    loop {
        match done_rx.try_recv() {
            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        match in_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Ok(bytes)) => {
                // Ctrl-] detaches.
                if let Some(pos) = bytes.iter().position(|b| *b == 0x1d) {
                    let _ = writer.write_all(&bytes[..pos]);
                    let _ = writer.flush();
                    return Ok(());
                }
                writer
                    .write_all(&bytes)
                    .map_err(|e| Error::User(format!("serial write failed: {e}")))?;
                writer
                    .flush()
                    .map_err(|e| Error::User(format!("serial flush failed: {e}")))?;
            }
            Ok(Err(e)) => return Err(Error::User(format!("stdin read failed: {e}"))),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}
