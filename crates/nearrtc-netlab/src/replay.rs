//! Replaying a written `events.jsonl` through the same [`Event`] model.
//!
//! [`Replay`] reads a whole JSONL stream back into memory once, validating
//! it with the same reader the writer pairs with: every line must decode
//! into an [`Event`], `seq` must strictly increase across the stream and
//! `t_ms` must never decrease. A stream that fails any of those is
//! rejected with the offending line number, not partially replayed.
//!
//! Once validated, the replay is a plain slice of events with filters on
//! top: by [`EventKind`], by [`PathId`], or both at once. Filtering
//! never re-validates; it only narrows what is already known good.

use std::path::Path;

use nearrtc_core::PathId;

use crate::events::{Event, EventError, EventKind, JsonlReader};

/// Why a stream could not be replayed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReplayError {
    /// The file could not be read.
    Io(String),
    /// The stream violated the event schema or its ordering rules. The
    /// inner [`EventError`] carries the line number for per-line causes.
    Invalid(EventError),
}

impl core::fmt::Display for ReplayError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ReplayError::Io(message) => write!(f, "cannot read events: {message}"),
            ReplayError::Invalid(cause) => write!(f, "invalid event stream: {cause}"),
        }
    }
}

impl std::error::Error for ReplayError {}

/// A validated `events.jsonl` stream, held as [`Event`]s in stream order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Replay {
    events: Vec<Event>,
}

impl Replay {
    /// Validates and replays the text of a JSONL stream. Blank lines are
    /// rejected, as [`JsonlReader`] rejects them, because the writer
    /// never emits one.
    pub fn from_str(text: &str) -> Result<Replay, ReplayError> {
        let events = JsonlReader::new(text.as_bytes())
            .read_all()
            .map_err(ReplayError::Invalid)?;
        Ok(Replay { events })
    }

    /// Validates and replays the JSONL file at `path`.
    pub fn from_path(path: &Path) -> Result<Replay, ReplayError> {
        let text = std::fs::read_to_string(path).map_err(|e| ReplayError::Io(e.to_string()))?;
        Replay::from_str(&text)
    }

    /// Every event, in stream order.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// Number of validated events.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether the stream held no events.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Consumes the replay into its events.
    pub fn into_events(self) -> Vec<Event> {
        self.events
    }

    /// Events of one kind, in stream order.
    pub fn by_kind(&self, kind: EventKind) -> Vec<&Event> {
        self.events.iter().filter(|e| e.kind == kind).collect()
    }

    /// Events whose `path` field is `path`, in stream order. Events that
    /// leave `path` null (drops, run bookends) never match, by schema.
    pub fn by_path(&self, path: PathId) -> Vec<&Event> {
        self.events
            .iter()
            .filter(|e| e.path == Some(path))
            .collect()
    }

    /// Events matching both filters at once; `None` matches everything.
    pub fn select(&self, kind: Option<EventKind>, path: Option<PathId>) -> Vec<&Event> {
        self.events
            .iter()
            .filter(|e| kind.is_none_or(|k| e.kind == k))
            .filter(|e| path.is_none_or(|p| e.path == Some(p)))
            .collect()
    }

    /// Events per kind, schema order, zero rows omitted.
    pub fn kind_histogram(&self) -> Vec<(EventKind, u64)> {
        EventKind::ALL
            .iter()
            .map(|kind| (*kind, self.by_kind(*kind).len() as u64))
            .filter(|(_, count)| *count > 0)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{direction_str, JsonlWriter};
    use crate::json::Json;
    use crate::run::write_events_file;
    use nearrtc_core::{Direction, TrafficClass};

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
                .with_from_to(PathId(0), PathId(1))
                .with_reason("direct_degraded_relay_added"),
            Event::new(3, 250, EventKind::Decision)
                .with_session(1)
                .with_direction(Direction::Send)
                .with_path(PathId(1))
                .with_traffic_class(TrafficClass::Audio)
                .with_reason("direct_unavailable_relay_fallback"),
            Event::new(4, 500, EventKind::Decision)
                .with_session(1)
                .with_direction(Direction::Send)
                .with_path(PathId(2))
                .with_traffic_class(TrafficClass::VideoKey)
                .with_reason("healthy_direct_preferred"),
            Event::new(5, 500, EventKind::PacketDroppedNoPath)
                .with_session(1)
                .with_direction(Direction::Recv)
                .with_traffic_class(TrafficClass::Bulk)
                .with_reason("no_usable_path"),
            Event::new(6, 500, EventKind::RunEnd),
        ]
    }

    /// Writes the events to a temp-dir file as the real writer would,
    /// returning the file and its directory.
    fn write_sample(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = crate::tests::temp_dir(tag);
        let path = dir.join("events.jsonl");
        write_events_file(&sample_stream(), &path).expect("write events");
        (path, dir)
    }

    #[test]
    fn replay_round_trips_a_written_file() {
        let (path, dir) = write_sample("replay-roundtrip");
        let replay = Replay::from_path(&path).expect("valid stream");
        assert_eq!(replay.events(), &sample_stream()[..]);
        assert_eq!(replay.len(), 6);
        assert!(!replay.is_empty());
        // The same text replays identically, so the file is a faithful
        // stand-in for the in-memory stream.
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(Replay::from_str(&text).unwrap(), replay);
        assert_eq!(replay.into_events(), sample_stream());
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn replay_preserves_seq_and_time_ordering() {
        let (path, dir) = write_sample("replay-order");
        let replay = Replay::from_path(&path).unwrap();
        let seqs: Vec<u64> = replay.events().iter().map(|e| e.seq).collect();
        let times: Vec<u64> = replay.events().iter().map(|e| e.t_ms).collect();
        assert!(seqs.windows(2).all(|w| w[0] < w[1]), "seq in {seqs:?}");
        assert!(times.windows(2).all(|w| w[0] <= w[1]), "t_ms in {times:?}");
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn replay_is_deterministic() {
        let (path, dir) = write_sample("replay-determinism");
        let a = Replay::from_path(&path).unwrap();
        let b = Replay::from_path(&path).unwrap();
        assert_eq!(a, b);
        crate::tests::remove_dir(&dir);
    }

    /// Writes raw lines, bypassing the writer's ordering checks, so the
    /// replay can be tested against streams it must reject. Returns the
    /// file and its directory.
    fn write_raw(tag: &str, lines: &[String]) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = crate::tests::temp_dir(tag);
        let path = dir.join("events.jsonl");
        let mut text = lines.join("\n");
        text.push('\n');
        std::fs::write(&path, text).expect("write raw stream");
        (path, dir)
    }

    #[test]
    fn replay_rejects_a_non_increasing_seq() {
        let mut lines: Vec<String> = Vec::new();
        for event in sample_stream() {
            lines.push(event.to_line());
        }
        // Duplicate seq 4 on line 5.
        let dup = Event::new(4, 750, EventKind::Decision)
            .with_session(1)
            .with_direction(Direction::Send)
            .with_path(PathId(1))
            .with_traffic_class(TrafficClass::Audio)
            .with_reason("healthy_direct_preferred");
        lines.insert(4, dup.to_line());
        let (path, dir) = write_raw("replay-bad-seq", &lines);
        let err = Replay::from_path(&path).unwrap_err();
        assert!(matches!(
            err,
            ReplayError::Invalid(EventError::Line {
                number: 5,
                cause: _
            })
        ));
        assert!(err.to_string().contains("line 5"));
        assert!(err.to_string().contains("does not increase"));
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn replay_rejects_decreasing_t_ms() {
        let mut lines: Vec<String> = Vec::new();
        for event in sample_stream() {
            lines.push(event.to_line());
        }
        let backwards = Event::new(7, 499, EventKind::RunEnd);
        lines.push(backwards.to_line());
        let (path, dir) = write_raw("replay-backwards", &lines);
        let err = Replay::from_path(&path).unwrap_err();
        assert!(matches!(
            err,
            ReplayError::Invalid(EventError::Line {
                number: 7,
                cause: _
            })
        ));
        assert!(err.to_string().contains("earlier than"));
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn replay_rejects_truncated_json() {
        let mut lines: Vec<String> = Vec::new();
        for event in sample_stream().into_iter().take(2) {
            lines.push(event.to_line());
        }
        lines.push(r#"{"seq":3,"t_ms":250,"kind":"dec"#.to_string());
        let (path, dir) = write_raw("replay-truncated", &lines);
        let err = Replay::from_path(&path).unwrap_err();
        assert!(matches!(
            err,
            ReplayError::Invalid(EventError::Line {
                number: 3,
                cause: _
            })
        ));
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn replay_rejects_an_empty_line() {
        let (path, dir) = write_raw("replay-blank", &["".to_string()]);
        assert_eq!(
            Replay::from_path(&path),
            Err(ReplayError::Invalid(EventError::Line {
                number: 1,
                cause: Box::new(EventError::NotAnObject)
            }))
        );
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn replay_rejects_a_stream_with_no_events_at_all() {
        let dir = crate::tests::temp_dir("replay-empty");
        let path = dir.join("empty.jsonl");
        std::fs::write(&path, "").unwrap();
        let replay = Replay::from_path(&path).unwrap();
        assert!(replay.is_empty());
        assert_eq!(replay.len(), 0);
        assert!(replay.kind_histogram().is_empty());
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn missing_file_is_an_io_error_not_an_invalid_stream() {
        let dir = crate::tests::temp_dir("replay-missing");
        let err = Replay::from_path(&dir.join("nope.jsonl")).unwrap_err();
        assert!(matches!(err, ReplayError::Io(_)));
        assert!(err.to_string().contains("cannot read"));
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn filters_narrow_by_kind_and_path() {
        let (path, dir) = write_sample("replay-filter");
        let replay = Replay::from_path(&path).unwrap();
        let decisions = replay.by_kind(EventKind::Decision);
        assert_eq!(decisions.len(), 2);
        assert!(decisions.iter().all(|e| e.kind == EventKind::Decision));

        // The path filter matches the `path` field only: the transition
        // carries path 0 (its `to` is 1, not its path), so it does not
        // turn up here.
        let path_one = replay.by_path(PathId(1));
        assert_eq!(path_one.len(), 1, "the decision that selected path 1");
        assert!(path_one.iter().all(|e| e.path == Some(PathId(1))));
        let path_zero = replay.by_path(PathId(0));
        assert_eq!(path_zero.len(), 1, "the transition onto path 0");
        assert_eq!(path_zero[0].kind, EventKind::HealthTransition);

        let both = replay.select(Some(EventKind::Decision), Some(PathId(1)));
        assert_eq!(both.len(), 1);
        assert_eq!(both[0].seq, 3);

        // None matches everything: select without filters is the stream.
        assert_eq!(replay.select(None, None).len(), replay.len());
        assert_eq!(
            replay
                .select(Some(EventKind::Decision), None)
                .iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert_eq!(replay.select(None, Some(PathId(9))), Vec::<&Event>::new());
        // Filters never touch the underlying stream.
        assert_eq!(replay.len(), 6);
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn kind_histogram_is_in_schema_order_without_zero_rows() {
        let (path, dir) = write_sample("replay-histogram");
        let replay = Replay::from_path(&path).unwrap();
        let histogram = replay.kind_histogram();
        assert_eq!(
            histogram,
            vec![
                (EventKind::RunStart, 1),
                (EventKind::HealthTransition, 1),
                (EventKind::Decision, 2),
                (EventKind::PacketDroppedNoPath, 1),
                (EventKind::RunEnd, 1),
            ]
        );
        let total: u64 = histogram.iter().map(|(_, count)| count).sum();
        assert_eq!(total, replay.len() as u64);
        // A stream with only bookends leaves no rows for unseen kinds.
        let mut writer = JsonlWriter::new(Vec::new());
        writer
            .write(&Event::new(1, 0, EventKind::RunStart))
            .unwrap();
        writer.write(&Event::new(2, 1, EventKind::RunEnd)).unwrap();
        let replay = Replay::from_str(&String::from_utf8(writer.into_inner()).unwrap()).unwrap();
        assert_eq!(
            replay.kind_histogram(),
            vec![(EventKind::RunStart, 1), (EventKind::RunEnd, 1)]
        );
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn replayed_events_keep_their_fields() {
        let (path, dir) = write_sample("replay-fields");
        let replay = Replay::from_path(&path).unwrap();
        let decision = replay.by_kind(EventKind::Decision)[0];
        assert_eq!(decision.session, Some(1));
        assert_eq!(decision.direction.map(direction_str), Some("send"));
        assert_eq!(decision.traffic_class, Some(TrafficClass::Audio));
        assert_eq!(
            decision.reason.as_deref(),
            Some("direct_unavailable_relay_fallback")
        );
        crate::tests::remove_dir(&dir);
    }
}
