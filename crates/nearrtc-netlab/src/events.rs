//! Structured run events, written as JSON Lines (`events.jsonl`).
//!
//! Every event carries the same eleven keys, always in the same order:
//! `seq, t_ms, kind, session, direction, path, traffic_class, from, to,
//! reason, detail`. Fields a kind does not use are `null`, so lines can
//! be compared byte-for-byte across runs: the encoding is deterministic.
//!
//! [`JsonlWriter`] enforces the invariants that make the stream useful:
//! `seq` strictly increases and `t_ms` never goes backwards, and each
//! [`EventKind`] fills exactly the fields it owns. [`JsonlReader`] (and
//! [`Event::from_json`]) read the same lines back and enforce the same
//! invariants, so what the writer emits round-trips through the reader.
//!
//! Schema versions: v2 adds [`EventKind::Migration`] and nothing else —
//! the change is additive, so a v1 stream is a valid v2 stream and is
//! still accepted by [`JsonlReader`] and [`Replay`](crate::replay::Replay)
//! unchanged. [`EVENT_SCHEMA_VERSION`] is the version this crate writes.

use core::fmt;
use std::io::{BufRead, Write as IoWrite};

use nearrtc_core::{Direction, PathId, TrafficClass};

use crate::json::Json;

/// The event schema version this crate writes. v2 added the `migration`
/// kind; the change is additive, so v1 streams remain valid and readable.
pub const EVENT_SCHEMA_VERSION: u32 = 2;

/// What happened. The event vocabulary of a run.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum EventKind {
    /// First event of a run; no session or path fields are used.
    RunStart,
    /// One path changed health state.
    HealthTransition,
    /// The scheduler picked a path for traffic of one class.
    Decision,
    /// One traffic class migrated between paths because the policy
    /// decision changed.
    Migration,
    /// Traffic was dropped because no usable path existed.
    PacketDroppedNoPath,
    /// Last event of a run; no session or path fields are used.
    RunEnd,
}

impl EventKind {
    /// All kinds in schema order.
    pub const ALL: [EventKind; 6] = [
        EventKind::RunStart,
        EventKind::HealthTransition,
        EventKind::Decision,
        EventKind::Migration,
        EventKind::PacketDroppedNoPath,
        EventKind::RunEnd,
    ];

    /// The `kind` string written to JSONL.
    pub const fn as_str(self) -> &'static str {
        match self {
            EventKind::RunStart => "run_start",
            EventKind::HealthTransition => "health_transition",
            EventKind::Decision => "decision",
            EventKind::Migration => "migration",
            EventKind::PacketDroppedNoPath => "packet_dropped_no_path",
            EventKind::RunEnd => "run_end",
        }
    }

    /// Parses the `kind` string written by [`EventKind::as_str`].
    pub fn parse(name: &str) -> Option<EventKind> {
        EventKind::ALL.iter().copied().find(|k| k.as_str() == name)
    }
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One of the optional event fields, for error reporting.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum EventField {
    Session,
    Direction,
    Path,
    TrafficClass,
    From,
    To,
    Reason,
}

impl EventField {
    /// The key name of this field.
    pub const fn as_str(self) -> &'static str {
        match self {
            EventField::Session => "session",
            EventField::Direction => "direction",
            EventField::Path => "path",
            EventField::TrafficClass => "traffic_class",
            EventField::From => "from",
            EventField::To => "to",
            EventField::Reason => "reason",
        }
    }
}

impl fmt::Display for EventField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a kind requires a field or must leave it `null`. (`detail`
/// is optional for every kind and handled separately.)
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FieldUse {
    Required,
    Forbidden,
}

/// The field contract of each kind. `detail` is optional for every kind.
fn field_use(kind: EventKind, field: EventField) -> FieldUse {
    match kind {
        EventKind::RunStart | EventKind::RunEnd => FieldUse::Forbidden,
        EventKind::HealthTransition => match field {
            EventField::Session
            | EventField::Direction
            | EventField::Path
            | EventField::From
            | EventField::To
            | EventField::Reason => FieldUse::Required,
            EventField::TrafficClass => FieldUse::Forbidden,
        },
        EventKind::Decision => match field {
            EventField::Session
            | EventField::Direction
            | EventField::Path
            | EventField::TrafficClass
            | EventField::Reason => FieldUse::Required,
            EventField::From | EventField::To => FieldUse::Forbidden,
        },
        EventKind::Migration => match field {
            // A migration moves one class from one path to another, so it
            // is the one kind that fills every field: `path` repeats the
            // destination, `from`/`to` carry the old and new path.
            EventField::Session
            | EventField::Direction
            | EventField::Path
            | EventField::TrafficClass
            | EventField::From
            | EventField::To
            | EventField::Reason => FieldUse::Required,
        },
        EventKind::PacketDroppedNoPath => match field {
            // No path exists: `path` must stay null, that is the point.
            EventField::Path | EventField::From | EventField::To => FieldUse::Forbidden,
            EventField::Session
            | EventField::Direction
            | EventField::TrafficClass
            | EventField::Reason => FieldUse::Required,
        },
    }
}

/// One structured run event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Event {
    /// Monotonic event number, strictly increasing within a stream.
    pub seq: u64,
    /// Milliseconds since the run's monotonic start, non-decreasing.
    pub t_ms: u64,
    pub kind: EventKind,
    /// Session the event belongs to, when session-scoped.
    pub session: Option<u64>,
    /// Direction whose path set the event concerns.
    pub direction: Option<Direction>,
    /// Path the event concerns (the new path on transitions and
    /// migrations).
    pub path: Option<PathId>,
    /// Traffic class the event concerns.
    pub traffic_class: Option<TrafficClass>,
    /// Previous path on a [`EventKind::HealthTransition`] or
    /// [`EventKind::Migration`].
    pub from: Option<PathId>,
    /// Next path on a [`EventKind::HealthTransition`] or
    /// [`EventKind::Migration`].
    pub to: Option<PathId>,
    /// Machine-readable reason code, e.g. `healthy_direct_preferred`.
    pub reason: Option<String>,
    /// Free-form structured detail; never required.
    pub detail: Option<Json>,
}

/// Why an event could not be written or read back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EventError {
    /// `seq` did not strictly increase over the previous event.
    SeqNotIncreasing { seq: u64, last_seq: u64 },
    /// `t_ms` went backwards; event time must be non-decreasing.
    TimeWentBackwards { t_ms: u64, last_t_ms: u64 },
    /// The kind requires this field but it was `null`.
    MissingField { kind: EventKind, field: EventField },
    /// The kind must leave this field `null` but it was set.
    UnexpectedField { kind: EventKind, field: EventField },
    /// The underlying sink failed.
    Io(String),
    /// The line was not a JSON object.
    NotAnObject,
    /// A key the schema requires is missing from the object.
    MissingKey { key: &'static str },
    /// A key the schema does not define appeared in the object.
    UnknownKey { key: String },
    /// A key held a value of the wrong shape.
    BadValue { key: &'static str, message: String },
    /// The failure happened on this line of the JSONL stream.
    Line {
        number: usize,
        cause: Box<EventError>,
    },
}

impl fmt::Display for EventError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EventError::SeqNotIncreasing { seq, last_seq } => {
                write!(f, "seq {seq} does not increase past {last_seq}")
            }
            EventError::TimeWentBackwards { t_ms, last_t_ms } => {
                write!(f, "t_ms {t_ms} is earlier than the previous {last_t_ms}")
            }
            EventError::MissingField { kind, field } => {
                write!(f, "{} event is missing `{}`", kind, field)
            }
            EventError::UnexpectedField { kind, field } => {
                write!(f, "{} event must leave `{}` null", kind, field)
            }
            EventError::Io(msg) => write!(f, "cannot write event: {msg}"),
            EventError::NotAnObject => write!(f, "event line must be a JSON object"),
            EventError::MissingKey { key } => write!(f, "event object is missing `{key}`"),
            EventError::UnknownKey { key } => write!(f, "event object has unknown key `{key}`"),
            EventError::BadValue { key, message } => {
                write!(f, "event field `{key}`: {message}")
            }
            EventError::Line { number, cause } => write!(f, "line {number}: {cause}"),
        }
    }
}

impl std::error::Error for EventError {}

const EVENT_FIELDS: [EventField; 7] = [
    EventField::Session,
    EventField::Direction,
    EventField::Path,
    EventField::TrafficClass,
    EventField::From,
    EventField::To,
    EventField::Reason,
];

impl Event {
    /// A bare event of `kind`: every optional field starts `null`.
    pub fn new(seq: u64, t_ms: u64, kind: EventKind) -> Event {
        Event {
            seq,
            t_ms,
            kind,
            session: None,
            direction: None,
            path: None,
            traffic_class: None,
            from: None,
            to: None,
            reason: None,
            detail: None,
        }
    }

    pub fn with_session(mut self, session: u64) -> Event {
        self.session = Some(session);
        self
    }

    pub fn with_direction(mut self, direction: Direction) -> Event {
        self.direction = Some(direction);
        self
    }

    pub fn with_path(mut self, path: PathId) -> Event {
        self.path = Some(path);
        self
    }

    pub fn with_traffic_class(mut self, class: TrafficClass) -> Event {
        self.traffic_class = Some(class);
        self
    }

    pub fn with_from_to(mut self, from: PathId, to: PathId) -> Event {
        self.from = Some(from);
        self.to = Some(to);
        self
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Event {
        self.reason = Some(reason.into());
        self
    }

    pub fn with_detail(mut self, detail: Json) -> Event {
        self.detail = Some(detail);
        self
    }

    /// Checks the field contract of [`Event::kind`]: required fields set,
    /// forbidden fields `null`.
    pub fn validate_usage(&self) -> Result<(), EventError> {
        for field in EVENT_FIELDS {
            let filled = self.has_field(field);
            match field_use(self.kind, field) {
                FieldUse::Required if !filled => {
                    return Err(EventError::MissingField {
                        kind: self.kind,
                        field,
                    });
                }
                FieldUse::Forbidden if filled => {
                    return Err(EventError::UnexpectedField {
                        kind: self.kind,
                        field,
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn has_field(&self, field: EventField) -> bool {
        match field {
            EventField::Session => self.session.is_some(),
            EventField::Direction => self.direction.is_some(),
            EventField::Path => self.path.is_some(),
            EventField::TrafficClass => self.traffic_class.is_some(),
            EventField::From => self.from.is_some(),
            EventField::To => self.to.is_some(),
            EventField::Reason => self.reason.is_some(),
        }
    }

    /// The event as a [`Json`] object with the fixed key order `seq,
    /// t_ms, kind, session, direction, path, traffic_class, from, to,
    /// reason, detail`.
    pub fn to_json(&self) -> Json {
        Json::object(vec![
            ("seq", Json::number(self.seq)),
            ("t_ms", Json::number(self.t_ms)),
            ("kind", Json::Str(self.kind.as_str().to_string())),
            ("session", opt_u64(self.session)),
            (
                "direction",
                opt_str_or_null(self.direction.map(direction_str)),
            ),
            ("path", opt_path(self.path)),
            (
                "traffic_class",
                opt_str_or_null(self.traffic_class.map(class_str)),
            ),
            ("from", opt_path(self.from)),
            ("to", opt_path(self.to)),
            ("reason", opt_str_or_null(self.reason.as_deref())),
            ("detail", self.detail.clone().unwrap_or(Json::Null)),
        ])
    }

    /// The JSONL line for this event, without the trailing newline.
    pub fn to_line(&self) -> String {
        self.to_json().to_json_string()
    }

    /// Builds an event from the parsed JSON object a line holds.
    ///
    /// The object must hold exactly the eleven schema keys, with the same
    /// shapes [`Event::to_json`] writes. Unknown keys and missing keys are
    /// rejected, and the kind's field contract is checked, so an event
    /// read back through this function satisfies the same invariants the
    /// writer enforced on it. Key order is not significant.
    pub fn from_json(value: &Json) -> Result<Event, EventError> {
        let pairs = value.as_object().ok_or(EventError::NotAnObject)?;
        for (key, _) in pairs {
            if !SCHEMA_KEYS.contains(&key.as_str()) {
                return Err(EventError::UnknownKey { key: key.clone() });
            }
        }
        let get = |key: &'static str| {
            pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v)
                .ok_or(EventError::MissingKey { key })
        };

        let kind_name = string_of(get("kind")?, "kind")?;
        let kind = EventKind::parse(kind_name).ok_or_else(|| EventError::BadValue {
            key: "kind",
            message: format!("`{kind_name}` is not a known event kind"),
        })?;

        let event = Event {
            seq: uint_of(get("seq")?, "seq")?,
            t_ms: uint_of(get("t_ms")?, "t_ms")?,
            kind,
            session: opt_uint_of(get("session")?, "session")?,
            direction: opt_name(get("direction")?, "direction", direction_from_str)?,
            path: opt_path_of(get("path")?, "path")?,
            traffic_class: opt_name(get("traffic_class")?, "traffic_class", class_from_str)?,
            from: opt_path_of(get("from")?, "from")?,
            to: opt_path_of(get("to")?, "to")?,
            reason: match get("reason")? {
                Json::Null => None,
                v @ Json::Str(_) => Some(string_of(v, "reason")?.to_string()),
                Json::Bool(_) | Json::U32(_) | Json::U64(_) | Json::Array(_) | Json::Object(_) => {
                    return Err(EventError::BadValue {
                        key: "reason",
                        message: "must be a string or null".to_string(),
                    })
                }
            },
            detail: match get("detail")? {
                Json::Null => None,
                detail => Some(detail.clone()),
            },
        };
        event.validate_usage()?;
        Ok(event)
    }
}

/// Every key the event schema defines, in the order [`Event::to_json`]
/// writes them.
const SCHEMA_KEYS: [&str; 11] = [
    "seq",
    "t_ms",
    "kind",
    "session",
    "direction",
    "path",
    "traffic_class",
    "from",
    "to",
    "reason",
    "detail",
];

fn uint_of(value: &Json, key: &'static str) -> Result<u64, EventError> {
    value.as_u64().ok_or_else(|| EventError::BadValue {
        key,
        message: "must be an unsigned integer".to_string(),
    })
}

fn opt_uint_of(value: &Json, key: &'static str) -> Result<Option<u64>, EventError> {
    match value {
        Json::Null => Ok(None),
        v => uint_of(v, key).map(Some),
    }
}

fn opt_path_of(value: &Json, key: &'static str) -> Result<Option<PathId>, EventError> {
    let Some(id) = opt_uint_of(value, key)? else {
        return Ok(None);
    };
    let id = u16::try_from(id).map_err(|_| EventError::BadValue {
        key,
        message: format!("{id} does not fit in a path id"),
    })?;
    Ok(Some(PathId(id)))
}

fn string_of<'a>(value: &'a Json, key: &'static str) -> Result<&'a str, EventError> {
    value.as_str().ok_or_else(|| EventError::BadValue {
        key,
        message: "must be a string".to_string(),
    })
}

fn opt_name<T: Copy>(
    value: &Json,
    key: &'static str,
    parse: fn(&str) -> Option<T>,
) -> Result<Option<T>, EventError> {
    match value {
        Json::Null => Ok(None),
        Json::Str(name) => parse(name).map(Some).ok_or_else(|| EventError::BadValue {
            key,
            message: format!("`{name}` is not a known name"),
        }),
        Json::Bool(_) | Json::U32(_) | Json::U64(_) | Json::Array(_) | Json::Object(_) => {
            Err(EventError::BadValue {
                key,
                message: "must be a string or null".to_string(),
            })
        }
    }
}

fn opt_u64(value: Option<u64>) -> Json {
    match value {
        Some(v) => Json::number(v),
        None => Json::Null,
    }
}

fn opt_str_or_null(value: Option<&str>) -> Json {
    match value {
        Some(v) => Json::Str(v.to_string()),
        None => Json::Null,
    }
}

fn opt_path(value: Option<PathId>) -> Json {
    match value {
        Some(PathId(id)) => Json::number(u64::from(id)),
        None => Json::Null,
    }
}

/// The wire name of a direction.
pub fn direction_str(direction: Direction) -> &'static str {
    match direction {
        Direction::Send => "send",
        Direction::Recv => "recv",
    }
}

/// Parses a direction wire name.
pub fn direction_from_str(name: &str) -> Option<Direction> {
    match name {
        "send" => Some(Direction::Send),
        "recv" => Some(Direction::Recv),
        _ => None,
    }
}

/// The wire name of a traffic class.
pub fn class_str(class: TrafficClass) -> &'static str {
    match class {
        TrafficClass::Control => "control",
        TrafficClass::Audio => "audio",
        TrafficClass::VideoKey => "video_key",
        TrafficClass::VideoDelta => "video_delta",
        TrafficClass::Bulk => "bulk",
    }
}

/// Parses a traffic class wire name.
pub fn class_from_str(name: &str) -> Option<TrafficClass> {
    match name {
        "control" => Some(TrafficClass::Control),
        "audio" => Some(TrafficClass::Audio),
        "video_key" => Some(TrafficClass::VideoKey),
        "video_delta" => Some(TrafficClass::VideoDelta),
        "bulk" => Some(TrafficClass::Bulk),
        _ => None,
    }
}

/// Writes events as JSON Lines, one deterministic line per event.
///
/// Each accepted event is encoded with the fixed key order, validated
/// against its kind's field contract, and appended with a trailing
/// `'\n'`. Sequence and time ordering are enforced against the previous
/// accepted event; a rejected event leaves the writer untouched.
pub struct JsonlWriter<W: IoWrite> {
    inner: W,
    last_seq: Option<u64>,
    last_t_ms: Option<u64>,
    written: u64,
}

impl<W: IoWrite> JsonlWriter<W> {
    /// Wraps a sink, e.g. a [`std::fs::File`] for `events.jsonl`.
    pub fn new(inner: W) -> JsonlWriter<W> {
        JsonlWriter {
            inner,
            last_seq: None,
            last_t_ms: None,
            written: 0,
        }
    }

    /// Validates and writes one event as a JSON line.
    pub fn write(&mut self, event: &Event) -> Result<(), EventError> {
        if let Some(last_seq) = self.last_seq {
            if event.seq <= last_seq {
                return Err(EventError::SeqNotIncreasing {
                    seq: event.seq,
                    last_seq,
                });
            }
        }
        if let Some(last_t_ms) = self.last_t_ms {
            if event.t_ms < last_t_ms {
                return Err(EventError::TimeWentBackwards {
                    t_ms: event.t_ms,
                    last_t_ms,
                });
            }
        }
        event.validate_usage()?;

        let mut line = event.to_line();
        line.push('\n');
        self.inner
            .write_all(line.as_bytes())
            .map_err(|e| EventError::Io(e.to_string()))?;

        self.last_seq = Some(event.seq);
        self.last_t_ms = Some(event.t_ms);
        self.written += 1;
        Ok(())
    }

    /// `seq` of the last accepted event.
    pub fn last_seq(&self) -> Option<u64> {
        self.last_seq
    }

    /// `t_ms` of the last accepted event.
    pub fn last_t_ms(&self) -> Option<u64> {
        self.last_t_ms
    }

    /// Number of lines accepted so far.
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Flushes the underlying sink.
    pub fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }

    /// Returns the sink.
    pub fn into_inner(self) -> W {
        self.inner
    }
}

/// Reads back the JSON Lines a [`JsonlWriter`] produced.
///
/// Each line is parsed with [`Event::from_json`], which restores the full
/// [`Event`] the writer encoded, field contract included. Like the writer,
/// the reader enforces strictly increasing `seq` and non-decreasing
/// `t_ms` across the stream. Per-line failures report the line number.
pub struct JsonlReader<R: BufRead> {
    inner: R,
    line_number: usize,
    last_seq: Option<u64>,
    last_t_ms: Option<u64>,
    read: u64,
}

impl<R: BufRead> JsonlReader<R> {
    /// Wraps a source, e.g. the bytes of an `events.jsonl` file.
    pub fn new(inner: R) -> JsonlReader<R> {
        JsonlReader {
            inner,
            line_number: 0,
            last_seq: None,
            last_t_ms: None,
            read: 0,
        }
    }

    /// Reads the next event, or `None` at end of input.
    pub fn read_event(&mut self) -> Result<Option<Event>, EventError> {
        let mut line = String::new();
        loop {
            line.clear();
            let read = self
                .inner
                .read_line(&mut line)
                .map_err(|e| EventError::Io(e.to_string()))?;
            if read == 0 {
                return Ok(None);
            }
            self.line_number += 1;
            if line.trim().is_empty() {
                // The writer never emits blank lines; skip nothing.
                return Err(self.line_error(EventError::NotAnObject));
            }
            break;
        }
        let value = crate::json::parse(line.trim_end_matches(['\n', '\r'])).map_err(|e| {
            self.line_error(EventError::BadValue {
                key: "line",
                message: e.to_string(),
            })
        })?;
        let event = Event::from_json(&value).map_err(|e| self.line_error(e))?;

        if let Some(last_seq) = self.last_seq {
            if event.seq <= last_seq {
                return Err(self.line_error(EventError::SeqNotIncreasing {
                    seq: event.seq,
                    last_seq,
                }));
            }
        }
        if let Some(last_t_ms) = self.last_t_ms {
            if event.t_ms < last_t_ms {
                return Err(self.line_error(EventError::TimeWentBackwards {
                    t_ms: event.t_ms,
                    last_t_ms,
                }));
            }
        }

        self.last_seq = Some(event.seq);
        self.last_t_ms = Some(event.t_ms);
        self.read += 1;
        Ok(Some(event))
    }

    fn line_error(&self, cause: EventError) -> EventError {
        EventError::Line {
            number: self.line_number,
            cause: Box::new(cause),
        }
    }

    /// `seq` of the last event read.
    pub fn last_seq(&self) -> Option<u64> {
        self.last_seq
    }

    /// `t_ms` of the last event read.
    pub fn last_t_ms(&self) -> Option<u64> {
        self.last_t_ms
    }

    /// Number of events read so far.
    pub fn read(&self) -> u64 {
        self.read
    }

    /// Reads every remaining event into a vector.
    pub fn read_all(&mut self) -> Result<Vec<Event>, EventError> {
        let mut events = Vec::new();
        while let Some(event) = self.read_event()? {
            events.push(event);
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nearrtc_core::PathId;

    /// A sink that always fails, for the IO error path.
    struct Failing;

    impl IoWrite for Failing {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("sink failed"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("sink failed"))
        }
    }

    #[test]
    fn schema_version_is_two_and_v1_streams_still_replay() {
        assert_eq!(EVENT_SCHEMA_VERSION, 2);
        // A v1 stream: run_start declares schema_version 1 and no
        // migration event exists. v2 only added a kind, so the v2 reader
        // must accept the stream untouched.
        let v1 = [
            Event::new(1, 0, EventKind::RunStart).with_detail(Json::object(vec![
                ("scenario_id", "M02".into()),
                ("seed", Json::number(4202)),
                ("schema_version", Json::number(1)),
            ])),
            Event::new(2, 250, EventKind::HealthTransition)
                .with_session(1)
                .with_direction(Direction::Send)
                .with_path(PathId(1))
                .with_from_to(PathId(1), PathId(1))
                .with_reason("sample_stale_failed"),
            Event::new(3, 250, EventKind::Decision)
                .with_session(1)
                .with_direction(Direction::Send)
                .with_path(PathId(2))
                .with_traffic_class(TrafficClass::Audio)
                .with_reason("direct_unavailable_relay_fallback"),
            Event::new(4, 500, EventKind::RunEnd),
        ];
        let read_back = read_bytes(&write_bytes(&v1)).unwrap();
        assert_eq!(read_back, v1, "a v1 stream replays unchanged under v2");
    }

    #[test]
    fn kinds_round_trip_through_their_names() {
        assert_eq!(
            EventKind::ALL,
            [
                EventKind::RunStart,
                EventKind::HealthTransition,
                EventKind::Decision,
                EventKind::Migration,
                EventKind::PacketDroppedNoPath,
                EventKind::RunEnd,
            ]
        );
        for kind in EventKind::ALL {
            assert_eq!(EventKind::parse(kind.as_str()), Some(kind));
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert_eq!(EventKind::parse("run_start"), Some(EventKind::RunStart));
        assert_eq!(EventKind::parse("RUN_START"), None);
        assert_eq!(EventKind::parse("packet_drop"), None);
        assert_eq!(EventKind::parse("migration"), Some(EventKind::Migration));
        assert_eq!(EventKind::parse(""), None);
    }

    #[test]
    fn migration_line_carries_old_and_new_path_and_class() {
        let event = Event::new(7, 2_000, EventKind::Migration)
            .with_session(1)
            .with_direction(Direction::Send)
            .with_path(PathId(2))
            .with_traffic_class(TrafficClass::Audio)
            .with_from_to(PathId(1), PathId(2))
            .with_reason("direct_unavailable_relay_fallback");
        assert_eq!(
            event.to_line(),
            concat!(
                r#"{"seq":7,"t_ms":2000,"kind":"migration","session":1,"#,
                r#""direction":"send","path":2,"traffic_class":"audio","#,
                r#""from":1,"to":2,"reason":"direct_unavailable_relay_fallback","detail":null}"#
            )
        );
        assert_eq!(event.validate_usage(), Ok(()));
        assert_eq!(Event::from_json(&event.to_json()).unwrap(), event);
    }

    #[test]
    fn migration_requires_every_its_fields() {
        // Everything except session, in order, so each step reports the
        // one field that is still missing.
        let complete = || {
            Event::new(1, 0, EventKind::Migration)
                .with_session(1)
                .with_direction(Direction::Send)
                .with_path(PathId(2))
                .with_traffic_class(TrafficClass::Bulk)
                .with_from_to(PathId(1), PathId(2))
                .with_reason("direct_unavailable_relay_fallback")
        };
        assert_eq!(complete().validate_usage(), Ok(()));

        let strip = |field: EventField| {
            let mut json = complete().to_json();
            if let Json::Object(pairs) = &mut json {
                pairs.retain(|(k, _)| k != field.as_str());
            }
            Event::from_json(&json).unwrap_err()
        };
        for field in EVENT_FIELDS {
            assert_eq!(
                strip(field),
                EventError::MissingKey {
                    key: field.as_str()
                },
                "migration without `{}` must be rejected",
                field
            );
        }
        // And a migration with a null required field breaks the contract
        // even when the key is present.
        let mut json = complete().to_json();
        if let Json::Object(pairs) = &mut json {
            let slot = pairs.iter_mut().find(|(k, _)| k == "to").unwrap();
            slot.1 = Json::Null;
        }
        assert_eq!(
            Event::from_json(&json),
            Err(EventError::MissingField {
                kind: EventKind::Migration,
                field: EventField::To,
            })
        );
    }

    #[test]
    fn decision_line_has_the_fixed_key_order() {
        let event = Event::new(4, 1_250, EventKind::Decision)
            .with_session(7)
            .with_direction(Direction::Send)
            .with_path(PathId(3))
            .with_traffic_class(TrafficClass::VideoKey)
            .with_reason("healthy_direct_preferred");
        assert_eq!(
            event.to_line(),
            concat!(
                r#"{"seq":4,"t_ms":1250,"kind":"decision","session":7,"#,
                r#""direction":"send","path":3,"traffic_class":"video_key","#,
                r#""from":null,"to":null,"reason":"healthy_direct_preferred","detail":null}"#
            )
        );
    }

    #[test]
    fn run_start_line_uses_nulls_and_a_detail_object() {
        let event = Event::new(0, 0, EventKind::RunStart).with_detail(Json::object(vec![
            ("scenario_id", "M04".into()),
            ("seed", Json::number(42)),
            (
                "schema_version",
                Json::number(u64::from(EVENT_SCHEMA_VERSION)),
            ),
        ]));
        assert_eq!(
            event.to_line(),
            concat!(
                r#"{"seq":0,"t_ms":0,"kind":"run_start","session":null,"#,
                r#""direction":null,"path":null,"traffic_class":null,"#,
                r#""from":null,"to":null,"reason":null,"#,
                r#""detail":{"scenario_id":"M04","seed":42,"schema_version":2}}"#
            )
        );
    }

    #[test]
    fn health_transition_line_covers_from_to_and_reason() {
        let event = Event::new(9, 3_400, EventKind::HealthTransition)
            .with_session(7)
            .with_direction(Direction::Recv)
            .with_path(PathId(2))
            .with_from_to(PathId(0), PathId(2))
            .with_reason("direct_failed_relay_takeover");
        assert_eq!(
            event.to_line(),
            concat!(
                r#"{"seq":9,"t_ms":3400,"kind":"health_transition","session":7,"#,
                r#""direction":"recv","path":2,"traffic_class":null,"#,
                r#""from":0,"to":2,"reason":"direct_failed_relay_takeover","detail":null}"#
            )
        );
        assert_eq!(event.validate_usage(), Ok(()));
    }

    #[test]
    fn direction_names_round_trip() {
        assert_eq!(direction_str(Direction::Send), "send");
        assert_eq!(direction_str(Direction::Recv), "recv");
        assert_eq!(direction_from_str("send"), Some(Direction::Send));
        assert_eq!(direction_from_str("recv"), Some(Direction::Recv));
        assert_eq!(direction_from_str("out"), None);
    }

    #[test]
    fn encoding_is_deterministic() {
        let make = || {
            Event::new(2, 300, EventKind::PacketDroppedNoPath)
                .with_session(1)
                .with_direction(Direction::Send)
                .with_traffic_class(TrafficClass::Bulk)
                .with_reason("no_usable_path")
        };
        assert_eq!(make().to_line(), make().to_line());
        assert_eq!(
            crate::json::parse(&make().to_line()).unwrap(),
            make().to_json()
        );
    }

    #[test]
    fn traffic_class_names_round_trip() {
        for class in [
            TrafficClass::Control,
            TrafficClass::Audio,
            TrafficClass::VideoKey,
            TrafficClass::VideoDelta,
            TrafficClass::Bulk,
        ] {
            assert_eq!(class_from_str(class_str(class)), Some(class));
        }
        assert_eq!(class_str(TrafficClass::VideoDelta), "video_delta");
        assert_eq!(class_from_str("VIDEO_KEY"), None);
    }

    #[test]
    fn writer_enforces_increasing_seq() {
        let mut w = JsonlWriter::new(Vec::new());
        w.write(&Event::new(1, 0, EventKind::RunStart)).unwrap();
        w.write(&Event::new(2, 0, EventKind::RunEnd)).unwrap();
        assert_eq!(
            w.write(&Event::new(2, 1, EventKind::RunEnd)),
            Err(EventError::SeqNotIncreasing {
                seq: 2,
                last_seq: 2
            })
        );
        assert_eq!(
            w.write(&Event::new(1, 1, EventKind::RunEnd)),
            Err(EventError::SeqNotIncreasing {
                seq: 1,
                last_seq: 2
            })
        );
        // A rejected event leaves the writer untouched.
        assert_eq!(w.last_seq(), Some(2));
        assert_eq!(w.written(), 2);
        w.write(&Event::new(3, 1, EventKind::RunEnd)).unwrap();
        assert_eq!(w.last_seq(), Some(3));
    }

    #[test]
    fn writer_enforces_non_decreasing_t_ms() {
        let mut w = JsonlWriter::new(Vec::new());
        w.write(&Event::new(1, 100, EventKind::RunStart)).unwrap();
        w.write(&Event::new(2, 100, EventKind::RunEnd)).unwrap();
        assert_eq!(
            w.write(&Event::new(3, 99, EventKind::RunEnd)),
            Err(EventError::TimeWentBackwards {
                t_ms: 99,
                last_t_ms: 100
            })
        );
        assert_eq!(w.last_t_ms(), Some(100));
    }

    #[test]
    fn writer_emits_bytes_and_flushes() {
        let mut w = JsonlWriter::new(Vec::new());
        w.write(&Event::new(1, 0, EventKind::RunStart)).unwrap();
        w.write(
            &Event::new(2, 5, EventKind::Decision)
                .with_session(3)
                .with_direction(Direction::Recv)
                .with_path(PathId(1))
                .with_traffic_class(TrafficClass::Audio)
                .with_reason("direct_unavailable_relay_fallback"),
        )
        .unwrap();
        w.flush().unwrap();
        let bytes = w.into_inner();
        let text = String::from_utf8(bytes).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(text.ends_with('\n'));
        assert_eq!(
            lines[0],
            r#"{"seq":1,"t_ms":0,"kind":"run_start","session":null,"direction":null,"path":null,"traffic_class":null,"from":null,"to":null,"reason":null,"detail":null}"#
        );
        assert_eq!(
            lines[1],
            r#"{"seq":2,"t_ms":5,"kind":"decision","session":3,"direction":"recv","path":1,"traffic_class":"audio","from":null,"to":null,"reason":"direct_unavailable_relay_fallback","detail":null}"#
        );
    }

    #[test]
    fn identical_streams_produce_identical_bytes() {
        let stream = |mut w: JsonlWriter<Vec<u8>>| {
            w.write(&Event::new(1, 0, EventKind::RunStart)).unwrap();
            w.write(
                &Event::new(2, 10, EventKind::HealthTransition)
                    .with_session(5)
                    .with_direction(Direction::Send)
                    .with_path(PathId(0))
                    .with_from_to(PathId(0), PathId(1))
                    .with_reason("direct_degraded_relay_added"),
            )
            .unwrap();
            w.write(&Event::new(3, 20, EventKind::RunEnd)).unwrap();
            w.into_inner()
        };
        let a = stream(JsonlWriter::new(Vec::new()));
        let b = stream(JsonlWriter::new(Vec::new()));
        assert_eq!(a, b);
    }

    #[test]
    fn missing_required_fields_are_rejected() {
        let cases = [
            (Event::new(1, 0, EventKind::Decision), EventField::Session),
            (
                Event::new(1, 0, EventKind::Decision).with_session(1),
                EventField::Direction,
            ),
            (
                Event::new(1, 0, EventKind::Decision)
                    .with_session(1)
                    .with_direction(Direction::Send),
                EventField::Path,
            ),
            (
                Event::new(1, 0, EventKind::Decision)
                    .with_session(1)
                    .with_direction(Direction::Send)
                    .with_path(PathId(0)),
                EventField::TrafficClass,
            ),
            (
                Event::new(1, 0, EventKind::Decision)
                    .with_session(1)
                    .with_direction(Direction::Send)
                    .with_path(PathId(0))
                    .with_traffic_class(TrafficClass::Control),
                EventField::Reason,
            ),
            (
                Event::new(1, 0, EventKind::PacketDroppedNoPath),
                EventField::Session,
            ),
            (
                Event::new(1, 0, EventKind::HealthTransition)
                    .with_session(1)
                    .with_direction(Direction::Send)
                    .with_path(PathId(1))
                    .with_from_to(PathId(0), PathId(1)),
                EventField::Reason,
            ),
        ];
        for (event, field) in cases {
            assert_eq!(
                event.validate_usage(),
                Err(EventError::MissingField {
                    kind: event.kind,
                    field
                }),
                "{event:?}"
            );
        }
    }

    #[test]
    fn unused_fields_must_stay_null() {
        let cases = [
            (
                Event::new(1, 0, EventKind::RunStart).with_session(1),
                EventField::Session,
            ),
            (
                Event::new(1, 0, EventKind::RunEnd)
                    .with_session(1)
                    .with_direction(Direction::Send)
                    .with_path(PathId(1))
                    .with_traffic_class(TrafficClass::Bulk)
                    .with_from_to(PathId(0), PathId(1))
                    .with_reason("done"),
                EventField::Session,
            ),
            (
                // Decisions select a path; from/to is transition data.
                Event::new(1, 0, EventKind::Decision)
                    .with_session(1)
                    .with_direction(Direction::Send)
                    .with_path(PathId(1))
                    .with_traffic_class(TrafficClass::Bulk)
                    .with_reason("ok")
                    .with_from_to(PathId(0), PathId(1)),
                EventField::From,
            ),
            (
                // A drop means no path existed.
                Event::new(1, 0, EventKind::PacketDroppedNoPath)
                    .with_session(1)
                    .with_direction(Direction::Send)
                    .with_path(PathId(1))
                    .with_traffic_class(TrafficClass::Bulk)
                    .with_reason("no_usable_path"),
                EventField::Path,
            ),
            (
                // Health transitions are class-independent.
                Event::new(1, 0, EventKind::HealthTransition)
                    .with_session(1)
                    .with_direction(Direction::Send)
                    .with_path(PathId(1))
                    .with_traffic_class(TrafficClass::Bulk)
                    .with_from_to(PathId(0), PathId(1))
                    .with_reason("direct_failed_relay_takeover"),
                EventField::TrafficClass,
            ),
        ];
        for (event, field) in cases {
            assert_eq!(
                event.validate_usage(),
                Err(EventError::UnexpectedField {
                    kind: event.kind,
                    field
                }),
                "{event:?}"
            );
            let mut w = JsonlWriter::new(Vec::new());
            assert_eq!(
                w.write(&event),
                Err(EventError::UnexpectedField {
                    kind: event.kind,
                    field
                })
            );
            assert_eq!(w.written(), 0);
        }
    }

    #[test]
    fn contract_holds_for_one_valid_event_of_each_kind() {
        let events = [
            Event::new(1, 0, EventKind::RunStart),
            Event::new(2, 10, EventKind::HealthTransition)
                .with_session(5)
                .with_direction(Direction::Send)
                .with_path(PathId(1))
                .with_from_to(PathId(0), PathId(1))
                .with_reason("direct_failed_relay_takeover"),
            Event::new(3, 20, EventKind::Decision)
                .with_session(5)
                .with_direction(Direction::Send)
                .with_path(PathId(0))
                .with_traffic_class(TrafficClass::Control)
                .with_reason("healthy_direct_preferred"),
            Event::new(4, 30, EventKind::PacketDroppedNoPath)
                .with_session(5)
                .with_direction(Direction::Recv)
                .with_traffic_class(TrafficClass::VideoDelta)
                .with_reason("no_usable_path"),
            Event::new(5, 40, EventKind::RunEnd),
        ];
        for event in &events {
            event.validate_usage().expect("well-formed event");
        }
        let mut w = JsonlWriter::new(Vec::new());
        for event in &events {
            w.write(event).unwrap();
        }
        assert_eq!(w.written(), 5);
        assert_eq!(w.last_seq(), Some(5));
    }

    #[test]
    fn io_failures_surface_as_event_errors() {
        let mut w = JsonlWriter::new(Failing);
        assert_eq!(
            w.write(&Event::new(1, 0, EventKind::RunStart)),
            Err(EventError::Io("sink failed".to_string()))
        );
        // The failed write did not advance the ordering state.
        assert_eq!(w.last_seq(), None);
    }

    /// Writes `events` as JSONL bytes, ready for the reader.
    fn write_bytes(events: &[Event]) -> Vec<u8> {
        let mut w = JsonlWriter::new(Vec::new());
        for event in events {
            w.write(event).unwrap();
        }
        w.into_inner()
    }

    fn read_bytes(bytes: &[u8]) -> Result<Vec<Event>, EventError> {
        JsonlReader::new(bytes).read_all()
    }

    /// Serializes each event on its own, bypassing the writer's ordering
    /// checks, so the reader can be tested against streams it must reject.
    fn raw_bytes(events: &[Event]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for event in events {
            bytes.extend_from_slice(event.to_line().as_bytes());
            bytes.push(b'\n');
        }
        bytes
    }

    fn sample_stream() -> Vec<Event> {
        vec![
            Event::new(1, 0, EventKind::RunStart).with_detail(Json::object(vec![
                ("scenario_id", "M02".into()),
                ("seed", Json::number(4202)),
            ])),
            Event::new(2, 250, EventKind::HealthTransition)
                .with_session(1)
                .with_direction(Direction::Send)
                .with_path(PathId(0))
                .with_from_to(PathId(0), PathId(0))
                .with_reason("sample_stale_failed")
                .with_detail(Json::object(vec![
                    ("from_state", "healthy".into()),
                    ("to_state", "failed".into()),
                ])),
            Event::new(3, 250, EventKind::Decision)
                .with_session(1)
                .with_direction(Direction::Send)
                .with_path(PathId(2))
                .with_traffic_class(TrafficClass::Audio)
                .with_reason("direct_unavailable_relay_fallback"),
            Event::new(4, 500, EventKind::PacketDroppedNoPath)
                .with_session(1)
                .with_direction(Direction::Send)
                .with_traffic_class(TrafficClass::Bulk)
                .with_reason("no_usable_path"),
            Event::new(5, 500, EventKind::RunEnd),
        ]
    }

    #[test]
    fn reader_round_trips_a_whole_stream() {
        let events = sample_stream();
        let read_back = read_bytes(&write_bytes(&events)).unwrap();
        assert_eq!(read_back, events);
        // detail survives as a value the parser can re-read.
        assert_eq!(
            read_back[1].detail.as_ref().unwrap(),
            &Json::object(vec![
                ("from_state", "healthy".into()),
                ("to_state", "failed".into()),
            ])
        );
    }

    #[test]
    fn from_json_accepts_what_to_json_writes() {
        for event in sample_stream() {
            let parsed = Event::from_json(&event.to_json()).unwrap();
            assert_eq!(parsed, event);
            parsed.validate_usage().unwrap();
        }
    }

    #[test]
    fn from_json_reports_unknown_and_missing_keys() {
        let mut json = sample_stream()[2].to_json();
        if let Json::Object(pairs) = &mut json {
            pairs.push(("extra".to_string(), Json::Null));
        }
        assert_eq!(
            Event::from_json(&json),
            Err(EventError::UnknownKey {
                key: "extra".to_string()
            })
        );
        let mut json = sample_stream()[2].to_json();
        if let Json::Object(pairs) = &mut json {
            pairs.retain(|(k, _)| k != "reason");
        }
        assert_eq!(
            Event::from_json(&json),
            Err(EventError::MissingKey { key: "reason" })
        );
        assert_eq!(Event::from_json(&Json::Null), Err(EventError::NotAnObject));
        assert!(EventError::UnknownKey {
            key: "extra".to_string()
        }
        .to_string()
        .contains("`extra`"));
    }

    #[test]
    fn from_json_rejects_wrong_value_shapes() {
        let mutate = |key: &str, value: Json| -> Result<Event, EventError> {
            let mut json = sample_stream()[2].to_json();
            if let Json::Object(pairs) = &mut json {
                let slot = pairs.iter_mut().find(|(k, _)| k == key).unwrap();
                slot.1 = value;
            }
            Event::from_json(&json)
        };
        assert_eq!(
            mutate("kind", Json::Str("nope".to_string())),
            Err(EventError::BadValue {
                key: "kind",
                message: "`nope` is not a known event kind".to_string()
            })
        );
        assert!(mutate("seq", Json::Str("1".to_string()))
            .unwrap_err()
            .to_string()
            .contains("seq"));
        assert!(mutate("t_ms", Json::Bool(true))
            .unwrap_err()
            .to_string()
            .contains("t_ms"));
        assert!(mutate("path", Json::U64(70_000))
            .unwrap_err()
            .to_string()
            .contains("path id"));
        assert_eq!(
            mutate("direction", Json::Str("up".to_string())),
            Err(EventError::BadValue {
                key: "direction",
                message: "`up` is not a known name".to_string()
            })
        );
        assert!(mutate("traffic_class", Json::U32(1))
            .unwrap_err()
            .to_string()
            .contains("traffic_class"));
        assert!(mutate("reason", Json::U32(1))
            .unwrap_err()
            .to_string()
            .contains("reason"));
        // `session: null` parses fine for a kind that does not use the
        // field; the decision kind above requires it, so it is checked
        // by the contract test instead.
        let mut run_start = sample_stream()[0].to_json();
        if let Json::Object(pairs) = &mut run_start {
            let slot = pairs.iter_mut().find(|(k, _)| k == "session").unwrap();
            slot.1 = Json::Null;
        }
        assert!(
            Event::from_json(&run_start).is_ok(),
            "null is a legal session for run_start"
        );
    }

    #[test]
    fn from_json_rejects_events_that_break_the_field_contract() {
        // A decision without `reason`: the object parses but the contract
        // does not hold, so from_json must reject it.
        let mut json = sample_stream()[2].to_json();
        if let Json::Object(pairs) = &mut json {
            pairs.retain(|(k, _)| k != "reason");
        }
        assert_eq!(
            Event::from_json(&json),
            Err(EventError::MissingKey { key: "reason" })
        );
        // A drop that carries a `path`: parses, then fails the contract.
        let mut json = sample_stream()[3].to_json();
        if let Json::Object(pairs) = &mut json {
            let slot = pairs.iter_mut().find(|(k, _)| k == "path").unwrap();
            slot.1 = Json::U32(1);
        }
        assert_eq!(
            Event::from_json(&json),
            Err(EventError::UnexpectedField {
                kind: EventKind::PacketDroppedNoPath,
                field: EventField::Path
            })
        );
    }

    #[test]
    fn reader_enforces_the_same_ordering_as_the_writer() {
        let ok = [
            Event::new(1, 10, EventKind::RunStart),
            Event::new(2, 10, EventKind::RunEnd),
        ];
        assert!(read_bytes(&write_bytes(&ok)).is_ok());

        let dup_seq = [
            Event::new(1, 0, EventKind::RunStart),
            Event::new(1, 0, EventKind::RunEnd),
        ];
        assert!(matches!(
            read_bytes(&raw_bytes(&dup_seq)),
            Err(EventError::Line {
                number: 2,
                cause: _
            })
        ));
        let backwards = [
            Event::new(1, 20, EventKind::RunStart),
            Event::new(2, 19, EventKind::RunEnd),
        ];
        assert!(matches!(
            read_bytes(&raw_bytes(&backwards)),
            Err(EventError::Line {
                number: 2,
                cause: _
            })
        ));
    }

    #[test]
    fn reader_reports_bad_lines_with_line_numbers() {
        let bytes = write_bytes(&sample_stream());
        let mut text = String::from_utf8(bytes).unwrap();
        text.push_str("{\"not\":\"an event\"}\n");
        let err = read_bytes(text.as_bytes()).unwrap_err();
        assert_eq!(
            err,
            EventError::Line {
                number: 6,
                cause: Box::new(EventError::UnknownKey {
                    key: "not".to_string()
                })
            }
        );
        assert!(err.to_string().starts_with("line 6: "));
    }

    #[test]
    fn reader_rejects_blank_lines_and_bad_json() {
        let err = read_bytes(b"\n").unwrap_err();
        assert_eq!(
            err,
            EventError::Line {
                number: 1,
                cause: Box::new(EventError::NotAnObject)
            }
        );
        let err = read_bytes(b"{\n").unwrap_err();
        assert!(err.to_string().contains("line 1:"));
        match err {
            EventError::Line { number: 1, cause } => {
                assert!(matches!(*cause, EventError::BadValue { .. }));
            }
            other => panic!("expected a line 1 error, got {other:?}"),
        }
    }

    #[test]
    fn reader_reports_state_and_counts() {
        let bytes = write_bytes(&sample_stream());
        let mut reader = JsonlReader::new(bytes.as_slice());
        assert_eq!(reader.read(), 0);
        assert_eq!(reader.last_seq(), None);
        let first = reader.read_event().unwrap().unwrap();
        assert_eq!(first.kind, EventKind::RunStart);
        assert_eq!(reader.read(), 1);
        assert_eq!(reader.last_seq(), Some(1));
        let rest = reader.read_all().unwrap();
        assert_eq!(rest.len(), 4);
        assert_eq!(reader.read(), 5);
        assert_eq!(reader.last_seq(), Some(5));
        assert_eq!(reader.last_t_ms(), Some(500));
        // At end of input, read_event returns None.
        assert_eq!(reader.read_event(), Ok(None));
    }
}
