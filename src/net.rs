//! Background threads that feed protocol messages to the UI: a TCP listener that Arches
//! connects to, and a replay reader for recorded streams.
//!
//! Every run the UI shows comes from a *source* (one live connection or one replay), and every
//! event is tagged with its source id so a replay and a live run never interleave. Opening a new
//! source makes it the active one; older replays stop, and events from inactive sources are ignored.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::protocol::{self, Message};

pub enum Event {
    Listening(String),
    /// A source started. `file` is set for replays.
    Connected { peer: String, file: Option<PathBuf> },
    Message(Message),
    Disconnected(Option<String>),
    Error(String),
}

pub struct Tagged {
    pub source: u64,
    pub event: Event,
}

/// Where each live run is being written. Unless `--record` was given, a live run goes to a
/// temporary file that is deleted when the next run starts or the app exits, unless it is saved.
pub struct Recording {
    pub source: u64,
    pub path: PathBuf,
    pub temporary: bool,
    file: Option<BufWriter<File>>,
}

impl Recording {
    fn create(source: u64, path: PathBuf, temporary: bool) -> io::Result<Self> {
        let file = BufWriter::new(File::create(&path)?);
        Ok(Self { source, path, temporary, file: Some(file) })
    }

    fn write(&mut self, ty: u8, payload: &[u8]) -> io::Result<()> {
        match &mut self.file {
            Some(file) => file.write_all(&protocol::encode_raw(ty, payload)),
            None => Ok(()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().map_or(Ok(()), |f| f.flush())
    }

    /// Moves the recording to `dest`. Later messages of a still-running source are appended there.
    fn save_as(&mut self, dest: &Path) -> io::Result<()> {
        self.flush()?;
        if self.path != dest {
            fs::copy(&self.path, dest)?;
            // replacing the writer closes the old file, so a temporary one can then be deleted
            self.file = Some(BufWriter::new(OpenOptions::new().append(true).open(dest)?));
            let old = std::mem::replace(&mut self.path, dest.to_path_buf());
            if self.temporary {
                let _ = fs::remove_file(old);
            }
        }
        self.temporary = false;
        Ok(())
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // close before deleting; Windows refuses to delete an open file
        drop(self.file.take());
        if self.temporary {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Shared between the feed threads and the UI.
#[derive(Clone)]
pub struct Feed {
    tx: Sender<Tagged>,
    wake: Arc<dyn Fn() + Send + Sync>,
    next_source: Arc<AtomicU64>,
    active: Arc<AtomicU64>,
    pub recording: Arc<Mutex<Option<Recording>>>,
}

impl Feed {
    pub fn new(tx: Sender<Tagged>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            tx,
            wake: Arc::new(wake),
            next_source: Arc::new(AtomicU64::new(1)),
            active: Arc::new(AtomicU64::new(0)),
            recording: Arc::new(Mutex::new(None)),
        }
    }

    fn start_source(&self) -> u64 {
        let source = self.next_source.fetch_add(1, Ordering::Relaxed);
        self.active.store(source, Ordering::Relaxed);
        source
    }

    fn is_active(&self, source: u64) -> bool {
        self.active.load(Ordering::Relaxed) == source
    }

    fn send(&self, source: u64, event: Event) -> bool {
        let ok = self.tx.send(Tagged { source, event }).is_ok();
        (self.wake)();
        ok
    }

    /// Saves the live run of `source` to `dest` and keeps recording there if it is still running.
    pub fn save_live(&self, source: u64, dest: &Path) -> io::Result<()> {
        let mut guard = self.recording.lock().unwrap();
        match guard.as_mut().filter(|r| r.source == source) {
            Some(recording) => recording.save_as(dest),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "this run is no longer recorded (a newer run replaced it)")),
        }
    }

    /// Appends a message to the recording of live run `source`, between the messages it streams.
    pub fn append_live(&self, source: u64, ty: u8, payload: &[u8]) -> io::Result<()> {
        let mut guard = self.recording.lock().unwrap();
        match guard.as_mut().filter(|r| r.source == source) {
            Some(recording) => recording.write(ty, payload).and_then(|()| recording.flush()),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "this run is no longer recorded (a newer run replaced it)")),
        }
    }

    /// Deletes an unsaved temporary recording. Call on exit.
    pub fn discard_recording(&self) {
        self.recording.lock().unwrap().take();
    }
}

/// Appends a message to a recording on disk.
pub fn append_file(path: &Path, ty: u8, payload: &[u8]) -> io::Result<()> {
    OpenOptions::new().append(true).open(path)?.write_all(&protocol::encode_raw(ty, payload))
}

/// Accepts Arches connections one at a time, forever. Each connection is recorded, to `record`
/// if given (suffixed `.2`, `.3`, ... for later runs), otherwise to a temporary file.
pub fn spawn_listener(feed: Feed, addr: String, record: Option<PathBuf>) {
    thread::spawn(move || {
        let listener = match TcpListener::bind(&addr) {
            Ok(listener) => listener,
            Err(e) => {
                feed.send(0, Event::Error(format!("could not listen on {addr}: {e}")));
                return;
            }
        };
        feed.send(0, Event::Listening(addr));

        let mut run_index = 0;
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(stream) => stream,
                Err(e) => {
                    feed.send(0, Event::Error(format!("accept failed: {e}")));
                    continue;
                }
            };
            let source = feed.start_source();
            let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
            if !feed.send(source, Event::Connected { peer, file: None }) {
                return;
            }

            run_index += 1;
            let (path, temporary) = match &record {
                Some(path) => (numbered(path, run_index), false),
                None => (std::env::temp_dir().join(format!("rustic-arches-{}-{source}.arches", std::process::id())), true),
            };
            match Recording::create(source, path.clone(), temporary) {
                // replacing the previous run's recording deletes it if it was never saved
                Ok(recording) => *feed.recording.lock().unwrap() = Some(recording),
                Err(e) => {
                    feed.send(source, Event::Error(format!("could not record to {}: {e}", path.display())));
                }
            }

            let reason = pump(&feed, source, BufReader::with_capacity(1 << 20, stream), true, None);
            if let Some(recording) = feed.recording.lock().unwrap().as_mut().filter(|r| r.source == source)
                && let Err(e) = recording.flush()
            {
                feed.send(source, Event::Error(format!("recording: {e}")));
            }
            if !feed.send(source, Event::Disconnected(reason)) {
                return;
            }
        }
    });
}

/// Plays back a recording. With a `pace`, waits that long after each logging interval so the run
/// animates; otherwise loads as fast as possible. Stops early if another source becomes active.
pub fn spawn_replay(feed: Feed, path: PathBuf, pace: Option<Duration>) {
    let source = feed.start_source();
    thread::spawn(move || match File::open(&path) {
        Ok(file) => {
            let peer = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            feed.send(source, Event::Connected { peer, file: Some(path.clone()) });
            let reason = pump(&feed, source, BufReader::with_capacity(1 << 20, file), false, pace);
            feed.send(source, Event::Disconnected(reason));
        }
        Err(e) => {
            feed.send(source, Event::Error(format!("could not open {}: {e}", path.display())));
        }
    });
}

/// Reads messages until the stream ends. Returns an error description, or `None` for a clean end.
fn pump(feed: &Feed, source: u64, mut reader: impl Read, record: bool, pace: Option<Duration>) -> Option<String> {
    loop {
        if !record && !feed.is_active(source) {
            return None; // a newer source replaced this replay
        }
        let (ty, payload) = match protocol::read_raw(&mut reader) {
            Ok(Some(raw)) => raw,
            Ok(None) => return None,
            Err(e) => return Some(e.to_string()),
        };

        if record {
            let mut guard = feed.recording.lock().unwrap();
            if let Some(recording) = guard.as_mut().filter(|r| r.source == source)
                && let Err(e) = recording.write(ty, &payload)
            {
                let path = recording.path.display().to_string();
                guard.take();
                drop(guard);
                feed.send(source, Event::Error(format!("recording to {path} stopped: {e}")));
            }
        }

        match protocol::decode(ty, &payload) {
            Ok(Some(message)) => {
                let is_stats = matches!(message, Message::Stats(_));
                if !feed.send(source, Event::Message(message)) {
                    return None;
                }
                if let (true, Some(pace)) = (is_stats, pace) {
                    thread::sleep(pace);
                }
            }
            Ok(None) => {}
            Err(e) => {
                feed.send(source, Event::Error(format!("bad message: {e:#}")));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_as_moves_a_temporary_recording_and_keeps_appending() {
        let dir = std::env::temp_dir().join(format!("rustic-arches-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let temp = dir.join("temp.arches");
        let dest = dir.join("saved.arches");

        let mut recording = Recording::create(7, temp.clone(), true).unwrap();
        recording.write(protocol::HELLO, b"{}").unwrap();
        recording.save_as(&dest).unwrap();
        recording.write(protocol::DONE, b"{}").unwrap();
        drop(recording);

        assert!(!temp.exists(), "temporary file is removed after saving");
        let mut data = fs::read(&dest).unwrap();
        let mut reader = data.as_slice();
        assert_eq!(protocol::read_raw(&mut reader).unwrap().unwrap().0, protocol::HELLO);
        assert_eq!(protocol::read_raw(&mut reader).unwrap().unwrap().0, protocol::DONE, "later messages land in the saved file");
        data.clear();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unsaved_temporary_recording_is_deleted() {
        let path = std::env::temp_dir().join(format!("rustic-arches-test-drop-{}.arches", std::process::id()));
        let recording = Recording::create(1, path.clone(), true).unwrap();
        assert!(path.exists());
        drop(recording);
        assert!(!path.exists());
    }
}
