//! Shared-bottleneck capacity accounting.
//!
//! Paths that share a bottleneck link ([`PathMetrics::shared_bottleneck_group`])
//! cannot be summed: the group's capacity is the MAX of its member estimates,
//! never the sum, because the members compete for one link. A session's total
//! is the sum over groups (grouped paths contributing their max, ungrouped
//! paths counting alone). Ten relays at 8 Mbps behind one shared bottleneck
//! yield 8 Mbps, and a 35 Mbps Direct plus those ten still yields only
//! 43 Mbps.
//!
//! A missing [`PathMetrics::estimated_rate_bps`] is unknown, not zero: a
//! group takes the max over its known members, an all-unknown group has no
//! capacity ([`BottleneckGroup::capacity_bps`] is `None`) and
//! [`BottleneckReport::incomplete`] flags that the total may under-count.
//!
//! Only usable paths are accounted ([`HealthTracker::usable`]), so failed,
//! probing, draining, stale and disabled paths contribute nothing. Output is
//! deterministic and independent of input order: paths are sorted by
//! (group, [`PathId`]) and grouped by equal-key runs, with no `HashMap`
//! anywhere on the output path. Send and Recv sets are accounted
//! independently via [`SessionPaths::paths_for`].

use crate::health::HealthTracker;
use nearrtc_core::{Direction, PathId, PathMetrics, SessionPaths};

/// Capacity of one shared-bottleneck group, or of one ungrouped path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BottleneckGroup {
    /// The shared-bottleneck group id. `None` marks an ungrouped usable path
    /// that was accounted on its own (its capacity is its own estimate).
    pub group: Option<u16>,
    /// Usable member path ids, sorted ascending; exactly one id for an
    /// ungrouped entry.
    pub paths: Vec<PathId>,
    /// The group's capacity: the MAX of its members' known
    /// [`PathMetrics::estimated_rate_bps`], never the sum. `None` when no
    /// member reports a known estimate.
    pub capacity_bps: Option<u64>,
}

/// Capacity accounting for one path set (one session direction).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BottleneckReport {
    /// One entry per shared-bottleneck group plus one per ungrouped usable
    /// path, sorted by (group, path id) with ungrouped (`None`) entries
    /// first.
    pub groups: Vec<BottleneckGroup>,
    /// Sum of the group capacities, or `None` when any group's capacity is
    /// unknown. Grouped paths contribute their max, not their sum.
    pub total_bps: Option<u64>,
    /// True when at least one usable path has no known rate estimate, so the
    /// total may under-count. Set even when the group still has a capacity
    /// from its known members.
    pub incomplete: bool,
}

/// Accounts usable paths for shared bottlenecks and returns the capacity
/// report.
///
/// Paths are filtered through [`HealthTracker::usable`], so failed, probing,
/// draining, stale and disabled paths contribute nothing. The result is
/// identical for any permutation of `paths`.
pub fn bottleneck_report(
    paths: &[PathMetrics],
    health: &HealthTracker,
    now_ms: u64,
) -> BottleneckReport {
    let mut usable: Vec<&PathMetrics> = paths.iter().filter(|p| health.usable(p, now_ms)).collect();
    // Fixed sort: (group, path id). Grouping by equal-key runs afterwards
    // keeps the report independent of the input order; `None` (ungrouped)
    // sorts before every group id.
    usable.sort_by_key(|p| (p.shared_bottleneck_group, p.id.0));

    let mut groups: Vec<BottleneckGroup> = Vec::new();
    let mut incomplete = false;
    let mut i = 0;
    while i < usable.len() {
        let group = usable[i].shared_bottleneck_group;
        let run_end = match group {
            // All members of a group are contiguous after the sort and share
            // one entry.
            Some(_) => {
                usable[i..]
                    .iter()
                    .take_while(|p| p.shared_bottleneck_group == group)
                    .count()
                    + i
            }
            // Ungrouped paths are accounted one by one.
            None => i + 1,
        };
        let members = &usable[i..run_end];
        let mut known: Option<u64> = None;
        for p in members {
            match p.estimated_rate_bps {
                Some(rate) => known = Some(known.map_or(rate, |m| m.max(rate))),
                // Unknown is not zero: skip it and flag the total.
                None => incomplete = true,
            }
        }
        groups.push(BottleneckGroup {
            group,
            paths: members.iter().map(|p| p.id).collect(),
            capacity_bps: known,
        });
        i = run_end;
    }

    let mut total = Some(0u64);
    for g in &groups {
        total = match g.capacity_bps {
            Some(c) => total.map(|t| t.saturating_add(c)),
            None => None,
        };
    }
    BottleneckReport {
        groups,
        total_bps: total,
        incomplete,
    }
}

/// Accounts one direction's path set of a session, independently of the other
/// direction. Ids may repeat across directions; each set is judged on its own
/// measurements via [`SessionPaths::paths_for`].
pub fn session_bottleneck_report(
    session: &SessionPaths,
    direction: Direction,
    health: &HealthTracker,
    now_ms: u64,
) -> BottleneckReport {
    bottleneck_report(session.paths_for(direction), health, now_ms)
}

#[cfg(test)]
mod tests {
    use crate::health::{HealthConfig, HealthTracker};
    use nearrtc_core::{Direction, PathKind, PathState};

    use super::*;

    /// A fresh, usable-by-default measurement skeleton.
    fn metrics(id: u16, kind: PathKind, state: PathState, rate: Option<u64>) -> PathMetrics {
        PathMetrics {
            id: PathId(id),
            kind,
            state,
            rtt_p50_ms: Some(20),
            rtt_p95_ms: Some(40),
            jitter_p95_ms: Some(2),
            loss_ppm: Some(0),
            reorder_rate_ppm: None,
            estimated_rate_bps: rate,
            send_queue_bytes: 0,
            last_ack_age_ms: Some(10),
            shared_bottleneck_group: None,
            sample_ts_ms: Some(100),
            confidence: None,
        }
    }

    fn tracker() -> HealthTracker {
        HealthTracker::new(HealthConfig::default())
    }

    fn group_of<'a>(report: &'a BottleneckReport, group: Option<u16>) -> &'a BottleneckGroup {
        report
            .groups
            .iter()
            .find(|g| g.group == group)
            .expect("group entry must exist")
    }

    #[test]
    fn shared_bottleneck_test_does_not_naively_sum_estimates() {
        // relay-10-like numbers: Direct 1 at 8 Mbps; relay 2 at 8 Mbps;
        // relays 3 and 4 share bottleneck group 1 and both estimate 6 Mbps;
        // relay 5 is degraded at 2 Mbps; relays 6 and 7 failed/draining;
        // relays 8..11 at 8 Mbps, ungrouped.
        let mut paths = vec![
            metrics(1, PathKind::Direct, PathState::Healthy, Some(8_000_000)),
            metrics(2, PathKind::Relay, PathState::Healthy, Some(8_000_000)),
            metrics(3, PathKind::Relay, PathState::Healthy, Some(6_000_000)),
            metrics(4, PathKind::Relay, PathState::Healthy, Some(6_000_000)),
            metrics(5, PathKind::Relay, PathState::Degraded, Some(2_000_000)),
            metrics(6, PathKind::Relay, PathState::Failed, Some(500_000)),
            metrics(7, PathKind::Relay, PathState::Draining, Some(3_000_000)),
            metrics(8, PathKind::Relay, PathState::Healthy, Some(8_000_000)),
            metrics(9, PathKind::Relay, PathState::Healthy, Some(8_000_000)),
            metrics(10, PathKind::Relay, PathState::Healthy, Some(8_000_000)),
            metrics(11, PathKind::Relay, PathState::Healthy, Some(8_000_000)),
        ];
        paths[2].shared_bottleneck_group = Some(1);
        paths[3].shared_bottleneck_group = Some(1);

        let report = bottleneck_report(&paths, &tracker(), 100);
        assert!(!report.incomplete);
        let g1 = group_of(&report, Some(1));
        assert_eq!(g1.paths, vec![PathId(3), PathId(4)]);
        assert_eq!(
            g1.capacity_bps,
            Some(6_000_000),
            "group 1 takes the max of its members: 6, not 12"
        );
        // Ungrouped: 8 + 8 + 2 + 8 + 8 + 8 + 8 = 50; with group 1 at 6 the
        // total is 56 Mbps. A naive sum of all estimates would give 62.
        assert_eq!(report.total_bps, Some(56_000_000));
        assert_ne!(report.total_bps, Some(62_000_000));
    }

    #[test]
    fn direct_plus_grouped_relays_takes_group_max_not_sum() {
        // Direct at 35 Mbps plus ten relays in one group at 8 Mbps: 43,
        // not 115.
        let mut paths = vec![metrics(
            1,
            PathKind::Direct,
            PathState::Healthy,
            Some(35_000_000),
        )];
        for id in 2..=11u16 {
            let mut p = metrics(id, PathKind::Relay, PathState::Healthy, Some(8_000_000));
            p.shared_bottleneck_group = Some(1);
            paths.push(p);
        }
        let report = bottleneck_report(&paths, &tracker(), 100);
        assert_eq!(report.groups.len(), 2);
        assert_eq!(group_of(&report, Some(1)).capacity_bps, Some(8_000_000));
        assert_eq!(group_of(&report, None).paths, vec![PathId(1)]);
        assert_eq!(report.total_bps, Some(43_000_000));
    }

    #[test]
    fn missing_estimate_is_unknown_not_zero() {
        // A mixed group keeps the max of its known members and flags the
        // total as incomplete.
        let mut paths = vec![
            metrics(1, PathKind::Relay, PathState::Healthy, Some(4_000_000)),
            metrics(2, PathKind::Relay, PathState::Healthy, None),
        ];
        paths[0].shared_bottleneck_group = Some(1);
        paths[1].shared_bottleneck_group = Some(1);
        let report = bottleneck_report(&paths, &tracker(), 100);
        let g = group_of(&report, Some(1));
        assert_eq!(g.paths, vec![PathId(1), PathId(2)]);
        assert_eq!(g.capacity_bps, Some(4_000_000));
        assert_eq!(report.total_bps, Some(4_000_000));
        assert!(report.incomplete);

        // An all-unknown group has no capacity and no total.
        let mut paths = vec![
            metrics(1, PathKind::Relay, PathState::Healthy, None),
            metrics(2, PathKind::Relay, PathState::Healthy, None),
        ];
        paths[0].shared_bottleneck_group = Some(1);
        paths[1].shared_bottleneck_group = Some(1);
        let report = bottleneck_report(&paths, &tracker(), 100);
        assert_eq!(group_of(&report, Some(1)).capacity_bps, None);
        assert_eq!(report.total_bps, None);
        assert!(report.incomplete);
    }

    #[test]
    fn unusable_paths_contribute_nothing() {
        let mut paths = vec![
            metrics(1, PathKind::Direct, PathState::Healthy, Some(10_000_000)),
            metrics(2, PathKind::Relay, PathState::Failed, Some(9_000_000)),
            metrics(3, PathKind::Relay, PathState::Probing, Some(9_000_000)),
            metrics(4, PathKind::Relay, PathState::Draining, Some(9_000_000)),
            metrics(5, PathKind::Relay, PathState::Healthy, Some(9_000_000)),
            metrics(6, PathKind::Relay, PathState::Healthy, Some(9_000_000)),
        ];
        // Path 5's freshest sample is exactly at the staleness bound.
        paths[4].sample_ts_ms = Some(0);
        let mut health = tracker();
        health.register(PathId(6), PathKind::Relay);
        health.set_disabled(PathId(6), true);

        let report = bottleneck_report(&paths, &health, 5_000);
        assert_eq!(report.groups.len(), 1, "only the usable path remains");
        assert_eq!(report.groups[0].paths, vec![PathId(1)]);
        assert_eq!(report.total_bps, Some(10_000_000));
        assert!(!report.incomplete);
    }

    #[test]
    fn report_is_order_independent_and_sorted() {
        let mut paths = vec![
            metrics(1, PathKind::Direct, PathState::Healthy, Some(35_000_000)),
            metrics(3, PathKind::Relay, PathState::Healthy, Some(6_000_000)),
            metrics(4, PathKind::Relay, PathState::Healthy, Some(6_000_000)),
            metrics(5, PathKind::Relay, PathState::Healthy, Some(8_000_000)),
        ];
        paths[1].shared_bottleneck_group = Some(1);
        paths[2].shared_bottleneck_group = Some(1);
        paths[3].shared_bottleneck_group = Some(2);

        let reversed: Vec<PathMetrics> = paths.iter().rev().cloned().collect();
        assert_eq!(
            bottleneck_report(&paths, &tracker(), 100),
            bottleneck_report(&reversed, &tracker(), 100),
            "input order must not change the report"
        );

        let report = bottleneck_report(&paths, &tracker(), 100);
        let keys: Vec<(Option<u16>, u16)> = report
            .groups
            .iter()
            .flat_map(|g| g.paths.iter().map(move |id| (g.group, id.0)))
            .collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted, "entries and members must be sorted");
        assert_eq!(report.total_bps, Some(49_000_000));
    }

    #[test]
    fn send_and_recv_sets_are_accounted_independently() {
        let mut r3 = metrics(3, PathKind::Relay, PathState::Healthy, Some(6_000_000));
        r3.shared_bottleneck_group = Some(1);
        let mut r4 = metrics(4, PathKind::Relay, PathState::Healthy, Some(6_000_000));
        r4.shared_bottleneck_group = Some(1);
        let send_direct = metrics(1, PathKind::Direct, PathState::Healthy, Some(35_000_000));
        let mut session = SessionPaths::new(Some(send_direct), vec![r3, r4]).unwrap();

        let mut recv3 = metrics(3, PathKind::Relay, PathState::Healthy, Some(4_000_000));
        recv3.shared_bottleneck_group = Some(1);
        let mut recv4 = metrics(4, PathKind::Relay, PathState::Healthy, Some(4_000_000));
        recv4.shared_bottleneck_group = Some(1);
        session
            .set_paths(Direction::Recv, None, vec![recv3, recv4])
            .unwrap();

        let health = tracker();
        let send = session_bottleneck_report(&session, Direction::Send, &health, 100);
        assert_eq!(send.total_bps, Some(41_000_000), "35 + max(6, 6)");
        let recv = session_bottleneck_report(&session, Direction::Recv, &health, 100);
        assert_eq!(recv.total_bps, Some(4_000_000), "recv measurements rule");
        assert_ne!(send, recv);
    }

    #[test]
    fn empty_path_set_reports_zero_without_unknowns() {
        let report = bottleneck_report(&[], &tracker(), 0);
        assert!(report.groups.is_empty());
        assert_eq!(report.total_bps, Some(0));
        assert!(!report.incomplete);
    }
}
