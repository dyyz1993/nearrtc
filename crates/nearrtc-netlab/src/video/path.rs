//! Authenticated UDP path for a single media session. Packets are signed per
//! direction and per path before they can affect reassembly or peer selection.
use super::replay;
use ring::{
    hkdf, hmac,
    rand::{SecureRandom, SystemRandom},
};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    Arc, Mutex, OnceLock, RwLock,
};
use std::time::{Duration, Instant};

const MEDIA: u8 = 1;
const PULSE: u8 = 2;
const VERIFY: u8 = 3;
const PROOF: u8 = 4;
const REFRESH: u8 = 5;
const WAKE: u8 = 6;
const NACK: u8 = 7;
const TAG: usize = 32;
const PREFIX: usize = 9;
const MAX: usize = PREFIX + super::HEADER + super::CHUNK + TAG;
const TICK: Duration = Duration::from_millis(25);
const GAP: Duration = Duration::from_millis(120);
const RETRY: Duration = Duration::from_millis(200);
const EXPIRY: Duration = Duration::from_secs(3);
const DISCONNECT: Duration = Duration::from_secs(2);

fn needs_refresh(gap: Duration, latest: u32, held: u32) -> bool {
    gap > GAP && (latest != held || held == 0 || gap >= Duration::from_secs(12))
}

fn key(secret: &[u8; 32], index: u8, sender: bool) -> hmac::Key {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, b"nearrtc-video-v2").extract(secret);
    prk.expand(&[&[index, u8::from(sender)]], hmac::HMAC_SHA256)
        .unwrap()
        .into()
}

#[derive(Default)]
struct Window {
    high: u64,
    seen: u128,
}

impl Window {
    fn accept(&mut self, n: u64) -> bool {
        if n > self.high {
            self.seen = self
                .seen
                .checked_shl((n - self.high).min(128) as u32)
                .unwrap_or(0);
            self.high = n;
        }
        let delta = self.high - n;
        if delta >= 128 || self.seen & (1 << delta) != 0 {
            return false;
        }
        self.seen |= 1 << delta;
        true
    }
}

struct Candidate {
    addr: SocketAddr,
    token: [u8; 16],
    since: Instant,
    sent: Instant,
}

#[derive(Default)]
struct Validation {
    candidate: Option<Candidate>,
    high_on_active: u64,
}

impl Validation {
    fn observe(&mut self, now: Instant, addr: SocketAddr, seq: u64) -> Option<[u8; 16]> {
        if seq <= self.high_on_active {
            return None;
        }
        if let Some(c) = self.candidate.as_mut() {
            if now.duration_since(c.since) < EXPIRY && c.addr == addr {
                if now.duration_since(c.sent) < RETRY {
                    return None;
                }
                c.sent = now;
                return Some(c.token);
            }
            if now.duration_since(c.sent) < RETRY {
                return None;
            }
        }
        let mut token = [0; 16];
        SystemRandom::new().fill(&mut token).ok()?;
        self.candidate = Some(Candidate {
            addr,
            token,
            since: now,
            sent: now,
        });
        Some(token)
    }

    fn confirm(&mut self, now: Instant, addr: SocketAddr, seq: u64, proof: &[u8]) -> bool {
        if seq <= self.high_on_active
            || !self.candidate.as_ref().is_some_and(|c| {
                c.addr == addr && now.duration_since(c.since) < EXPIRY && c.token == proof
            })
        {
            return false;
        }
        self.candidate = None;
        self.high_on_active = seq;
        true
    }
}

// Keep only a short, contiguous tail of complete encrypted access units.
// Retransmissions use the normal authenticated path with fresh packet numbers.
#[derive(Default)]
struct Tail {
    frames: VecDeque<(u32, Vec<Vec<u8>>)>,
    attempted: Option<(u32, Instant)>,
    bytes: usize,
    excluded: Option<u32>,
    covered: Option<(u32, u32, Instant)>,
}

impl Tail {
    fn push(&mut self, data: &[u8]) {
        let id = u32::from_be_bytes(data[4..8].try_into().unwrap());
        if self.excluded == Some(id) {
            return;
        }
        if self.frames.back().is_none_or(|(n, _)| *n != id) {
            self.frames.push_back((id, Vec::new()));
        }
        self.bytes += data.len();
        self.frames.back_mut().unwrap().1.push(data.to_vec());
        while self.frames.len() > 4 || self.bytes > 24 * 1024 {
            let (old, packets) = self.frames.pop_front().unwrap();
            self.bytes -= packets.iter().map(Vec::len).sum::<usize>();
            if old == id {
                // Drop the rest of an oversized frame as well.
                self.excluded = Some(id);
                break;
            }
        }
    }

    // Redundancy is separated in time from the last motion pictures. It
    // is queued once before the clean picture and strictly capped per pause.
    fn cover(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut bytes = 0;
        let mut start = None;
        let mut output = Vec::new();
        for (id, packets) in self.frames.iter().rev().take(3) {
            let cost = packets.iter().map(Vec::len).sum::<usize>();
            if bytes + cost > 6000 {
                break;
            }
            bytes += cost;
            start = Some(*id);
            output.push(packets.clone());
        }
        self.covered = start
            .zip(self.frames.back())
            .map(|(id, (last, _))| (id, *last, now));
        output.into_iter().rev().flatten().collect()
    }

    fn repair(&mut self, missing: u32, now: Instant) -> Option<Vec<Vec<u8>>> {
        if missing == 0 {
            return None;
        }
        if self.covered.is_some_and(|(first, last, when)| {
            (first..=last).contains(&missing)
                && now.duration_since(when) < Duration::from_millis(380)
        }) {
            return Some(Vec::new());
        }
        if let Some((last, when)) = self.attempted {
            if now.duration_since(when) < Duration::from_millis(550) {
                return Some(Vec::new());
            }
            if last == missing {
                return None;
            }
        }
        let start = self.frames.iter().position(|(id, _)| *id == missing)?;
        let mut output = Vec::new();
        for (offset, (id, packets)) in self.frames.range(start..).enumerate() {
            if *id != missing + offset as u32 || packets.is_empty() {
                return None;
            }
            output.extend(packets.iter().cloned());
        }
        self.attempted = Some((missing, now));
        Some(output)
    }
}

// Estimate serialization rate within one packet train. Discard tiny samples,
// gaps between source frames and sub-millisecond bursts. Report each sample once.
// Only frames at least as new as the newest one seen count: a replayed frame's
// packets come back to back at line rate and would read as a fast link.
#[derive(Default)]
struct Dispersion {
    train: Option<(u32, Instant, usize)>,
    latest: Option<u32>,
    kbps: u32,
}
impl Dispersion {
    fn observe(&mut self, id: u32, now: Instant, bytes: usize) {
        if self.latest.is_some_and(|latest| id < latest) {
            return;
        }
        self.latest = Some(id);
        if let Some((current, start, total)) = &mut self.train {
            if *current == id {
                *total += bytes;
                let us = now.duration_since(*start).as_micros();
                if *total >= 1800 && us >= 1000 {
                    self.kbps = ((*total as u128 * 8000 / us).min(100_000)) as u32;
                }
                return;
            }
        }
        self.train = Some((id, now, 0));
    }
}

// The high bit exists only on the viewer's local supervisor pipe. Session
// sequence numbers are limited to one million.
const AUTO: u32 = 1 << 31;
const QUICK: u32 = 1 << 30;
const DELAYED: u32 = 1 << 28;
const REPLAY: u32 = 1 << 29;
const QUIET_PULSE: Duration = Duration::from_millis(300);

pub struct Path {
    tail: OnceLock<Mutex<Tail>>,
    history: OnceLock<Mutex<replay::History>>,
    requests: Mutex<replay::Requests>,
    complete: AtomicU32,
    socket: UdpSocket,
    peer: RwLock<SocketAddr>,
    out: hmac::Key,
    incoming: hmac::Key,
    next: AtomicU64,
    disconnected: AtomicBool,
    refreshes: AtomicU64,
    /// Replay requests sent: a hole in one record, holes in several, a prediction.
    asked: [AtomicU64; 3],
    held: AtomicU32,
    /// kbit/s the receiver last saw a packet train arrive at; 0 until one
    /// qualifies. Zero samples (tiny or sub-millisecond trains) keep the last.
    link: AtomicU32,
    /// Where the single-byte keyframe request goes: stdout for the worker,
    /// anything else for an in-process viewer.
    command: Mutex<Box<dyn Write + Send>>,
    /// The conceal policy: a missing record is given up after the short wait
    /// (`receive::CONCEAL_WAIT`, 120 ms) instead of the replay budget, and
    /// the records after it go on to the decoder.
    conceal: AtomicBool,
    /// The viewer's smoothed round trip in microseconds, from repair round
    /// trips (a request to the first shard it brings back); 0 until one.
    srtt: AtomicU32,
    /// Set by `stop`: `run` leaves its loop within one read timeout.
    halt: AtomicBool,
    sender: bool,
    index: u8,
}

impl Path {
    pub fn new(
        socket: UdpSocket,
        peer: SocketAddr,
        secret: &[u8; 32],
        index: u8,
        sender: bool,
    ) -> io::Result<Arc<Self>> {
        socket.set_read_timeout(Some(TICK))?;
        Ok(Arc::new(Self {
            socket,
            tail: OnceLock::new(),
            history: OnceLock::new(),
            requests: Mutex::default(),
            complete: AtomicU32::new(0),
            peer: RwLock::new(peer),
            out: key(secret, index, sender),
            incoming: key(secret, index, !sender),
            next: AtomicU64::new(1),
            disconnected: AtomicBool::new(false),
            refreshes: AtomicU64::new(0),
            asked: std::array::from_fn(|_| AtomicU64::new(0)),
            held: AtomicU32::new(u32::MAX),
            link: AtomicU32::new(0),
            command: Mutex::new(Box::new(io::stdout())),
            conceal: AtomicBool::new(false),
            srtt: AtomicU32::new(0),
            halt: AtomicBool::new(false),
            sender,
            index,
        }))
    }

    pub fn set_output(&self, out: Box<dyn Write + Send>) {
        *self.command.lock().unwrap() = out;
    }

    /// Ends `run` on this path's thread: a host app that embeds the sender
    /// stops its paths instead of exiting the process.
    pub fn stop(&self) {
        self.halt.store(true, Ordering::Release);
    }

    pub fn set_conceal(&self, on: bool) {
        self.conceal.store(on, Ordering::Release);
    }

    pub fn conceal(&self) -> bool {
        self.conceal.load(Ordering::Acquire)
    }

    /// The viewer's smoothed round trip; zero until a repair has answered.
    pub fn srtt(&self) -> Duration {
        Duration::from_micros(self.srtt.load(Ordering::Relaxed) as u64)
    }

    // One repair round trip: the request, then the first shard it brought
    // back. The estimate moves an eighth of the way to each sample. A sample
    // past one and a half times the estimate is a repair whose first answer
    // was lost whole and whose second one answers: two trips, so it counts
    // as half (left in whole, each lost repair pushed the estimate out —
    // 249 ms read as 486 over one run — and the next re-ask was later
    // still). Past twice the estimate even halved it is something else,
    // and is left out.
    pub fn sample_rtt(&self, sample: Duration) {
        let current = self.srtt();
        if sample < Duration::from_millis(1) || sample > Duration::from_secs(3) {
            return;
        }
        let mut sample = sample;
        if current > Duration::ZERO && sample > current * 3 / 2 {
            sample /= 2;
            if sample > current * 2 {
                return;
            }
        }
        let micros = sample.as_micros() as i64;
        let mut old = self.srtt.load(Ordering::Relaxed);
        loop {
            let new = if old == 0 {
                micros
            } else {
                old as i64 + (micros - old as i64) / 8
            } as u32;
            match self
                .srtt
                .compare_exchange_weak(old, new, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return,
                Err(current) => old = current,
            }
        }
    }

    /// How long the viewer waits for a repair before it asks again for the
    /// same hole that has shown no progress: a round trip and the sender's
    /// reaction, never under the shipped spacing. Until a repair has been
    /// timed the trip is assumed a long one: at the floor the first holes of
    /// a session on a 240 ms path were asked twice over, the second request
    /// leaving before the first repair could arrive, and every duplicate
    /// repair was another 90-datagram burst. A hole whose repair partly
    /// arrived is asked again after [`replay::PROGRESS_GAP`] instead.
    pub(super) fn retry(&self) -> Duration {
        let srtt = self.srtt();
        if srtt.is_zero() {
            return Duration::from_millis(300);
        }
        (srtt + Duration::from_millis(60))
            .clamp(Duration::from_millis(155), Duration::from_millis(600))
    }

    /// The two waits for a missing record: the replay budget of the shipped
    /// policy, and the conceal policy's short wait. Both are the shipped
    /// constants on a short round trip (the budget never shrinks below
    /// `replay::WAIT`); the budget grows to cover two retries and a repair's
    /// spread, the conceal wait is one and a half round trips. At the floor
    /// spacing the budget is the shipped 550 ms to the millisecond; before any
    /// round trip has been timed it is two of the assumed long retries.
    pub fn waits(&self) -> (Duration, Duration) {
        let hold = (self.retry() * 2 + Duration::from_millis(240))
            .max(replay::WAIT)
            .min(Duration::from_millis(1000));
        (
            hold,
            (self.srtt() * 3 / 2).max(super::receive::CONCEAL_WAIT),
        )
    }

    // The request bookkeeping with this path's retry spacing in place.
    fn spaced(&self) -> std::sync::MutexGuard<'_, replay::Requests> {
        let mut requests = self.requests.lock().unwrap();
        requests.retry = self.retry();
        requests
    }

    fn target(&self) -> SocketAddr {
        *self.peer.read().unwrap()
    }

    fn write(&self, kind: u8, data: &[u8], addr: SocketAddr) -> io::Result<usize> {
        let mut wire = [0; MAX];
        wire[0] = kind;
        wire[1..PREFIX].copy_from_slice(&self.next.fetch_add(1, Ordering::Relaxed).to_be_bytes());
        let end = PREFIX + data.len();
        wire[PREFIX..end].copy_from_slice(data);
        let tag = hmac::sign(&self.out, &wire[..end]);
        wire[end..end + TAG].copy_from_slice(tag.as_ref());
        self.socket.send_to(&wire[..end + TAG], addr)
    }

    // Set by the managed viewer only after validating and accepting the
    // encrypted end-of-burst frame. Seeing a newer fragment revokes the hold.
    pub fn set_hold(&self, delivered: u32) {
        // Wake before the next motion slot when the receive stream is active.
        // A still screen and all older modes retain the normal timeout.
        let motion = AUTO | QUICK | REPLAY;
        let old = self.held.swap(delivered, Ordering::AcqRel);
        if (old == motion) != (delivered == motion) {
            let _ = self.socket.set_read_timeout(Some(if delivered == motion {
                Duration::from_millis(23)
            } else {
                TICK
            }));
        }
    }

    pub fn enable_replay(&self) {
        self.history.get_or_init(Mutex::default);
    }

    pub fn delayed(&self) -> bool {
        self.held.load(Ordering::Acquire) == (AUTO | QUICK | REPLAY | DELAYED)
    }
    pub fn motion_replay(&self) -> bool {
        if self.delayed() {
            return true;
        }
        self.held.load(Ordering::Acquire) == (AUTO | QUICK | REPLAY)
    }
    /// No frame has been delivered yet, so the viewer has said nothing about
    /// its arm: the receiver's cold start.
    pub fn unindicated(&self) -> bool {
        self.held.load(Ordering::Acquire) == u32::MAX
    }

    pub fn remember(&self, id: u32, body: &[u8], independent: bool, compact: bool) {
        if let Some(history) = self.history.get() {
            history
                .lock()
                .unwrap()
                .store(id, body, independent, compact, Instant::now());
        }
    }

    /// Returns whether a request went out: the viewer times the repair by it.
    pub fn request_replay(&self, first: u32, flags: u8, fragments: replay::Shards) -> bool {
        if !self.spaced().start(first, flags, Instant::now()) {
            return false;
        }
        self.write_request(first, flags, fragments);
        true
    }

    /// Like `request_replay` for a hole whose repair partly arrived: the
    /// same hole may be named again after [`replay::PROGRESS_GAP`], not a
    /// whole round trip — what is still missing is known, and the rest of
    /// the first repair is not coming.
    pub fn request_replay_after_progress(
        &self,
        first: u32,
        flags: u8,
        fragments: replay::Shards,
    ) -> bool {
        let mut requests = self.requests.lock().unwrap();
        requests.retry = replay::PROGRESS_GAP;
        if !requests.start(first, flags, Instant::now()) {
            return false;
        }
        drop(requests);
        self.write_request(first, flags, fragments);
        true
    }

    // Experiment (`parallel`): a different, already proven hole may be
    // requested while an earlier request is still in flight.
    pub fn request_replay_now(&self, first: u32, flags: u8) -> bool {
        if !self.spaced().start_unspaced(first, flags, Instant::now()) {
            return false;
        }
        self.write_request(first, flags, replay::Shards::MAX);
        true
    }

    // `first ‖ flags ‖ 128 shard bits`: 21 bytes.
    fn write_request(&self, first: u32, flags: u8, fragments: replay::Shards) {
        let mut data = [0u8; 21];
        data[..4].copy_from_slice(&first.to_be_bytes());
        data[4] = flags;
        data[5..].copy_from_slice(&fragments.to_be_bytes());
        eprintln!("nack={first} mask={flags} shards={fragments}");
        let kind = if flags & replay::HINT != 0 {
            2
        } else if (flags & replay::MASK).count_ones() > 1 {
            1
        } else {
            0
        };
        self.asked[kind].fetch_add(1, Ordering::Relaxed);
        let _ = self.write(NACK, &data, self.target());
    }

    pub fn enable_repair(&self) {
        self.tail.get_or_init(Mutex::default);
    }
    pub fn delivered(&self, next: u32) {
        self.complete.store(next, Ordering::Release);
    }
    pub fn refresh(&self) {
        let _ = self.write(REFRESH, &[0; 16], self.target());
    }

    /// The receiver's latest rate measurement in kbit/s, 0 before the first one.
    ///
    /// It is the rate a train arrived at, so it reads as the link's drain rate
    /// only while trains arrive faster than that: pace at twice this, never
    /// below it, or the measurement follows the pacing down (each spread frame
    /// would measure slower than the last).
    pub fn link_kbps(&self) -> u32 {
        self.link.load(Ordering::Acquire)
    }

    pub fn refreshes(&self) -> u64 {
        self.refreshes.load(Ordering::Relaxed)
    }

    /// Replay requests sent so far: one for a hole in a single record, ones
    /// for holes in several records at once, twos for predictions.
    pub fn asked(&self) -> [u64; 3] {
        std::array::from_fn(|i| self.asked[i].load(Ordering::Relaxed))
    }

    pub fn offline(&self) -> bool {
        self.disconnected.load(Ordering::Acquire)
    }

    pub fn cover_pause(&self) {
        if self.offline() {
            return;
        }
        if let Some(cache) = self.tail.get() {
            let packets = cache.lock().unwrap().cover(Instant::now());
            if !packets.is_empty() {
                eprintln!("pause_cover={}", packets.len());
                for data in packets {
                    let _ = self.write(MEDIA, &data, self.target());
                }
            }
        }
    }

    pub fn send(&self, data: &[u8]) -> io::Result<usize> {
        if self.offline() {
            return Ok(0);
        }
        if let Some(cache) = self.tail.get() {
            // A check refers to an older record. Keep it out of the pause cache.
            let index = u32::from_be_bytes(data[8..12].try_into().unwrap());
            if index as usize & super::diagonal::FLAG == 0 {
                cache.lock().unwrap().push(data);
            }
        }
        self.write(MEDIA, data, self.target())
    }

    fn open<'a>(&self, wire: &'a [u8], window: &mut Window) -> Option<(u8, u64, &'a [u8])> {
        if !(PREFIX + TAG..=MAX).contains(&wire.len()) {
            return None;
        }
        let (msg, tag) = wire.split_at(wire.len() - TAG);
        hmac::verify(&self.incoming, msg, tag).ok()?;
        let seq = u64::from_be_bytes(msg[1..PREFIX].try_into().ok()?);
        let payload = &msg[PREFIX..];
        let valid = match msg[0] {
            MEDIA => !self.sender && payload.len() > super::HEADER,
            PULSE | REFRESH => {
                self.sender
                    && (payload.len() == 16 || (self.tail.get().is_some() && payload.len() == 20))
            }
            NACK => self.sender && self.history.get().is_some() && payload.len() == 21,
            WAKE => !self.sender && payload.len() == 16,
            VERIFY | PROOF => payload.len() == 16,
            _ => false,
        };
        (valid && window.accept(seq)).then_some((msg[0], seq, payload))
    }

    pub fn run(&self, quick_sender: bool, mut on_media: impl FnMut(&[u8]) -> bool) {
        let mut window = Window::default();
        let mut validation = Validation::default();
        let mut next_pulse = Instant::now();
        let mut last_media: Option<Instant> = None;
        let mut hinted = false;
        let mut last_data: Option<Instant> = None;
        let mut last_feedback: Option<Instant> = None;
        let mut next_request = next_pulse;
        let mut next_idr = next_pulse;
        let mut buf = [0; MAX + 1];
        let report = std::env::var_os("NEARRTC_REPORT").is_some();
        // Pacing by the receiver's measurement is opt-in: every baseline so
        // far was taken with the fixed 8 ms spread.
        let pace = std::env::var_os("NEARRTC_PACE").is_some();
        let origin = Instant::now();
        let mut received = 0u64;
        let mut latest = 0u32;
        let mut rate = Dispersion::default();
        let mut quiet = false;
        let resumed_gap = if quick_sender { QUIET_PULSE + GAP } else { GAP };
        loop {
            if self.halt.load(Ordering::Acquire) {
                break;
            }
            let now = Instant::now();
            // Once a bidirectional path falls silent, keep its NAT binding
            // alive with small probes instead of enqueuing obsolete video.
            if self.sender
                && now >= next_pulse
                && last_feedback.is_some_and(|t| now.duration_since(t) > DISCONNECT)
            {
                if !self.disconnected.swap(true, Ordering::AcqRel) {
                    eprintln!("path={} reconnecting", self.index);
                }
                let _ = self.write(WAKE, &[0; 16], self.target());
                next_pulse = now + RETRY;
            }
            // Opt-in on every arm (NEARRTC_LAB_PREDICT): a prediction has no
            // evidence of loss, and a sender stalled by its own machine looks
            // the same as a burst that took four pictures — it sent four whole
            // records back each time (the Mac at load 300: 139 repairs of 50+
            // datagrams). The hole request, which names shards, needs no
            // prediction: it goes out when later records prove the hole.
            if !self.sender && !hinted && self.motion_replay() && super::lab().predict {
                // GAP, not 45 ms: a keyframe takes the encoder 25–40 ms and
                // spreads over 30 more, and predicting through that silence
                // sent the keyframe back whole — 120 datagrams, and the burst
                // made the next silence.
                if let Some(gap) = last_data
                    .map(|t| now.duration_since(t))
                    .filter(|&dt| dt >= GAP)
                {
                    let first = self.complete.load(Ordering::Acquire);
                    let request = self.spaced().predict(first, gap, now);
                    // Allow a second timeout to extend a shifted prediction.
                    hinted = request.is_some() || gap >= GAP;
                    if let Some((start, flags)) = request {
                        self.write_request(start, flags, replay::Shards::MAX);
                    }
                }
            }
            if !self.sender && now >= next_pulse {
                let indication = self.held.load(Ordering::Acquire);
                let auto = indication != u32::MAX && indication & AUTO != 0;
                let held = if auto {
                    indication & !(AUTO | QUICK | REPLAY | DELAYED)
                } else {
                    indication
                };
                quiet = auto
                    && indication & QUICK != 0
                    && latest == held
                    && held != 0
                    && last_media.is_some_and(|t| now.duration_since(t) > RETRY);
                let stalled =
                    last_media.is_some_and(|t| needs_refresh(now.duration_since(t), latest, held));
                let pending = (self.delayed()
                    && last_media
                        .is_some_and(|t| now.duration_since(t) < Duration::from_millis(280)))
                    || stalled
                        && self.motion_replay()
                        && self
                            .spaced()
                            .pending(self.complete.load(Ordering::Acquire), now);
                let kind = if stalled && !pending && now >= next_request {
                    next_request = now + RETRY;
                    REFRESH
                } else {
                    PULSE
                };
                let mut info = [0u8; 20];
                let ack = if auto && kind == REFRESH {
                    self.complete.load(Ordering::Acquire)
                } else {
                    latest
                };
                info[..4].copy_from_slice(&ack.to_be_bytes());
                info[4..12].copy_from_slice(&received.to_be_bytes());
                info[12..16].copy_from_slice(&(origin.elapsed().as_millis() as u32).to_be_bytes());
                info[16..].copy_from_slice(&std::mem::take(&mut rate.kbps).to_be_bytes());
                let _ = self.write(kind, &info[..if auto { 20 } else { 16 }], self.target());
                next_pulse = now
                    + if quiet {
                        QUIET_PULSE
                    } else if held == u32::MAX {
                        TICK
                    } else {
                        Duration::from_millis(60)
                    };
            }
            let (len, addr) = match self.socket.recv_from(&mut buf) {
                Ok(pair) => pair,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue
                }
                Err(_) => {
                    std::thread::sleep(TICK);
                    continue;
                }
            };
            let Some((kind, seq, data)) = self.open(&buf[..len], &mut window) else {
                continue;
            };
            let now = Instant::now();
            let active = addr == self.target();
            let mut migrated = false;
            if active {
                validation.high_on_active = validation.high_on_active.max(seq);
            } else if kind == PROOF {
                if !validation.confirm(now, addr, seq, data) {
                    continue;
                }
                *self.peer.write().unwrap() = addr;
                eprintln!("path={} peer_validated", self.index);
                migrated = true;
            } else if let Some(token) = validation.observe(now, addr, seq) {
                let _ = self.write(VERIFY, &token, addr);
            }
            // A valid fragment may be consumed immediately. Sending media to
            // this address still requires proof of bidirectional reachability.
            if kind == NACK && active {
                let first = u32::from_be_bytes(data[..4].try_into().unwrap());
                if let Some(history) = self.history.get() {
                    let records = history.lock().unwrap().take(
                        first,
                        data[4],
                        replay::Shards::from_be_bytes(data[5..21].try_into().unwrap()),
                        now,
                    );
                    if !records.is_empty() {
                        // The time is since this path started, the session's
                        // own clock: a viewer's first seconds are read off it.
                        eprintln!(
                            "replay={first} packets={} at_ms={}",
                            records.len(),
                            origin.elapsed().as_millis()
                        );
                        for (n, packet) in records.iter().enumerate() {
                            // Three datagrams a millisecond (the stream itself is
                            // one): a repair goes out like a frame does, not as one
                            // burst a Wi-Fi link drops whole.
                            if n > 0 && n % 3 == 0 {
                                std::thread::sleep(Duration::from_millis(1));
                            }
                            let _ = self.write(MEDIA, packet, addr);
                        }
                    }
                }
                continue;
            }
            if kind == VERIFY {
                let _ = self.write(PROOF, data, addr);
            } else if kind == MEDIA {
                let index = u32::from_be_bytes(data[4..8].try_into().unwrap());
                latest = latest.max(index.saturating_add(1));
                received += (len + 28) as u64;
                let mode = self.held.load(Ordering::Acquire);
                if mode != u32::MAX && mode & AUTO != 0 {
                    rate.observe(index, now, len + 28);
                }
                if quiet {
                    // Resume regular delivery feedback on the first new packet.
                    quiet = false;
                    next_pulse = now;
                }
                last_media = Some(now);
                // Delayed parity is not evidence that the next picture is here.
                if data[8] & 0x80 == 0 {
                    last_data = Some(now);
                    hinted = false;
                }
                if !on_media(data) {
                    return;
                }
            }
            if self.sender
                && (active || migrated)
                && (kind == PULSE || kind == REFRESH || kind == VERIFY || migrated)
            {
                if report && matches!(kind, PULSE | REFRESH) {
                    let id = u32::from_be_bytes(data[..4].try_into().unwrap());
                    let bytes = u64::from_be_bytes(data[4..12].try_into().unwrap());
                    let ms = u32::from_be_bytes(data[12..16].try_into().unwrap());
                    if data.len() == 20 {
                        let sample = u32::from_be_bytes(data[16..].try_into().unwrap());
                        if sample != 0 && pace {
                            self.link.store(sample, Ordering::Release);
                        }
                        eprintln!("ack {id} {bytes} {ms} {sample}");
                    } else {
                        eprintln!("ack {id} {bytes} {ms}");
                    }
                }
                let resumed = last_feedback.is_some_and(|t| now.duration_since(t) > resumed_gap);
                if self.disconnected.swap(false, Ordering::AcqRel) {
                    eprintln!("path={} resumed", self.index);
                }
                last_feedback = Some(now);
                if (migrated || resumed || kind == REFRESH || kind == VERIFY) && now >= next_idr {
                    if kind == REFRESH && data.len() == 20 && !resumed {
                        if let Some(cache) = self.tail.get() {
                            let missing = u32::from_be_bytes(data[..4].try_into().unwrap());
                            let packets = cache.lock().unwrap().repair(missing, now);
                            if let Some(packets) = packets {
                                if !packets.is_empty() {
                                    eprintln!("tail_repair={} packets={}", missing, packets.len());
                                    for packet in packets {
                                        let _ = self.write(MEDIA, &packet, self.target());
                                    }
                                }
                                continue;
                            }
                        }
                    }
                    self.refreshes.fetch_add(1, Ordering::Relaxed);
                    // Single-byte local command to the encoder supervisor.
                    let mut out = self.command.lock().unwrap();
                    if out.write_all(b"K").and_then(|_| out.flush()).is_err() {
                        return;
                    }
                    next_idr = now + GAP;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_retransmits_a_complete_suffix_once_then_requests_a_keyframe() {
        let mut tail = Tail::default();
        let now = Instant::now();
        for id in 1u32..=5 {
            let mut data = [0u8; 32];
            data[4..8].copy_from_slice(&id.to_be_bytes());
            tail.push(&data);
            tail.push(&data);
        }
        assert!(tail.repair(0, now).is_none());
        assert!(tail.repair(1, now).is_none());
        assert!(tail.repair(6, now).is_none());
        let packets = tail.repair(3, now).unwrap();
        assert_eq!(packets.len(), 6);
        assert_eq!(packets[0][7], 3);
        assert_eq!(packets[5][7], 5);
        assert_eq!(tail.repair(3, now + RETRY).unwrap().len(), 0);
        assert!(tail.repair(3, now + Duration::from_secs(1)).is_none());
    }

    #[test]
    fn proactive_repair_is_bounded_and_only_suppresses_covered_requests() {
        let mut tail = Tail::default();
        let start = Instant::now();
        for id in 1..=4 {
            let mut data = [0u8; 1024];
            data[7] = id;
            tail.push(&data);
            tail.push(&data);
        }
        let v = tail.cover(start);
        assert_eq!(v.iter().map(|p| p[7]).collect::<Vec<_>>(), vec![3, 3, 4, 4]);
        assert_eq!(tail.repair(3, start + RETRY).unwrap().len(), 0);
        assert!(tail.repair(5, start + RETRY).is_none());
        assert_eq!(tail.repair(3, start + RETRY * 2).unwrap().len(), 4);
    }

    #[test]
    fn oversized_unit_is_never_partially_replayed() {
        let mut tail = Tail::default();
        let mut data = [0u8; 1024];
        data[7] = 1;
        for _ in 0..30 {
            tail.push(&data);
        }
        data[7] = 2;
        tail.push(&data);
        assert!(tail.repair(1, Instant::now()).is_none());
        assert_eq!(tail.repair(2, Instant::now()).unwrap().len(), 1);
    }

    #[test]
    fn rate_excludes_first_packet_and_the_pause_between_frames() {
        let mut sample = Dispersion::default();
        let now = Instant::now();
        sample.observe(0, now, 1100);
        sample.observe(1, now + Duration::from_millis(1000), 100);
        sample.observe(1, now + Duration::from_millis(1016), 1000);
        assert_eq!(sample.kbps, 0);
        sample.observe(1, now + Duration::from_millis(1032), 1000);
        assert_eq!(sample.kbps, 500);
    }

    #[test]
    fn a_replayed_frame_does_not_read_as_a_fast_link() {
        let mut sample = Dispersion::default();
        let now = Instant::now();
        // Frame 1's packets arrive spaced: a slow link.
        sample.observe(1, now, 1100);
        sample.observe(1, now + Duration::from_millis(30), 1000);
        sample.observe(1, now + Duration::from_millis(60), 1000);
        let slow = sample.kbps;
        assert!(slow > 0 && slow < 1000);
        // Frame 2 is newer; then frame 1 comes back replayed, back to back.
        sample.observe(2, now + Duration::from_millis(90), 1100);
        for i in 0..20 {
            sample.observe(1, now + Duration::from_millis(100 + i), 1200);
        }
        assert_eq!(sample.kbps, slow);
        // A new frame arriving back to back at line rate still counts.
        for i in 0..20 {
            sample.observe(3, now + Duration::from_millis(200 + i), 1200);
        }
        assert!(sample.kbps > 1000);
    }

    #[test]
    fn a_hold_is_specific_to_the_delivered_frame_and_expires() {
        let quiet = Duration::from_millis(400);
        assert!(needs_refresh(quiet, 5, u32::MAX));
        assert!(needs_refresh(quiet, 5, 0));
        assert!(!needs_refresh(quiet, 5, 5));
        assert!(needs_refresh(quiet, 6, 5));
        assert!(needs_refresh(Duration::from_secs(12), 5, 5));
        assert!(!needs_refresh(GAP, 6, 5));
    }

    #[test]
    fn replay_window_allows_reordering_but_forgets_old_ranges() {
        let mut window = Window::default();
        assert!(window.accept(129));
        assert!(window.accept(2));
        assert!(!window.accept(2));
        assert!(!window.accept(1));
        assert!(window.accept(130));
        assert!(!window.accept(129));
        assert!(window.accept(1000));
        assert!(!window.accept(130));
        assert!(window.accept(999));
    }

    #[test]
    fn the_waits_are_the_shipped_ones_on_a_short_trip_and_grow_with_a_long_one() -> io::Result<()> {
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        let peer = socket.local_addr()?;
        let path = Path::new(socket, peer, &[3; 32], 0, false)?;
        let ms = Duration::from_millis;
        let shipped = (replay::WAIT, super::super::receive::CONCEAL_WAIT);
        // A cold start: no frame delivered, so no arm named yet; the
        // receiver holds and repairs as the replay arm until one is.
        assert!(path.unindicated());
        assert!(!path.motion_replay());
        path.set_hold(AUTO | QUICK | REPLAY);
        assert!(!path.unindicated());
        assert!(path.motion_replay());
        path.set_hold(u32::MAX);
        // No repair timed yet: the trip is assumed long, and the budget
        // covers two of those retries (a 240 ms path asked each hole twice
        // at join under the floor spacing, before its repair could arrive).
        assert_eq!(path.retry(), ms(300));
        assert_eq!(path.waits(), (ms(840), super::super::receive::CONCEAL_WAIT));
        assert_eq!(replay::window(ms(840)), replay::WINDOW + 17);
        path.sample_rtt(ms(80));
        assert_eq!(path.srtt(), ms(80));
        assert_eq!(path.retry(), ms(155));
        assert_eq!(path.waits(), shipped);
        assert_eq!(replay::window(shipped.0), replay::WINDOW);
        // An eighth of the way to each sample; an absurd one is ignored.
        path.sample_rtt(ms(120));
        assert_eq!(path.srtt(), ms(85));
        path.sample_rtt(Duration::from_secs(5));
        assert_eq!(path.srtt(), ms(85));
        // A repair answered only by its second attempt reads as two round
        // trips and counts as one: 282 ms is 141, an eighth of the way on.
        path.sample_rtt(ms(282));
        assert_eq!(path.srtt(), ms(92));
        // More than twice the estimate even halved is not a round trip.
        path.sample_rtt(ms(400));
        assert_eq!(path.srtt(), ms(92));
        // A long trip: two retries and a keyframe's spread to hold, one and a
        // half round trips to conceal, and a window that covers the whole wait.
        path.srtt.store(400_000, Ordering::Relaxed);
        let (hold, conceal) = path.waits();
        assert_eq!((hold, conceal), (replay::LONGEST, ms(600)));
        assert_eq!(replay::window(hold), replay::WINDOW_MAX);
        path.srtt.store(250_000, Ordering::Relaxed);
        let (hold, _) = path.waits();
        assert_eq!(hold, ms(860));
        assert_eq!(replay::window(hold), replay::WINDOW + 18);
        Ok(())
    }

    #[test]
    fn motion_requests_are_authenticated_and_opt_in() -> io::Result<()> {
        let bind = || UdpSocket::bind("127.0.0.1:0");
        let socket = bind()?;
        let peer = socket.local_addr()?;
        let tx = Path::new(socket, peer, &[3; 32], 0, true)?;
        let rx = Path::new(bind()?, peer, &[3; 32], 0, false)?;
        let mut wire = [0; MAX];
        let mut window = Window::default();
        let mut request = [0u8; 21];
        request[4] = 1;
        rx.write(NACK, &request, peer)?;
        let len = tx.socket.recv_from(&mut wire)?.0;
        assert!(tx.open(&wire[..len], &mut window).is_none());
        tx.enable_replay();
        wire[PREFIX + 6] ^= 1;
        assert!(tx.open(&wire[..len], &mut window).is_none());
        wire[PREFIX + 6] ^= 1;
        assert_eq!(
            tx.open(&wire[..len], &mut window),
            Some((NACK, 1, &request[..]))
        );
        assert!(tx.open(&wire[..len], &mut window).is_none());
        rx.write(NACK, &request[..20], peer)?;
        let len = tx.socket.recv_from(&mut wire)?.0;
        assert!(tx.open(&wire[..len], &mut window).is_none());
        rx.set_hold(AUTO | QUICK | REPLAY);
        assert!(rx.motion_replay());
        rx.set_hold(AUTO | QUICK | REPLAY | 2);
        assert!(!rx.motion_replay());
        rx.set_hold(AUTO | QUICK);
        assert!(!rx.motion_replay());
        Ok(())
    }

    #[test]
    fn authenticate_before_advancing_the_window() -> io::Result<()> {
        let bind = || UdpSocket::bind("127.0.0.1:0");
        let socket = bind()?;
        let peer = socket.local_addr()?;
        let tx = Path::new(bind()?, peer, &[1; 32], 0, true)?;
        let rx = Path::new(socket, peer, &[1; 32], 0, false)?;
        let payload = [8; super::super::HEADER + super::super::CHUNK];
        assert_eq!(tx.send(&payload)?, MAX);
        let mut wire = [0; MAX];
        assert_eq!(rx.socket.recv_from(&mut wire)?.0, MAX);
        let mut window = Window::default();
        for (secret, index) in [([2; 32], 0), ([1; 32], 1)] {
            let wrong = Path::new(bind()?, peer, &secret, index, false)?;
            assert!(wrong.open(&wire, &mut window).is_none());
        }
        assert!(tx.open(&wire, &mut window).is_none());
        for i in [0, 1, PREFIX, MAX - 1] {
            wire[i] ^= 1;
            assert!(rx.open(&wire, &mut window).is_none());
            wire[i] ^= 1;
        }
        assert_eq!(rx.open(&wire, &mut window), Some((MEDIA, 1, &payload[..])));
        assert!(rx.open(&wire, &mut window).is_none());
        Ok(())
    }

    #[test]
    fn migration_requires_a_live_challenge_on_the_matching_endpoint() {
        let start = Instant::now();
        let old = "127.0.0.1:4000".parse().unwrap();
        let new = "127.0.0.2:5000".parse().unwrap();
        let mut v = Validation::default();
        let mut wrong = v.observe(start, new, 1).unwrap();
        assert!(v.observe(start + TICK, new, 2).is_none());
        let token = v.observe(start + RETRY, new, 3).unwrap();
        assert_eq!(token, wrong);
        wrong[0] ^= 1;
        assert!(!v.confirm(start + RETRY, old, 4, &token));
        assert!(!v.confirm(start + RETRY, new, 5, &wrong));
        v.high_on_active = 7;
        assert!(!v.confirm(start + RETRY, new, 6, &token));
        assert!(!v.confirm(start + EXPIRY, new, 8, &token));
        let next = v.observe(start + EXPIRY, new, 9).unwrap();
        assert!(v.confirm(start + EXPIRY, new, 10, &next));
        assert!(!v.confirm(start + EXPIRY, new, 11, &next));
        assert!(v.observe(start + EXPIRY, old, 9).is_none());
    }
}
