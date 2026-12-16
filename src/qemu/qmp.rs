//! Minimal QMP (QEMU Machine Protocol) client over a Unix socket.
//!
//! One connection performs the QMP greeting/capabilities handshake and then
//! sends synchronous JSON commands. Events received while waiting for a
//! command reply are skipped; polling commands are used for asynchronous jobs.

use crate::error::{Error, Result};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// A connected QMP session.
#[derive(Debug)]
pub struct QmpClient {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
}

impl QmpClient {
    /// Connect to a QMP socket, consume the greeting, and negotiate capabilities.
    pub fn connect(path: &Path, timeout: Duration) -> Result<Self> {
        let writer = UnixStream::connect(path).map_err(|e| {
            Error::User(format!(
                "cannot connect to QMP socket {}: {e}",
                path.display()
            ))
        })?;
        writer.set_read_timeout(Some(timeout))?;
        writer.set_write_timeout(Some(timeout))?;
        let reader_stream = writer.try_clone()?;
        let mut client = Self {
            writer,
            reader: BufReader::new(reader_stream),
        };
        let greeting = client.read_message()?;
        if greeting.get("QMP").is_none() {
            return Err(Error::User(format!(
                "unexpected QMP greeting from {}: {greeting}",
                path.display()
            )));
        }
        client.command("qmp_capabilities", None)?;
        Ok(client)
    }

    /// Send a QMP command and return its `return` value.
    pub fn command(&mut self, name: &str, args: Option<Value>) -> Result<Value> {
        let mut message = serde_json::Map::new();
        message.insert("execute".to_string(), Value::String(name.to_string()));
        if let Some(args) = args {
            message.insert("arguments".to_string(), args);
        }
        let line = serde_json::to_string(&Value::Object(message))
            .map_err(|e| Error::User(format!("encode QMP command '{name}': {e}")))?;
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()?;

        loop {
            let reply = self.read_message()?;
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
                    .unwrap_or("unknown QMP error");
                let class = err
                    .get("class")
                    .and_then(Value::as_str)
                    .unwrap_or("GenericError");
                return Err(Error::User(format!(
                    "QMP command '{name}' failed: {desc} ({class})"
                )));
            }
            return Err(Error::User(format!(
                "unexpected QMP response to '{name}': {reply}"
            )));
        }
    }

    fn read_message(&mut self) -> Result<Value> {
        loop {
            let mut line = String::new();
            let read = self
                .reader
                .read_line(&mut line)
                .map_err(|e| Error::User(format!("QMP read failed: {e}")))?;
            if read == 0 {
                return Err(Error::User("QMP connection closed".into()));
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            return serde_json::from_str(trimmed)
                .map_err(|e| Error::User(format!("invalid QMP JSON: {e}")));
        }
    }
}
