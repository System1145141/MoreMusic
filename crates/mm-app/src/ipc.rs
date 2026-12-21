//! Single-instance control channel: a loopback TCP socket plus a token file.
//!
//! A second moremusic invocation forwards its files/commands to the running instance instead of
//! starting a second player (EchoMusic behaves the same way).

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use mm_core::AppPaths;
use serde::{Deserialize, Serialize};

/// A command forwarded to the running instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    /// Enqueue files/directories (directories are scanned lazily).
    Enqueue {
        /// Paths to add.
        paths: Vec<PathBuf>,
        /// Start playing the first added track.
        play: bool,
    },
    /// Toggle play/pause.
    PlayPause,
    /// Skip forward.
    Next,
    /// Skip back.
    Prev,
    /// Ask for the current track title.
    Status,
    /// Ask the running instance to quit.
    Quit,
}

/// A reply to an IpcRequest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcReply {
    /// Whether the request was accepted.
    pub ok: bool,
    /// Human readable detail (status text or an error).
    #[serde(default)]
    pub message: String,
}

impl IpcReply {
    fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: message.into(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Discovery {
    port: u16,
    token: String,
}

fn discovery_file(paths: &AppPaths) -> PathBuf {
    paths.root().join("ipc.json")
}

/// The listening end owned by the primary instance.
/// The server is alive as long as the field is held.
#[allow(dead_code)]
pub struct IpcServer {
    addr: SocketAddr,
    token: String,
    paths: AppPaths,
}

impl IpcServer {
    /// Bind a loopback listener and publish the discovery file.
    ///
    /// Returns the server plus a receiver of incoming requests. Keep the server alive for as
    /// long as the port should stay reachable.
    pub fn start(
        paths: &AppPaths,
    ) -> std::io::Result<(Self, crossbeam_channel::Receiver<IpcRequest>)> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let addr = listener.local_addr()?;
        let token = format!("{:016x}{:016x}", std::process::id(), now_nanos());
        let (tx, rx) = crossbeam_channel::bounded(64);

        let file = discovery_file(paths);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let disc = serde_json::to_vec(&Discovery {
            port: addr.port(),
            token: token.clone(),
        })
        .map_err(std::io::Error::other)?;
        mm_core::config::write_atomic(&file, &disc)?;

        let expect = token.clone();
        std::thread::Builder::new()
            .name("ipc".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    // One thread per connection: a client that connects and
                    // stalls must not delay every other request by its read
                    // timeout (which made a second launch look like a timeout).
                    let expect = expect.clone();
                    let tx = tx.clone();
                    let _ =
                        std::thread::Builder::new()
                            .name("ipc-client".into())
                            .spawn(move || {
                                let _ = handle_client(stream, &expect, &tx);
                            });
                }
            })?;

        Ok((
            Self {
                addr,
                token,
                paths: paths.clone(),
            },
            rx,
        ))
    }

    /// Address the server listens on.
    #[allow(dead_code)]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Send a request to this server (used by tests and the client path).
    #[allow(dead_code)]
    pub fn request(&self, req: &IpcRequest) -> std::io::Result<IpcReply> {
        exchange(self.addr, &self.token, req)
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let file = discovery_file(&self.paths);
        let ours = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str::<Discovery>(&t).ok())
            .map(|d| d.port == self.addr.port())
            .unwrap_or(false);
        if ours {
            let _ = std::fs::remove_file(file);
        }
    }
}

fn now_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn handle_client(
    stream: TcpStream,
    expect: &str,
    tx: &crossbeam_channel::Sender<IpcRequest>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut token = String::new();
    reader.read_line(&mut token)?;
    if token.trim() != expect {
        return reply(stream, &IpcReply::err("bad token"));
    }
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let req: IpcRequest = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(e) => return reply(stream, &IpcReply::err(format!("bad request: {e}"))),
    };
    let message = match &req {
        IpcRequest::Status => "MoreMusic",
        IpcRequest::Quit => "quitting",
        _ => "ok",
    };
    if tx.try_send(req).is_err() {
        // The channel is full or the app is shutting down: tell the client the
        // request was not accepted instead of replying ok and dropping it.
        return reply(stream, &IpcReply::err("播放器正忙，请稍后重试"));
    }
    reply(
        stream,
        &IpcReply {
            ok: true,
            message: message.to_string(),
        },
    )
}

fn reply(mut stream: TcpStream, r: &IpcReply) -> std::io::Result<()> {
    let text = serde_json::to_string(r).map_err(std::io::Error::other)?;
    stream.write_all(text.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
}

fn exchange(addr: SocketAddr, token: &str, req: &IpcRequest) -> std::io::Result<IpcReply> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(300))?;
    stream.set_read_timeout(Some(Duration::from_millis(1500)))?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    stream.write_all(token.as_bytes())?;
    stream.write_all(b"\n")?;
    let body = serde_json::to_string(req).map_err(std::io::Error::other)?;
    stream.write_all(body.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    serde_json::from_str(&line).map_err(std::io::Error::other)
}

/// Try to hand a request to an already running instance.
///
/// Returns Ok(None) when no instance answered, in which case the caller should become the primary.
pub fn try_send(paths: &AppPaths, req: &IpcRequest) -> std::io::Result<Option<IpcReply>> {
    let file = discovery_file(paths);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let disc: Discovery = match serde_json::from_str(&text) {
        Ok(d) => d,
        Err(_) => {
            let _ = std::fs::remove_file(&file);
            return Ok(None);
        }
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], disc.port));
    match exchange(addr, &disc.token, req) {
        Ok(r) => Ok(Some(r)),
        Err(err) => {
            // Only a refused connection proves the primary is gone. A read
            // timeout on a busy instance must not delete its discovery file:
            // another launch would then start a second full player.
            if err.kind() == std::io::ErrorKind::ConnectionRefused {
                // Stale discovery file from a crashed instance: take over.
                let _ = std::fs::remove_file(&file);
                Ok(None)
            } else {
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths() -> (tempfile::TempDir, AppPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        paths.ensure().unwrap();
        (dir, paths)
    }

    #[test]
    fn forwards_enqueue_request() {
        let (_dir, paths) = temp_paths();
        let (server, rx) = IpcServer::start(&paths).unwrap();
        let req = IpcRequest::Enqueue {
            paths: vec![PathBuf::from("a.flac")],
            play: true,
        };
        assert!(server.request(&req).unwrap().ok);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), req);
    }

    #[test]
    fn client_roundtrip_and_cleanup() {
        let (_dir, paths) = temp_paths();
        let (server, rx) = IpcServer::start(&paths).unwrap();
        assert!(
            try_send(&paths, &IpcRequest::PlayPause)
                .unwrap()
                .unwrap()
                .ok
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            IpcRequest::PlayPause
        );
        drop(server);
        assert!(try_send(&paths, &IpcRequest::PlayPause).unwrap().is_none());
    }

    #[test]
    fn a_full_request_queue_is_reported_as_busy() {
        let (_dir, paths) = temp_paths();
        let (server, rx) = IpcServer::start(&paths).unwrap();
        drop(rx);
        let reply = server.request(&IpcRequest::PlayPause).unwrap();
        assert!(
            !reply.ok,
            "a dropped request must not be acknowledged as accepted: {reply:?}"
        );
    }

    #[test]
    fn bad_token_is_rejected() {
        let (_dir, paths) = temp_paths();
        let (server, _rx) = IpcServer::start(&paths).unwrap();
        // A rejected token either gets an explicit `ok: false` reply or the server
        // closes the connection before writing one; both are a refusal. The close
        // can reset the client's pending write, so an error here is expected too.
        match exchange(server.addr(), "deadbeef", &IpcRequest::Status) {
            Ok(reply) => assert!(!reply.ok, "bad token was accepted: {reply:?}"),
            Err(err) => assert!(
                matches!(
                    err.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::UnexpectedEof
                ),
                "unexpected error for a bad token: {err}"
            ),
        }
    }
}
