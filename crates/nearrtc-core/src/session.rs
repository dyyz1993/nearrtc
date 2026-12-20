//! Per-session path sets.
//!
//! A session holds independent [`Direction::Send`] and [`Direction::Recv`]
//! path sets. Each set has at most one Direct path and at most
//! [`MAX_RELAY_PATHS`] relays, and every path id is unique within its set.
//! Ids may repeat across directions: the same underlying path is often
//! measured separately in each direction.

use core::fmt;

use crate::{PathId, PathKind, PathMetrics};

/// Maximum number of Relay paths a session may hold, per direction.
pub const MAX_RELAY_PATHS: usize = 10;

/// Traffic direction of a path set within a session.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Direction {
    Send,
    Recv,
}

impl Direction {
    /// All directions in stable order.
    pub const ALL: [Direction; 2] = [Direction::Send, Direction::Recv];

    /// The opposite direction.
    pub const fn other(self) -> Direction {
        match self {
            Direction::Send => Direction::Recv,
            Direction::Recv => Direction::Send,
        }
    }
}

/// Identifier of a session.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SessionId(pub u64);

/// Errors returned when building a [`SessionPaths`] path set.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelError {
    /// More than [`MAX_RELAY_PATHS`] relays were supplied.
    TooManyRelays {
        /// The number of relays that were supplied.
        count: usize,
    },
    /// The same path id appears more than once within one direction set.
    DuplicatePathId(PathId),
    /// A path's kind does not match its slot: a Direct-kind path was found
    /// among the relays, or a Relay-kind path was passed as the direct path.
    DirectInRelays,
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelError::TooManyRelays { count } => {
                write!(f, "too many relay paths: {count} > {MAX_RELAY_PATHS}")
            }
            ModelError::DuplicatePathId(id) => write!(f, "duplicate path id {}", id.0),
            ModelError::DirectInRelays => {
                write!(f, "path kind does not match its slot (direct vs relay)")
            }
        }
    }
}

impl std::error::Error for ModelError {}

/// The path sets of one session: an independent Send set and Recv set.
///
/// Within each set the Direct path (if any) comes first, followed by the
/// relays in the order they were supplied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionPaths {
    // Send set first, then Recv set; `send_len` is the boundary.
    paths: Vec<PathMetrics>,
    send_len: usize,
}

impl SessionPaths {
    /// Builds a session whose Send set holds `direct` (optional) and
    /// `relays`; the Recv set starts empty until [`SessionPaths::set_paths`]
    /// fills it.
    pub fn new(
        direct: Option<PathMetrics>,
        relays: Vec<PathMetrics>,
    ) -> Result<SessionPaths, ModelError> {
        validate(&direct, &relays)?;
        let send_len = relays.len() + usize::from(direct.is_some());
        let mut paths = Vec::with_capacity(send_len);
        paths.extend(direct);
        paths.extend(relays);
        Ok(SessionPaths { paths, send_len })
    }

    /// Replaces one direction's path set, validating it on its own.
    pub fn set_paths(
        &mut self,
        direction: Direction,
        direct: Option<PathMetrics>,
        relays: Vec<PathMetrics>,
    ) -> Result<(), ModelError> {
        validate(&direct, &relays)?;
        let set_len = relays.len() + usize::from(direct.is_some());
        let (start, end) = match direction {
            Direction::Send => (0, self.send_len),
            Direction::Recv => (self.send_len, self.paths.len()),
        };
        self.paths
            .splice(start..end, direct.into_iter().chain(relays));
        if direction == Direction::Send {
            self.send_len = set_len;
        }
        Ok(())
    }

    /// All paths of the session: the Send set first, then the Recv set.
    pub fn paths(&self) -> &[PathMetrics] {
        &self.paths
    }

    /// The paths of one direction's set.
    pub fn paths_for(&self, direction: Direction) -> &[PathMetrics] {
        match direction {
            Direction::Send => &self.paths[..self.send_len],
            Direction::Recv => &self.paths[self.send_len..],
        }
    }

    /// Number of paths in one direction's set.
    pub fn len_for(&self, direction: Direction) -> usize {
        self.paths_for(direction).len()
    }

    /// Whether one direction's set holds no paths.
    pub fn is_empty_for(&self, direction: Direction) -> bool {
        self.len_for(direction) == 0
    }
}

/// Validates one direction's path set: relay count, kind/slot agreement and
/// unique path ids.
fn validate(direct: &Option<PathMetrics>, relays: &[PathMetrics]) -> Result<(), ModelError> {
    if relays.len() > MAX_RELAY_PATHS {
        return Err(ModelError::TooManyRelays {
            count: relays.len(),
        });
    }
    if let Some(d) = direct {
        if d.kind != PathKind::Direct {
            return Err(ModelError::DirectInRelays);
        }
    }
    for r in relays {
        if r.kind != PathKind::Relay {
            return Err(ModelError::DirectInRelays);
        }
    }

    let mut seen: Vec<PathId> = Vec::with_capacity(relays.len() + 1);
    if let Some(d) = direct {
        seen.push(d.id);
    }
    for r in relays {
        if seen.contains(&r.id) {
            return Err(ModelError::DuplicatePathId(r.id));
        }
        seen.push(r.id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A measurement skeleton with every measurement absent (`None`).
    fn metrics(id: u16, kind: PathKind) -> PathMetrics {
        PathMetrics {
            id: PathId(id),
            kind,
            state: crate::PathState::Healthy,
            rtt_p50_ms: None,
            rtt_p95_ms: None,
            jitter_p95_ms: None,
            loss_ppm: None,
            estimated_rate_bps: None,
            send_queue_bytes: 0,
            last_ack_age_ms: None,
            shared_bottleneck_group: None,
            reorder_rate_ppm: None,
            sample_ts_ms: None,
            confidence: None,
        }
    }

    fn direct(id: u16) -> PathMetrics {
        metrics(id, PathKind::Direct)
    }

    fn relay(id: u16) -> PathMetrics {
        metrics(id, PathKind::Relay)
    }

    fn relays(ids: impl IntoIterator<Item = u16>) -> Vec<PathMetrics> {
        ids.into_iter().map(relay).collect()
    }

    #[test]
    fn zero_relays_is_accepted() {
        let s = SessionPaths::new(Some(direct(1)), vec![]).unwrap();
        assert_eq!(s.paths_for(Direction::Send).len(), 1);
        assert_eq!(s.paths().len(), 1);
        assert!(s.is_empty_for(Direction::Recv));
    }

    #[test]
    fn one_relay_is_accepted() {
        let s = SessionPaths::new(Some(direct(1)), relays([2])).unwrap();
        assert_eq!(s.paths_for(Direction::Send).len(), 2);
    }

    #[test]
    fn ten_relays_is_accepted() {
        let s = SessionPaths::new(Some(direct(1)), relays(2..=11)).unwrap();
        assert_eq!(s.paths_for(Direction::Send).len(), 1 + MAX_RELAY_PATHS);
    }

    #[test]
    fn eleven_relays_are_rejected() {
        assert_eq!(
            SessionPaths::new(Some(direct(1)), relays(2..=12)),
            Err(ModelError::TooManyRelays { count: 11 })
        );
    }

    #[test]
    fn duplicate_id_between_direct_and_relay_is_rejected() {
        assert_eq!(
            SessionPaths::new(Some(direct(1)), relays([2, 1])),
            Err(ModelError::DuplicatePathId(PathId(1)))
        );
    }

    #[test]
    fn duplicate_id_between_relays_is_rejected() {
        assert_eq!(
            SessionPaths::new(None, relays([2, 3, 2])),
            Err(ModelError::DuplicatePathId(PathId(2)))
        );
    }

    #[test]
    fn relay_passed_as_direct_is_rejected() {
        assert_eq!(
            SessionPaths::new(Some(relay(1)), relays([2])),
            Err(ModelError::DirectInRelays)
        );
    }

    #[test]
    fn direct_passed_in_relays_is_rejected() {
        assert_eq!(
            SessionPaths::new(Some(direct(1)), vec![direct(2)]),
            Err(ModelError::DirectInRelays)
        );
    }

    #[test]
    fn send_and_recv_sets_are_independent() {
        let mut s = SessionPaths::new(Some(direct(1)), relays([2, 3])).unwrap();
        s.set_paths(Direction::Recv, Some(direct(1)), relays([2]))
            .unwrap();
        assert_eq!(s.paths_for(Direction::Send).len(), 3);
        assert_eq!(s.paths_for(Direction::Recv).len(), 2);
        assert_eq!(s.paths().len(), 5);
        assert_ne!(s.paths_for(Direction::Send), s.paths_for(Direction::Recv));
    }

    #[test]
    fn recv_measurements_can_differ_from_send() {
        let mut send = direct(1);
        send.rtt_p95_ms = Some(40);
        send.loss_ppm = Some(0);
        let mut recv = direct(1);
        recv.rtt_p95_ms = Some(120);
        recv.loss_ppm = Some(5_000);

        let mut s = SessionPaths::new(Some(send), vec![]).unwrap();
        s.set_paths(Direction::Recv, Some(recv), vec![]).unwrap();
        assert_eq!(s.paths_for(Direction::Send)[0].rtt_p95_ms, Some(40));
        assert_eq!(s.paths_for(Direction::Recv)[0].rtt_p95_ms, Some(120));
        assert_eq!(s.paths_for(Direction::Recv)[0].loss_ppm, Some(5_000));
    }

    #[test]
    fn recv_set_is_validated_on_its_own() {
        let mut s = SessionPaths::new(Some(direct(1)), vec![]).unwrap();
        assert_eq!(
            s.set_paths(Direction::Recv, None, relays(1..=11)),
            Err(ModelError::TooManyRelays { count: 11 })
        );
        // The failed write leaves both sets untouched.
        assert_eq!(s.paths().len(), 1);
    }

    #[test]
    fn direction_other_and_all() {
        assert_eq!(Direction::Send.other(), Direction::Recv);
        assert_eq!(Direction::Recv.other(), Direction::Send);
        assert_eq!(Direction::ALL, [Direction::Send, Direction::Recv]);
    }
}
