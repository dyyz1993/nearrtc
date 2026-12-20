//! Structured run events, written as JSON Lines (`events.jsonl`).
//!
//! Every event carries the same eleven keys, always in the same order:
//! `seq, t_ms, kind, session, direction, path, traffic_class, from, to,
//! reason, detail`. Fields a kind does not use are `null`, so lines can
//! be compared byte-for-byte across runs: the encoding is deterministic.
//!
//! [`JsonlWriter`] enforces the invariants that make the stream useful:
//! `seq` strictly increases and `t_ms` never goes backwards, and each
//! [`EventKind`] fills exactly the fields it owns.

use core::fmt;
use std::io::Write as IoWrite;

use nearrtc_core::{Direction, PathId, TrafficClass};

use crate::json::Json;

/// The event schema version this crate writes.
pub const EVENT_SCHEMA_VERSION: u32 = 1;

/// What happened. The event vocabulary of a run.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum EventKind {
    /// First event of a run; no session or path fields are used.
    RunStart,
    /// One path changed health state.
    HealthTransition,
    /// The scheduler picked a path for traffic of one class.
    Decision,
    /// Traffic was dropped because no usable path existed.
    PacketDroppedNoPath,
    /// Last event of a run; no session or path fields are used.
    RunEnd,
}

impl EventKind {
    /// All kinds in schema order.
    pub const ALL: [EventKind; 5] = [
        EventKind::RunStart,
        EventKind::HealthTransition,
        EventKind::Decision,
        EventKind::PacketDroppedNoPath,
        EventKind::RunEnd,
    ];

    /// The `kind` string written to JSONL.
    pub const fn as_str(self) -> &'static str {
        match self {
            EventKind::RunStart => "run_start",
            EventKind::HealthTransition => "health_transition",
            EventKind::Decision => "decision",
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
    /// Path the event concerns (the new path on transitions).
    pub path: Option<PathId>,
    /// Traffic class the event concerns.
    pub traffic_class: Option<TrafficClass>,
    /// Previous path on a [`EventKind::HealthTransition`].
    pub from: Option<PathId>,
    /// Next path on a [`EventKind::HealthTransition`].
    pub to: Option<PathId>,
    /// Machine-readable reason code, e.g. `healthy_direct_preferred`.
    pub reason: Option<String>,
    /// Free-form structured detail; never required.
    pub detail: Option<Json>,
}

/// Why an event could not be written.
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
    fn schema_version_is_one() {
        assert_eq!(EVENT_SCHEMA_VERSION, 1);
    }

    #[test]
    fn kinds_round_trip_through_their_names() {
        assert_eq!(
            EventKind::ALL,
            [
                EventKind::RunStart,
                EventKind::HealthTransition,
                EventKind::Decision,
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
        assert_eq!(EventKind::parse(""), None);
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
                r#""detail":{"scenario_id":"M04","seed":42,"schema_version":1}}"#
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
}
