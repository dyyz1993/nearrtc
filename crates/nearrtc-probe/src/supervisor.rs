//! The supervisor loop of `resumption.py::run` for a viewer: pair through the
//! directory, boot the Rust receiver under the epoch's media key, decrypt and
//! gate its records, and do it again whenever the worker exits or the pair
//! changes. Frames wait in a bounded queue for the app's decoder thread.
use crate::pairing;
use crate::record::{Decrypt, Frame};
use nearrtc_netlab::video::{self, Events, Path};
use std::io::{self, Write};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::TrySendError;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The worker's record budget, as in `resumption.py`.
const COUNT: u32 = 1_000_000;
const POLL: Duration = Duration::from_millis(200);
/// A directory outage must never interrupt healthy media.
const OUTAGE: Duration = Duration::from_millis(250);
/// Complete frames waiting for the decoder. A slow decoder stalls the
/// receiver, as a full pipe stalls the desktop worker, rather than silently
/// dropping the middle of a decoder chain.
const QUEUE: usize = 16;
/// …but a decoder that never comes back must not pin the port: a frame the
/// app does not take in time is dropped and a keyframe is asked for.
const HANDOFF: Duration = Duration::from_millis(500);
const STOP_TICK: Duration = Duration::from_millis(20);
const NOTES: usize = 32;

pub struct Config {
    pub secret: [u8; 32],
    pub directory: SocketAddr,
    /// The viewer's UDP socket; the host sends here.
    pub local: SocketAddr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Pairing,
    Streaming,
}

/// Counters for the run, in the spirit of the supervisor's event log.
#[derive(Default)]
pub struct Stats {
    pub sessions: u64,
    pub delivered: u64,
    pub gated: u64,
    /// Records let through ahead of a gap (the decoder conceals the missing picture).
    pub concealed: u64,
    pub failed: u64,
    /// Frames the decoder did not take in time; each one asked for a keyframe
    /// unless the gate is concealing.
    pub dropped: u64,
    /// Replay requests the receiver sent: a hole in one record, holes in
    /// several, a prediction.
    pub requests: [u64; 3],
    /// The viewer's smoothed round trip in milliseconds, from repair round
    /// trips; 0 until a repair has answered.
    pub srtt_ms: u32,
    /// The last receiver's own tally: packets per path, complete, missing,
    /// duplicates, repaired — as a JSON object, or null while it runs.
    pub worker: Option<String>,
    pub notes: Vec<String>,
}

impl Stats {
    pub fn to_json(&self) -> String {
        let mut out = format!(
            "{{\"sessions\":{},\"delivered\":{},\"gated\":{},\"concealed\":{},\"failed\":{},\"dropped\":{},\"requests\":[{},{},{}],\"srtt_ms\":{},\"worker\":{},\"notes\":[",
            self.sessions, self.delivered, self.gated, self.concealed, self.failed, self.dropped, self.requests[0], self.requests[1], self.requests[2], self.srtt_ms, self.worker.as_deref().unwrap_or("null")
        );
        let notes: Vec<String> = self
            .notes
            .iter()
            .map(|note| format!("\"{}\"", note.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect();
        out.push_str(&notes.join(","));
        out.push_str("]}");
        out
    }
}

struct Shared {
    frames: Mutex<Option<Arc<Mutex<Receiver<Frame>>>>>,
    status: Mutex<Status>,
    stats: Mutex<Stats>,
}

impl Shared {
    fn note(&self, text: impl Into<String>) {
        let text: String = text.into();
        let mut stats = self.stats.lock().unwrap();
        stats.notes.push(format!("{:.3} {text}", seconds()));
        if stats.notes.len() > NOTES {
            let excess = stats.notes.len() - NOTES;
            stats.notes.drain(..excess);
        }
    }

    fn set_status(&self, status: Status) {
        *self.status.lock().unwrap() = status;
    }
}

/// Unix time in seconds, for the note log.
fn seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs_f64())
        .unwrap_or(0.0)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn random_boot() -> [u8; 16] {
    pairing::boot_id().unwrap_or([0u8; 16])
}

fn sleep(running: &AtomicBool, total: Duration) {
    let until = Instant::now() + total;
    while running.load(Ordering::Acquire) && Instant::now() < until {
        std::thread::sleep(STOP_TICK.min(until.saturating_duration_since(Instant::now())));
    }
}

pub struct Viewer {
    shared: Arc<Shared>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// A viewer that skips pairing: the media key and the host's address are
/// the app's to know (its own signaling), and the session does not rotate.
#[derive(Clone, Copy)]
pub struct Direct {
    pub media_key: [u8; 32],
    pub host: SocketAddr,
    pub local: SocketAddr,
}

impl Viewer {
    /// Starts pairing at once; `Err` only for a config that cannot work.
    pub fn start(config: Config) -> io::Result<Self> {
        if config.local.port() == 0 || config.directory.port() == 0 {
            return Err(invalid("ports must be nonzero"));
        }
        if !config.local.ip().is_ipv4() || !config.directory.ip().is_ipv4() {
            return Err(invalid("the lab is IPv4"));
        }
        // The worker's experiment switches apply here too.
        video::lab();
        let shared = Arc::new(Shared {
            frames: Mutex::new(None),
            status: Mutex::new(Status::Pairing),
            stats: Mutex::new(Stats::default()),
        });
        let running = Arc::new(AtomicBool::new(true));
        let thread = std::thread::Builder::new()
            .name("neartc-probe".into())
            .spawn({
                let shared = Arc::clone(&shared);
                let running = Arc::clone(&running);
                move || run(config, shared, running)
            })?;
        Ok(Self {
            shared,
            running,
            thread: Some(thread),
        })
    }

    /// Starts the receiver at once on the given media key and host.
    pub fn start_direct(direct: Direct) -> io::Result<Self> {
        if direct.local.port() == 0 || direct.host.port() == 0 {
            return Err(invalid("ports must be nonzero"));
        }
        if !direct.local.ip().is_ipv4() || !direct.host.ip().is_ipv4() {
            return Err(invalid("the lab is IPv4"));
        }
        video::lab();
        let shared = Arc::new(Shared {
            frames: Mutex::new(None),
            status: Mutex::new(Status::Pairing),
            stats: Mutex::new(Stats::default()),
        });
        let running = Arc::new(AtomicBool::new(true));
        let thread = std::thread::Builder::new()
            .name("neartc-probe".into())
            .spawn({
                let shared = Arc::clone(&shared);
                let running = Arc::clone(&running);
                move || run_direct(direct, shared, running)
            })?;
        Ok(Self {
            shared,
            running,
            thread: Some(thread),
        })
    }

    /// Waits up to `timeout` for the next frame. `None` on timeout, across a
    /// session change (the queue is replaced; frames are gated to a keyframe
    /// again anyway) and after `stop`.
    pub fn poll(&self, timeout: Duration) -> Option<Frame> {
        let queue = self.shared.frames.lock().ok()?.clone()?;
        let frame = queue.lock().ok()?.recv_timeout(timeout).ok();
        frame
    }

    pub fn status(&self) -> Status {
        *self.shared.status.lock().unwrap()
    }

    pub fn stats_json(&self) -> String {
        self.shared.stats.lock().unwrap().to_json()
    }

    /// Halts the receiver (its UDP port is free when this returns) and the
    /// pairing loop.
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        *self.shared.frames.lock().unwrap() = None;
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(config: Config, shared: Arc<Shared>, running: Arc<AtomicBool>) {
    let mut boot = random_boot();
    let mut epoch: Option<[u8; 32]> = None;
    let mut worker: Option<Worker> = None;
    while running.load(Ordering::Acquire) {
        if worker.as_ref().is_some_and(|w| w.thread.is_finished()) {
            // Its thread already recorded its tally.
            worker.take();
            epoch = None;
            boot = random_boot();
            shared.note("media_exited");
        }
        if worker.is_none() {
            shared.set_status(Status::Pairing);
        }
        let pair = match pairing::query(&config.secret, config.directory, &boot, &config.local) {
            Ok(pair) => pair,
            Err(error) => {
                shared.note(format!("directory: {error}"));
                sleep(&running, OUTAGE);
                continue;
            }
        };
        if let Some((found, peer)) = pair {
            if Some(found) != epoch {
                match Worker::start(&config, found, peer, &shared) {
                    Ok(started) => {
                        worker = Some(started);
                        epoch = Some(found);
                        shared.set_status(Status::Streaming);
                        shared.stats.lock().unwrap().sessions += 1;
                        shared.note(format!("media_started {peer}"));
                    }
                    Err(error) => {
                        shared.note(format!("media_retry: {error}"));
                        boot = random_boot();
                    }
                }
            }
        }
        sleep(&running, POLL);
    }
    if let Some(done) = worker.take() {
        done.halt.store(true, Ordering::Release);
        let _ = done.thread.join();
    }
    shared.set_status(Status::Idle);
}

// The direct mode's loop: one session at a time, restarted when the socket
// goes quiet or the host leaves, until `stop`.
fn run_direct(direct: Direct, shared: Arc<Shared>, running: Arc<AtomicBool>) {
    while running.load(Ordering::Acquire) {
        shared.set_status(Status::Pairing);
        match Worker::open(&direct.media_key, direct.local, direct.host, &shared) {
            Ok(mut worker) => {
                shared.set_status(Status::Streaming);
                shared.stats.lock().unwrap().sessions += 1;
                shared.note(format!("media_started {}", direct.host));
                while running.load(Ordering::Acquire) && !worker.thread.is_finished() {
                    std::thread::sleep(POLL);
                }
                worker.halt.store(true, Ordering::Release);
                let _ = worker.thread.join();
                shared.note("media_exited");
            }
            Err(error) => {
                shared.note(format!("media_retry: {error}"));
                sleep(&running, OUTAGE);
            }
        }
    }
    shared.set_status(Status::Idle);
}

struct Worker {
    thread: JoinHandle<()>,
    halt: Arc<AtomicBool>,
}

impl Worker {
    fn start(
        config: &Config,
        epoch: [u8; 32],
        peer: SocketAddr,
        shared: &Arc<Shared>,
    ) -> io::Result<Worker> {
        let media_key = pairing::mac(&config.secret, b"media", &epoch);
        Worker::open(&media_key, config.local, peer, shared)
    }

    /// One receiver session: the media key opens the records and keys the
    /// path. The pairing mode derives it from the pair key and the epoch;
    /// the direct mode is handed it.
    fn open(
        media_key: &[u8; 32],
        local: SocketAddr,
        peer: SocketAddr,
        shared: &Arc<Shared>,
    ) -> io::Result<Worker> {
        let secret = pairing::transport_secret(media_key);
        let mut decrypt =
            Decrypt::new(media_key).map_err(|_| invalid("ring rejected the media key"))?;
        decrypt.set_conceal(crate::conceal());
        let socket = UdpSocket::bind(local)?;
        // A large IDR may be several hundred datagrams (the worker's 2 MiB).
        socket2::SockRef::from(&socket).set_recv_buffer_size(2 * 1024 * 1024)?;
        let path = Path::new(socket, peer, &secret, 0, false)?;
        path.set_conceal(crate::conceal());
        // No encoder supervisor reads this receiver's keyframe request.
        path.set_output(Box::new(io::sink()));
        let (tx, rx) = sync_channel::<Frame>(QUEUE);
        *shared.frames.lock().unwrap() = Some(Arc::new(Mutex::new(rx)));
        let halt = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("neartc-probe-receiver".into())
            .spawn({
                let path = Arc::clone(&path);
                let halt = Arc::clone(&halt);
                let shared = Arc::clone(shared);
                move || {
                    let mut events = Halt {
                        halt: Arc::clone(&halt),
                        shared: Arc::clone(&shared),
                    };
                    let mut sink = RecordSink {
                        pending: Vec::new(),
                        decrypt,
                        tx,
                        path,
                        shared: Arc::clone(&shared),
                        delivered: 0,
                        gated: 0,
                        failed: 0,
                        dropped: 0,
                        published: [0; 5],
                        seen: 0,
                    };
                    let path = Arc::clone(&sink.path);
                    let stats = video::receive(vec![path], COUNT, &mut sink, &mut events);
                    sink.publish();
                    shared.stats.lock().unwrap().worker = Some(match &stats {
                        Ok(stats) => format!(
                            "{{\"packets\":{:?},\"completed\":{},\"missing\":{},\"duplicates\":{},\"repaired\":{},\"srtt_ms\":{}}}",
                            stats.packets, stats.completed, stats.missing, stats.duplicates, stats.repaired, stats.srtt.as_millis()
                        ),
                        Err(error) => format!("{{\"error\":\"{error}\"}}"),
                    });
                }
            })?;
        Ok(Worker { thread, halt })
    }
}

/// `SyncSender` has no timed send: poll the queue until the deadline.
fn send_before(
    tx: &SyncSender<Frame>,
    mut frame: Frame,
    until: Instant,
) -> Result<(), TrySendError<Frame>> {
    loop {
        match tx.try_send(frame) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Full(back)) => {
                if Instant::now() >= until {
                    return Err(TrySendError::Full(back));
                }
                frame = back;
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(gone) => return Err(gone),
        }
    }
}

/// The receiver's events: its notes go into the tally with the time, so a
/// viewer's first seconds (asks, re-asks, give-ups, repairs) read off the
/// stats lines; the desktop worker prints the same notes.
struct Halt {
    halt: Arc<AtomicBool>,
    shared: Arc<Shared>,
}

impl Events for Halt {
    fn note(&mut self, message: &str) {
        // A repair count arrives dozens of times a second; it would push
        // every ask and give-up out of the ring before a stats line shows them.
        if !message.starts_with("repaired=") {
            self.shared.note(format!("rx {message}"));
        }
    }
    fn halt(&self) -> bool {
        self.halt.load(Ordering::Acquire)
    }
}

/// Splits the receiver's `num ‖ size ‖ data` stream back into records and
/// runs each through the gate. Runs on the receiver's thread, so a full
/// queue is back-pressure on the receiver.
struct RecordSink {
    pending: Vec<u8>,
    decrypt: Decrypt,
    tx: SyncSender<Frame>,
    path: Arc<Path>,
    shared: Arc<Shared>,
    delivered: u64,
    gated: u64,
    failed: u64,
    dropped: u64,
    /// What the shared tally already holds of each counter.
    published: [u64; 5],
    seen: u64,
}

impl RecordSink {
    /// Moves the counters since the last call into the shared tally, so a
    /// HUD sees progress while the receiver runs.
    fn publish(&mut self) {
        let now = [
            self.delivered,
            self.gated + self.decrypt.gated,
            self.decrypt.concealed,
            self.failed + self.decrypt.failed,
            self.dropped,
        ];
        let requests = self.path.asked();
        let mut tally = self.shared.stats.lock().unwrap();
        tally.requests = requests;
        tally.srtt_ms = self.path.srtt().as_millis() as u32;
        tally.delivered += now[0] - self.published[0];
        tally.gated += now[1] - self.published[1];
        tally.concealed += now[2] - self.published[2];
        tally.failed += now[3] - self.published[3];
        tally.dropped += now[4] - self.published[4];
        self.published = now;
    }
}

impl Write for RecordSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        while self.pending.len() >= 8 {
            let size = u32::from_be_bytes(self.pending[4..8].try_into().unwrap()) as usize;
            if self.pending.len() < 8 + size {
                break;
            }
            let record: Vec<u8> = self.pending.drain(..8 + size).collect();
            self.seen += 1;
            if self.seen % 64 == 0 {
                self.publish();
            }
            let frame = match self.decrypt.open(&record) {
                Ok(Some(frame)) => frame,
                Ok(None) => {
                    self.gated += 1;
                    continue;
                }
                Err(_) => {
                    self.failed += 1;
                    continue;
                }
            };
            if let Some(held) = self.decrypt.hold(&frame) {
                self.path.set_hold(held);
            }
            // Under conceal the decoder papers over a frame it did not take
            // like any other gap; a keyframe for it is not worth its airtime.
            if send_before(&self.tx, frame, Instant::now() + HANDOFF).is_err() {
                self.dropped += 1;
                if !crate::conceal() {
                    self.path.refresh();
                }
            } else {
                self.delivered += 1;
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{ECO, KEYFRAME};
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};

    /// What the sender seals for record `number`: nonce ‖ `!IB` ‖ unit ‖ tag.
    fn sealed(key: &[u8; 32], flags: u8, unit: &[u8], number: u32) -> Vec<u8> {
        let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).unwrap());
        let mut plain = vec![0, 0, 0, 9, flags];
        plain.extend_from_slice(unit);
        let nonce: [u8; 12] = number
            .to_be_bytes()
            .into_iter()
            .chain([7u8; 8])
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&number.to_be_bytes()[..]),
            &mut plain,
        )
        .unwrap();
        let mut body = nonce.to_vec();
        body.extend(plain);
        body
    }

    fn wire(number: u32, body: &[u8]) -> Vec<u8> {
        let mut record = Vec::new();
        record.extend_from_slice(&number.to_be_bytes());
        record.extend_from_slice(&(body.len() as u32).to_be_bytes());
        record.extend_from_slice(body);
        record
    }

    #[test]
    fn stats_json_escapes_notes() {
        let stats = Stats {
            notes: vec!["a \"b\" \\".into()],
            ..Stats::default()
        };
        assert_eq!(
            stats.to_json(),
            "{\"sessions\":0,\"delivered\":0,\"gated\":0,\"concealed\":0,\"failed\":0,\"dropped\":0,\"requests\":[0,0,0],\"srtt_ms\":0,\"worker\":null,\"notes\":[\"a \\\"b\\\" \\\\\"]}"
        );
    }

    #[test]
    fn sink_reassembles_the_stream_and_gates_between_keyframes() {
        let key = [5u8; 32];
        let path = Path::new(
            UdpSocket::bind("127.0.0.1:0").unwrap(),
            "127.0.0.1:9".parse().unwrap(),
            &[0u8; 32],
            0,
            false,
        )
        .unwrap();
        let (tx, rx) = sync_channel::<Frame>(QUEUE);
        let mut sink = RecordSink {
            pending: Vec::new(),
            decrypt: Decrypt::new(&key).unwrap(),
            tx,
            path,
            shared: Arc::new(Shared {
                frames: Mutex::new(None),
                status: Mutex::new(Status::Idle),
                stats: Mutex::new(Stats::default()),
            }),
            delivered: 0,
            gated: 0,
            failed: 0,
            dropped: 0,
            published: [0; 5],
            seen: 0,
        };
        let mut stream = Vec::new();
        // A delta before any keyframe, then a keyframe, then the expected delta.
        stream.extend(wire(4, &sealed(&key, 0, b"early", 4)));
        stream.extend(wire(0, &sealed(&key, KEYFRAME, b"IDR", 0)));
        stream.extend(wire(1, &sealed(&key, ECO, b"P", 1)));
        // Byte-sized writes: every boundary case of the parser.
        for byte in &stream {
            sink.write_all(&[*byte]).unwrap();
        }
        assert_eq!(
            (sink.delivered, sink.gated, sink.failed, sink.dropped),
            (2, 1, 0, 0)
        );
        assert!(sink.pending.is_empty());
        let frames: Vec<(u32, Vec<u8>)> = rx.try_iter().map(|f| (f.index, f.unit)).collect();
        assert_eq!(frames, vec![(9, b"IDR".to_vec()), (9, b"P".to_vec())]);
    }
}
