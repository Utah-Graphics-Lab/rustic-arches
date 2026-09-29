//! Background threads that feed protocol messages to the UI: a TCP listener that Arches
//! connects to, and a replay reader for recorded streams.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use crate::protocol::{self, Message};

pub enum Event {
    Listening(String),
    Connected(String),
    Message(Message),
    Disconnected(Option<String>),
    Error(String),
}

/// Something that wants to know when an event arrives, so the UI can repaint.
pub type Waker = Box<dyn Fn() + Send>;

/// Accepts Arches connections one at a time, forever. Each connection is optionally
/// recorded to `record` (suffixed `.2`, `.3`, ... for later runs).
pub fn spawn_listener(addr: String, record: Option<PathBuf>, tx: Sender<Event>, wake: Waker) {
    thread::spawn(move || {
        let send = |event| {
            let ok = tx.send(event).is_ok();
            wake();
            ok
        };

        let listener = match TcpListener::bind(&addr) {
            Ok(listener) => listener,
            Err(e) => {
                send(Event::Error(format!("could not listen on {addr}: {e}")));
                return;
            }
        };
        send(Event::Listening(addr));

        let mut run_index = 0;
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(stream) => stream,
                Err(e) => {
                    send(Event::Error(format!("accept failed: {e}")));
                    continue;
                }
            };
            let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
            if !send(Event::Connected(peer)) {
                return;
            }

            run_index += 1;
            let recorder = record.as_ref().and_then(|path| {
                let path = numbered(path, run_index);
                File::create(&path)
                    .map_err(|e| send(Event::Error(format!("could not record to {}: {e}", path.display()))))
                    .ok()
                    .map(BufWriter::new)
            });

            let reason = pump(BufReader::with_capacity(1 << 20, stream), recorder, None, &send);
            if !send(Event::Disconnected(reason)) {
                return;
            }
        }
    });
}

/// Plays back a recording made with `--record`, pacing STATS messages by `interval`.
pub fn spawn_replay(path: PathBuf, interval: Duration, tx: Sender<Event>, wake: Waker) {
    thread::spawn(move || {
        let send = |event| {
            let ok = tx.send(event).is_ok();
            wake();
            ok
        };

        match File::open(&path) {
            Ok(file) => {
                send(Event::Connected(format!("replay of {}", path.display())));
                let reason = pump(BufReader::with_capacity(1 << 20, file), None, Some(interval), &send);
                send(Event::Disconnected(reason));
            }
            Err(e) => {
                send(Event::Error(format!("could not open {}: {e}", path.display())));
            }
        }
    });
}

/// Reads messages until the stream ends. Returns an error description, or `None` for a clean end.
fn pump(
    mut reader: impl Read,
    mut recorder: Option<BufWriter<File>>,
    pace: Option<Duration>,
    send: &dyn Fn(Event) -> bool,
) -> Option<String> {
    loop {
        let (ty, payload) = match protocol::read_raw(&mut reader) {
            Ok(Some(raw)) => raw,
            Ok(None) => return None,
            Err(e) => return Some(e.to_string()),
        };

        if let Some(file) = recorder.as_mut()
            && let Err(e) = file.write_all(&protocol::encode_raw(ty, &payload)).and_then(|_| file.flush())
        {
            send(Event::Error(format!("recording stopped: {e}")));
            recorder = None;
        }

        match protocol::decode(ty, &payload) {
            Ok(Some(message)) => {
                let is_stats = matches!(message, Message::Stats(_));
                if !send(Event::Message(message)) {
                    return None;
                }
                if let (true, Some(pace)) = (is_stats, pace) {
                    thread::sleep(pace);
                }
            }
            Ok(None) => {}
            Err(e) => {
                send(Event::Error(format!("bad message: {e:#}")));
            }
        }
    }
}

fn numbered(path: &Path, index: u32) -> PathBuf {
    if index <= 1 {
        return path.to_path_buf();
    }
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}
