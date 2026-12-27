//! Relay authorization gate.
//!
//! Sits between relay authentication and the Direct-first policy: only
//! relays whose lease is currently [`RelayAuthState::Authenticated`] may be
//! considered for selection. Unauthenticated, [`RelayAuthState::Rejected`]
//! and [`RelayAuthState::Expired`] relays are never handed to the policy at
//! all, so a healthy-looking relay with dead credentials cannot carry
//! traffic. Direct paths pass untouched — the gate only rules on relays.
//!
//! The gate holds one [`RelayAuth`] lease per [`PathId`]. Selection itself
//! stays in [`DirectFirstPolicy::select`] (whose signature does not change):
//! the gate filters, the policy ranks.

use crate::health::HealthTracker;
use crate::policy::{DirectFirstPolicy, ScheduleDecision};
use nearrtc_core::{
    PathId, PathKind, PathMetrics, RelayAuth, RelayAuthError, RelayAuthState, RelayAuthTransition,
    TrafficClass,
};

/// Per-relay authentication gate over [`DirectFirstPolicy`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelayGate {
    leases: Vec<RelayAuth>,
}

impl Default for RelayGate {
    fn default() -> Self {
        RelayGate::new()
    }
}

impl RelayGate {
    /// A gate with no known relays; every relay is fail-closed
    /// (unauthenticated) until explicitly registered and authenticated.
    pub fn new() -> RelayGate {
        RelayGate { leases: Vec::new() }
    }

    /// The lease of one relay path, if the gate knows it.
    pub fn lease(&self, id: PathId) -> Option<&RelayAuth> {
        self.leases.iter().find(|l| l.id() == id)
    }

    /// Mutable lease of one relay path; registers an unauthenticated lease
    /// on first touch.
    pub fn lease_mut(&mut self, id: PathId) -> &mut RelayAuth {
        if self.lease(id).is_none() {
            self.leases.push(RelayAuth::new(id));
        }
        let idx = self
            .leases
            .iter()
            .position(|l| l.id() == id)
            .expect("just registered");
        &mut self.leases[idx]
    }

    /// Records an accepted time-limited credential for the relay. The lease
    /// stays live until `expires_at_ms`, and only a strictly-future expiry
    /// is accepted.
    pub fn authenticated(
        &mut self,
        id: PathId,
        expires_at_ms: u64,
        now_ms: u64,
    ) -> Result<Option<RelayAuthTransition>, RelayAuthError> {
        self.lease_mut(id).authenticate(expires_at_ms, now_ms)
    }

    /// Records that the relay's credential was refused.
    pub fn rejected(
        &mut self,
        id: PathId,
        now_ms: u64,
    ) -> Result<Option<RelayAuthTransition>, RelayAuthError> {
        self.lease_mut(id).reject(now_ms)
    }

    /// Advances every lease to `now_ms`, expiring authenticated leases at
    /// `now_ms >= expires_at_ms`. Stops at the first lease whose clock would
    /// move backwards; transitions collected before that point stay applied.
    pub fn poll(&mut self, now_ms: u64) -> Result<Vec<RelayAuthTransition>, RelayAuthError> {
        let mut out = Vec::new();
        for lease in &mut self.leases {
            if let Some(t) = lease.poll(now_ms)? {
                out.push(t);
            }
        }
        Ok(out)
    }

    /// Whether the gate lets this path be considered right now. Direct
    /// paths always pass; a Relay path passes only with a registered lease
    /// that is authenticated and not past its expiry (checked against
    /// `now_ms` directly, so an unticked stale lease is excluded too).
    pub fn admit(&self, metrics: &PathMetrics, now_ms: u64) -> bool {
        match metrics.kind {
            PathKind::Direct => true,
            PathKind::Relay => self.lease(metrics.id).is_some_and(|l| l.is_live(now_ms)),
        }
    }

    /// The gate's view of a relay's authentication state; an unknown relay
    /// is [`RelayAuthState::Unauthenticated`].
    pub fn state_of(&self, id: PathId) -> RelayAuthState {
        self.lease(id)
            .map(|l| l.state())
            .unwrap_or(RelayAuthState::Unauthenticated)
    }

    /// Whether the named relay would be admitted at `now_ms`: known,
    /// authenticated and not past its expiry.
    pub fn is_live_relay(&self, id: PathId, now_ms: u64) -> bool {
        self.lease(id).is_some_and(|l| l.is_live(now_ms))
    }

    /// Direct-first selection over the gated path set. Relays that the gate
    /// does not admit are removed before ranking, so they can never be
    /// selected and never influence tie-breaking of admitted paths.
    pub fn select(
        &self,
        paths: &[PathMetrics],
        traffic: TrafficClass,
        health: &HealthTracker,
        now_ms: u64,
    ) -> Option<ScheduleDecision> {
        let admitted: Vec<PathMetrics> = paths
            .iter()
            .filter(|p| self.admit(p, now_ms))
            .cloned()
            .collect();
        DirectFirstPolicy.select(&admitted, traffic, health, now_ms)
    }
}

#[cfg(test)]
mod tests {
    use crate::health::{HealthConfig, HealthTracker};
    use crate::ReasonCode;
    use nearrtc_core::{PathState, TrafficClass};

    use super::*;

    fn p(id: u16, kind: PathKind, state: PathState, rtt: u32) -> PathMetrics {
        PathMetrics {
            id: PathId(id),
            kind,
            state,
            rtt_p50_ms: Some(rtt),
            rtt_p95_ms: Some(rtt + 5),
            jitter_p95_ms: Some(2),
            loss_ppm: Some(0),
            reorder_rate_ppm: None,
            estimated_rate_bps: Some(10_000_000),
            send_queue_bytes: 0,
            last_ack_age_ms: Some(10),
            shared_bottleneck_group: None,
            sample_ts_ms: Some(0),
            confidence: None,
        }
    }

    fn fresh_tracker() -> HealthTracker {
        HealthTracker::new(HealthConfig::default())
    }

    fn authenticated_gate(id: u16, expires_at_ms: u64, now_ms: u64) -> RelayGate {
        let mut gate = RelayGate::new();
        gate.authenticated(PathId(id), expires_at_ms, now_ms)
            .expect("future expiry");
        gate
    }

    #[test]
    fn unauthenticated_relay_is_never_selected() {
        let gate = RelayGate::new();
        assert_eq!(gate.state_of(PathId(2)), RelayAuthState::Unauthenticated);

        // Even a lone fast healthy relay is unusable without credentials.
        let lone = [p(2, PathKind::Relay, PathState::Healthy, 1)];
        for class in [
            TrafficClass::Control,
            TrafficClass::Audio,
            TrafficClass::VideoKey,
            TrafficClass::VideoDelta,
            TrafficClass::Bulk,
        ] {
            assert!(
                gate.select(&lone, class, &fresh_tracker(), 0).is_none(),
                "unauthenticated relay must not be selected for {class:?}"
            );
        }

        // And it must not shadow a slower direct path.
        let with_direct = [
            p(1, PathKind::Direct, PathState::Healthy, 200),
            p(2, PathKind::Relay, PathState::Healthy, 1),
        ];
        for class in [
            TrafficClass::Control,
            TrafficClass::Audio,
            TrafficClass::VideoKey,
            TrafficClass::VideoDelta,
            TrafficClass::Bulk,
        ] {
            let d = gate
                .select(&with_direct, class, &fresh_tracker(), 0)
                .expect("direct path survives");
            assert_eq!(d.primary, PathId(1));
            assert_eq!(d.reason, ReasonCode::HealthyDirectPreferred);
        }
    }

    #[test]
    fn rejected_relay_is_never_selected() {
        let mut gate = RelayGate::new();
        gate.rejected(PathId(2), 0).expect("reject");
        assert_eq!(gate.state_of(PathId(2)), RelayAuthState::Rejected);

        let paths = [
            p(1, PathKind::Direct, PathState::Failed, 20),
            p(2, PathKind::Relay, PathState::Healthy, 5),
        ];
        for class in [
            TrafficClass::Control,
            TrafficClass::Audio,
            TrafficClass::VideoKey,
            TrafficClass::VideoDelta,
            TrafficClass::Bulk,
        ] {
            assert!(
                gate.select(&paths, class, &fresh_tracker(), 0).is_none(),
                "rejected relay must not carry {class:?}"
            );
        }
    }

    #[test]
    fn expired_relay_is_never_selected() {
        let mut gate = authenticated_gate(2, 1_000, 0);
        let transitions = gate.poll(1_000).expect("clock advances");
        assert_eq!(transitions.len(), 1);
        assert_eq!(transitions[0].to, RelayAuthState::Expired);
        assert_eq!(gate.state_of(PathId(2)), RelayAuthState::Expired);

        let paths = [
            p(1, PathKind::Direct, PathState::Failed, 20),
            p(2, PathKind::Relay, PathState::Healthy, 5),
        ];
        assert!(gate
            .select(&paths, TrafficClass::Control, &fresh_tracker(), 1_000)
            .is_none());
    }

    #[test]
    fn stale_authenticated_lease_is_excluded_even_without_polling() {
        // Authenticated at t=0 with expiry 1_000; nobody ever called poll.
        let gate = authenticated_gate(2, 1_000, 0);
        let paths = [
            p(1, PathKind::Direct, PathState::Failed, 20),
            p(2, PathKind::Relay, PathState::Healthy, 5),
        ];
        assert!(gate.is_live_relay(PathId(2), 999));
        assert!(gate
            .select(&paths, TrafficClass::Audio, &fresh_tracker(), 999)
            .is_some());
        assert!(!gate.is_live_relay(PathId(2), 1_000));
        assert!(gate
            .select(&paths, TrafficClass::Audio, &fresh_tracker(), 1_000)
            .is_none());
        assert_eq!(gate.state_of(PathId(2)), RelayAuthState::Authenticated);
    }

    #[test]
    fn authenticated_healthy_relay_is_selected_when_direct_unavailable() {
        let gate = authenticated_gate(2, 1_000, 0);
        let paths = [
            p(1, PathKind::Direct, PathState::Failed, 20),
            p(2, PathKind::Relay, PathState::Healthy, 80),
        ];
        let d = gate
            .select(&paths, TrafficClass::Control, &fresh_tracker(), 100)
            .expect("authenticated relay must carry traffic");
        assert_eq!(d.primary, PathId(2));
        assert_eq!(d.reason, ReasonCode::DirectUnavailableRelayFallback);
    }

    #[test]
    fn gate_preserves_direct_first_ranking() {
        let gate = authenticated_gate(2, 1_000, 0);
        let paths = [
            p(1, PathKind::Direct, PathState::Healthy, 40),
            p(2, PathKind::Relay, PathState::Healthy, 5),
        ];
        let d = gate
            .select(&paths, TrafficClass::Control, &fresh_tracker(), 0)
            .expect("both paths usable");
        assert_eq!(d.primary, PathId(1), "healthy direct still wins");
        assert_eq!(d.reason, ReasonCode::HealthyDirectPreferred);

        // Identical to the ungated policy on the admitted set.
        let ungated = DirectFirstPolicy
            .select(&paths, TrafficClass::Control, &fresh_tracker(), 0)
            .expect("policy picks direct");
        assert_eq!(d, ungated);
    }

    #[test]
    fn unknown_relay_kind_is_fail_closed() {
        let gate = RelayGate::new();
        let paths = [p(9, PathKind::Relay, PathState::Healthy, 1)];
        assert!(!gate.admit(&paths[0], 0));
        assert!(gate
            .select(&paths, TrafficClass::Bulk, &fresh_tracker(), 0)
            .is_none());
    }

    #[test]
    fn direct_paths_need_no_gate_entry() {
        let gate = RelayGate::new();
        let paths = [p(1, PathKind::Direct, PathState::Healthy, 40)];
        assert!(gate.admit(&paths[0], 0));
        let d = gate
            .select(&paths, TrafficClass::Control, &fresh_tracker(), 0)
            .expect("direct path is not gated");
        assert_eq!(d.primary, PathId(1));
    }

    #[test]
    fn health_tracker_rules_still_apply_to_authenticated_relays() {
        let gate = authenticated_gate(2, 10_000, 0);
        // Fresh sample at t=0; by t=6_000 the sample is stale (default
        // stale_after_ms = 5_000) and the tracker must veto the relay even
        // though its lease is still authenticated.
        let mut paths = [p(2, PathKind::Relay, PathState::Healthy, 5)];
        paths[0].sample_ts_ms = Some(0);
        let tracker = fresh_tracker();
        assert!(gate
            .select(&paths, TrafficClass::Control, &tracker, 0)
            .is_some());
        assert!(gate
            .select(&paths, TrafficClass::Control, &tracker, 6_000)
            .is_none());
    }

    #[test]
    fn rejection_and_expiry_revoke_a_live_lease_and_reauth_restores_it() {
        let mut gate = authenticated_gate(2, 1_000, 0);
        let paths = [p(2, PathKind::Relay, PathState::Healthy, 5)];
        let tracker = fresh_tracker();

        gate.rejected(PathId(2), 10).expect("reject");
        assert!(gate
            .select(&paths, TrafficClass::Control, &tracker, 10)
            .is_none());

        gate.authenticated(PathId(2), 2_000, 20).expect("re-auth");
        assert!(gate
            .select(&paths, TrafficClass::Control, &tracker, 20)
            .is_some());

        gate.poll(2_000).expect("expire");
        assert!(gate
            .select(&paths, TrafficClass::Control, &tracker, 2_000)
            .is_none());

        gate.authenticated(PathId(2), 5_000, 2_100).expect("renew");
        assert!(gate
            .select(&paths, TrafficClass::Control, &tracker, 2_100)
            .is_some());
    }

    #[test]
    fn expired_credential_is_never_installed_on_the_gate() {
        let mut gate = RelayGate::new();
        assert!(gate.authenticated(PathId(2), 1_000, 1_000).is_err_and(|e| e
            == RelayAuthError::ExpiredCredential {
                expires_at_ms: 1_000,
                now_ms: 1_000
            }));
        assert_eq!(gate.state_of(PathId(2)), RelayAuthState::Unauthenticated);
        let paths = [p(2, PathKind::Relay, PathState::Healthy, 5)];
        assert!(gate
            .select(&paths, TrafficClass::Control, &fresh_tracker(), 1_000)
            .is_none());
    }
}
