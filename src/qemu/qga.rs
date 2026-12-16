//! Minimal QEMU Guest Agent (QGA) client over the VM's virtio-serial socket.

use crate::error::{Error, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// A connected guest-agent session.
#[derive(Debug)]
pub struct QgaClient {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
}

impl QgaClient {
    /// Connect and perform the initial `guest-sync` handshake.
    pub fn connect(path: &Path, timeout: Duration) -> Result<Self> {
        let writer = UnixStream::connect(path).map_err(|e| {
            Error::User(format!("guest agent unavailable ({}): {e}", path.display()))
        })?;
        writer.set_read_timeout(Some(timeout))?;
        writer.set_write_timeout(Some(timeout))?;
        let reader_stream = writer.try_clone()?;
        let mut client = Self {
            writer,
            reader: BufReader::new(reader_stream),
        };
        client.sync()?;
        Ok(client)
    }

    /// Send a QGA command and return its `return` payload.
    pub fn command(&mut self, name: &str, args: Option<Value>) -> Result<Value> {
        let mut message = serde_json::Map::new();
        message.insert("execute".to_string(), Value::String(name.to_string()));
        if let Some(args) = args {
            message.insert("arguments".to_string(), args);
        }
        let line = serde_json::to_string(&Value::Object(message))
            .map_err(|e| Error::User(format!("encode QGA command '{name}': {e}")))?;
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()?;

        loop {
            let Some(reply) = self.next_json()? else {
                return Err(Error::User(format!(
                    "guest agent closed the connection while running '{name}'"
                )));
            };
            if reply.get("event").is_some() {
                continue;
            }
            if let Some(ret) = reply.get("return") {
                return Ok(ret.clone());
            }
            if let Some(err) = reply.get("error") {
                let desc = err
                    .get("desc")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown guest-agent error");
                let class = err
                    .get("class")
                    .and_then(Value::as_str)
                    .unwrap_or("GenericError");
                return Err(Error::User(format!(
                    "guest agent command '{name}' failed: {desc} ({class})"
                )));
            }
            return Err(Error::User(format!(
                "unexpected guest-agent response to '{name}': {reply}"
            )));
        }
    }

    /// `guest-ping`: true when the agent responds.
    pub fn ping(&mut self) -> bool {
        self.command("guest-ping", None).is_ok()
    }

    /// Freeze guest filesystems before a quiesced snapshot.
    pub fn fsfreeze_freeze(&mut self) -> Result<()> {
        self.command("guest-fsfreeze-freeze", None).map(|_| ())
    }

    /// Thaw guest filesystems after a quiesced snapshot.
    pub fn fsfreeze_thaw(&mut self) -> Result<()> {
        self.command("guest-fsfreeze-thaw", None).map(|_| ())
    }

    /// Ask the guest to reboot or power off. `mode` is `reboot` or `poweroff`.
    pub fn shutdown(&mut self, mode: &str) -> Result<()> {
        self.command("guest-shutdown", Some(json!({ "mode": mode })))
            .map(|_| ())
    }

    /// Guest network interfaces as returned by `guest-network-get-interfaces`.
    pub fn interfaces(&mut self) -> Result<Vec<Value>> {
        let raw = self.command("guest-network-get-interfaces", None)?;
        Ok(raw.as_array().cloned().unwrap_or_default())
    }

    fn sync(&mut self) -> Result<()> {
        let id: u64 = rand::random();
        let msg = json!({
            "execute": "guest-sync",
            "arguments": { "id": id }
        });
        self.writer.write_all(msg.to_string().as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()?;
        // Stale agent output/greetings may be queued on the chardev; skip
        // non-matching lines until our id comes back.
        for _ in 0..32 {
            let reply = match self.next_json() {
                Ok(Some(v)) => v,
                Ok(None) => break,
                Err(_) => break,
            };
            if reply.get("return").and_then(Value::as_u64) == Some(id) {
                return Ok(());
            }
        }
        Err(Error::User("guest-sync handshake failed".into()))
    }

    fn next_json(&mut self) -> Result<Option<Value>> {
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = self
                .reader
                .read_until(b'\n', &mut line)
                .map_err(|e| Error::User(format!("guest agent read failed: {e}")))?;
            if n == 0 {
                return Ok(None);
            }
            let trimmed = trim_json_line(&line);
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_slice::<Value>(trimmed) {
                Ok(v) => return Ok(Some(v)),
                Err(_) => continue,
            }
        }
    }
}

fn trim_json_line(line: &[u8]) -> &[u8] {
    let mut start = 0usize;
    let mut end = line.len();
    while start < end && !line[start].is_ascii_graphic() {
        start += 1;
    }
    while start < end && !line[end - 1].is_ascii_graphic() {
        end -= 1;
    }
    &line[start..end]
}

/// Extract non-loopback IPv4 addresses from a `guest-network-get-interfaces` reply.
pub fn ipv4_addresses(interfaces: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for iface in interfaces {
        let name = iface
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if name == "lo" {
            continue;
        }
        let Some(addrs) = iface.get("ip-addresses").and_then(Value::as_array) else {
            continue;
        };
        for addr in addrs {
            if addr.get("ip-address-type").and_then(Value::as_str) != Some("ipv4") {
                continue;
            }
            let Some(ip) = addr.get("ip-address").and_then(Value::as_str) else {
                continue;
            };
            if ip.is_empty() || ip.starts_with("127.") || ip.starts_with("169.254.") {
                continue;
            }
            if !out.iter().any(|existing| existing == ip) {
                out.push(ip.to_string());
            }
        }
    }
    out
}

/// Read one complete JSON object from a stream (used by tests and diagnostics).
pub fn read_one_json<R: Read>(reader: &mut BufReader<R>) -> Result<Option<Value>> {
    let mut line = Vec::new();
    let n = reader.read_until(b'\n', &mut line)?;
    if n == 0 {
        return Ok(None);
    }
    let trimmed = trim_json_line(&line);
    serde_json::from_slice(trimmed)
        .map(Some)
        .map_err(|e| Error::User(format!("invalid JSON line: {e}")))
}
