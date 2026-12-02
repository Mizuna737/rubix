//! Two sockets to Rubix: `req` carries request/reply (plus the capture result pushed back to it),
//! `sub` carries the event, input and theme subscriptions. Reader threads forward every line to
//! the GTK main loop over one channel.
use std::{
    io::{self, BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    thread,
};

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sock {
    Req,
    Sub,
}

/// `line` is `None` when the socket closed. `gen` lets the receiver drop stragglers of an old connection.
pub struct Msg {
    pub gen: u64,
    pub sock: Sock,
    pub line: Option<Value>,
}

pub struct Conn {
    req: UnixStream,
    sub: UnixStream,
}

pub fn socket_path() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let plain = dir.join("rubix.sock");
    if plain.exists() {
        return Some(plain);
    }
    let mut numbered: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rubix-") && n.ends_with(".sock"))
        })
        .collect();
    numbered.sort();
    numbered.into_iter().next()
}

/// Pushed lines can arrive on the request socket between a request and its reply.
pub fn is_push(line: &Value) -> bool {
    matches!(
        line["type"].as_str(),
        Some("capture_result" | "event" | "input" | "state" | "config_error" | "theme_changed")
    )
}

fn spawn_reader(stream: UnixStream, gen: u64, sock: Sock, tx: async_channel::Sender<Msg>) {
    thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if tx.send_blocking(Msg { gen, sock, line: Some(value) }).is_err() {
                    return;
                }
            }
        }
        let _ = tx.send_blocking(Msg { gen, sock, line: None });
    });
}

impl Conn {
    pub fn connect(gen: u64, tx: &async_channel::Sender<Msg>) -> io::Result<Conn> {
        let path = socket_path().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no rubix socket"))?;
        let open = |sock| -> io::Result<UnixStream> {
            let stream = UnixStream::connect(&path)?;
            stream.set_write_timeout(Some(std::time::Duration::from_secs(1)))?;
            spawn_reader(stream.try_clone()?, gen, sock, tx.clone());
            Ok(stream)
        };
        Ok(Conn { req: open(Sock::Req)?, sub: open(Sock::Sub)? })
    }

    pub fn send_req(&self, body: &Value) -> io::Result<()> {
        writeln!(&self.req, "{body}")
    }

    pub fn send_sub(&self, body: &Value) -> io::Result<()> {
        writeln!(&self.sub, "{body}")
    }

    pub fn close(&self) {
        let _ = self.req.shutdown(std::net::Shutdown::Both);
        let _ = self.sub.shutdown(std::net::Shutdown::Both);
    }
}
