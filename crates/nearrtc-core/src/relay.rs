//! Relay lease state machine.
//!
//! Tracks the authentication lifecycle of one relay allocation as time
//! passes. Every mutation takes an explicit `now_ms` — the crate never
//! reads a wall clock — so the machine is deterministic and testable.
//!
//! States:
//!
//! * [`RelayAuthState::Unauthenticated`] — no accepted credential yet.
//! * [`RelayAuthState::Authenticated`] — the server accepted a
//!   time-limited credential; the lease is live until `expires_at_ms`.
//! * [`RelayAuthState::Rejected`] — the server refused the credential
//!   (401 challenge loop, 438 stale nonce, 403 forbidden). A later
//!   successful [`RelayAuth::authenticate`] re-establishes the lease.
//! * [`RelayAuthState::Expired`] — an [`RelayAuthState::Authenticated`]
//!   lease reached `now_ms >= expires_at_ms`.
//!
//! The machine validates state only. Credential material is produced
//! outside this workspace (the TURN REST API secret lives in the lab
//! tooling; the HMAC lives in coturn, the browser and the openssl CLI),
//! so `crates/` carries no crypto at all.

use core::fmt;

use crate::PathId;

/// Authentication state of one relay lease.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RelayAuthState {
    Unauthenticated,
    Authenticated,
    Rejected,
    Expired,
}

impl RelayAuthState {
    /// Stable snake_case identifier, safe to emit in logs and artifacts.
    pub fn as_str(self) -> &'static str {
        match self {
            RelayAuthState::Unauthenticated => "unauthenticated",
            RelayAuthState::Authenticated => "authenticated",
            RelayAuthState::Rejected => "rejected",
            RelayAuthState::Expired => "expired",
        }
    }
}

/// What caused a [`RelayAuthTransition`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RelayAuthEvent {
    /// [`RelayAuth::authenticate`] with a credential the server accepted.
    CredentialAccepted,
    /// [`RelayAuth::reject`] after the server refused the credential.
    CredentialRejected,
    /// [`RelayAuth::poll`] observed `now_ms >= expires_at_ms`.
    LeaseExpired,
}

impl RelayAuthEvent {
    /// Stable snake_case identifier, safe to emit in logs and artifacts.
    pub fn as_str(self) -> &'static str {
        match self {
            RelayAuthEvent::CredentialAccepted => "credential_accepted",
            RelayAuthEvent::CredentialRejected => "credential_rejected",
            RelayAuthEvent::LeaseExpired => "lease_expired",
        }
    }
}

/// One authentication state change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RelayAuthTransition {
    pub from: RelayAuthState,
    pub to: RelayAuthState,
    pub at_ms: u64,
    pub event: RelayAuthEvent,
}

/// Errors returned by the relay lease state machine. All of them leave the
/// machine's state untouched.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelayAuthError {
    /// The credential's expiry is not in the future at `now_ms`, so no
    /// authenticated lease could exist.
    ExpiredCredential { expires_at_ms: u64, now_ms: u64 },
    /// `now_ms` moved backwards; the injected clock must not regress.
    ClockWentBackwards { now_ms: u64, last_seen_ms: u64 },
}

impl fmt::Display for RelayAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RelayAuthError::ExpiredCredential {
                expires_at_ms,
                now_ms,
            } => write!(
                f,
                "credential expired at {expires_at_ms} is not valid at {now_ms}"
            ),
            RelayAuthError::ClockWentBackwards {
                now_ms,
                last_seen_ms,
            } => {
                write!(f, "clock moved backwards: {now_ms} < {last_seen_ms}")
            }
        }
    }
}

impl std::error::Error for RelayAuthError {}

/// Authentication lifecycle of one relay path, driven by an injected clock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RelayAuth {
    id: PathId,
    state: RelayAuthState,
    expires_at_ms: Option<u64>,
    last_now_ms: u64,
}

impl RelayAuth {
    /// A lease that never authenticated yet.
    pub fn new(id: PathId) -> RelayAuth {
        RelayAuth {
            id,
            state: RelayAuthState::Unauthenticated,
            expires_at_ms: None,
            last_now_ms: 0,
        }
    }

    /// The relay path this lease belongs to.
    pub fn id(&self) -> PathId {
        self.id
    }

    /// Current authentication state.
    pub fn state(&self) -> RelayAuthState {
        self.state
    }

    /// Expiry of the current authenticated lease, if one exists.
    pub fn expires_at_ms(&self) -> Option<u64> {
        self.expires_at_ms
    }

    /// Whether the relay may carry traffic at `now_ms` without mutating the
    /// machine: authenticated, and the injected clock is still before the
    /// lease expiry. An [`RelayAuthState::Authenticated`] lease whose expiry
    /// has passed reports `false` here even before [`RelayAuth::poll`] runs.
    pub fn is_live(&self, now_ms: u64) -> bool {
        self.state == RelayAuthState::Authenticated
            && self.expires_at_ms.is_some_and(|exp| now_ms < exp)
    }

    /// Records an authenticated allocation with a time-limited credential.
    /// `expires_at_ms` must be strictly in the future at `now_ms`; any state
    /// may re-authenticate (a rejection or expiry only rules out the old
    /// credential, not the relay itself).
    ///
    /// Returns the transition, or `None` when an already-lease was renewed
    /// to exactly the same expiry.
    pub fn authenticate(
        &mut self,
        expires_at_ms: u64,
        now_ms: u64,
    ) -> Result<Option<RelayAuthTransition>, RelayAuthError> {
        self.check_clock(now_ms)?;
        if expires_at_ms <= now_ms {
            return Err(RelayAuthError::ExpiredCredential {
                expires_at_ms,
                now_ms,
            });
        }
        self.last_now_ms = now_ms;
        let renewed_same = self.state == RelayAuthState::Authenticated
            && self.expires_at_ms == Some(expires_at_ms);
        let from = self.state;
        self.state = RelayAuthState::Authenticated;
        self.expires_at_ms = Some(expires_at_ms);
        if renewed_same {
            Ok(None)
        } else {
            Ok(Some(RelayAuthTransition {
                from,
                to: RelayAuthState::Authenticated,
                at_ms: now_ms,
                event: RelayAuthEvent::CredentialAccepted,
            }))
        }
    }

    /// Records that the server refused the credential. Valid from any state;
    /// a rejected lease stays rejected until a later
    /// [`RelayAuth::authenticate`] succeeds.
    pub fn reject(&mut self, now_ms: u64) -> Result<Option<RelayAuthTransition>, RelayAuthError> {
        self.check_clock(now_ms)?;
        self.last_now_ms = now_ms;
        if self.state == RelayAuthState::Rejected {
            return Ok(None);
        }
        let from = self.state;
        self.state = RelayAuthState::Rejected;
        self.expires_at_ms = None;
        Ok(Some(RelayAuthTransition {
            from,
            to: RelayAuthState::Rejected,
            at_ms: now_ms,
            event: RelayAuthEvent::CredentialRejected,
        }))
    }

    /// Advances the injected clock. An [`RelayAuthState::Authenticated`]
    /// lease becomes [`RelayAuthState::Expired`] exactly at
    /// `now_ms >= expires_at_ms`.
    pub fn poll(&mut self, now_ms: u64) -> Result<Option<RelayAuthTransition>, RelayAuthError> {
        self.check_clock(now_ms)?;
        self.last_now_ms = now_ms;
        if self.state == RelayAuthState::Authenticated
            && self.expires_at_ms.is_some_and(|exp| now_ms >= exp)
        {
            let from = self.state;
            self.state = RelayAuthState::Expired;
            self.expires_at_ms = None;
            return Ok(Some(RelayAuthTransition {
                from,
                to: RelayAuthState::Expired,
                at_ms: now_ms,
                event: RelayAuthEvent::LeaseExpired,
            }));
        }
        Ok(None)
    }

    fn check_clock(&self, now_ms: u64) -> Result<(), RelayAuthError> {
        if now_ms < self.last_now_ms {
            return Err(RelayAuthError::ClockWentBackwards {
                now_ms,
                last_seen_ms: self.last_now_ms,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease() -> RelayAuth {
        RelayAuth::new(PathId(7))
    }

    #[test]
    fn starts_unauthenticated_and_unusable() {
        let l = lease();
        assert_eq!(l.state(), RelayAuthState::Unauthenticated);
        assert_eq!(l.expires_at_ms(), None);
        assert!(!l.is_live(0));
        assert!(!l.is_live(u64::MAX));
    }

    #[test]
    fn authenticate_then_live_until_expiry() {
        let mut l = lease();
        let t = l.authenticate(1_000, 100).expect("future expiry");
        assert_eq!(
            t,
            Some(RelayAuthTransition {
                from: RelayAuthState::Unauthenticated,
                to: RelayAuthState::Authenticated,
                at_ms: 100,
                event: RelayAuthEvent::CredentialAccepted,
            })
        );
        assert_eq!(l.state(), RelayAuthState::Authenticated);
        assert_eq!(l.expires_at_ms(), Some(1_000));
        assert!(l.is_live(100));
        assert!(l.is_live(999));
        assert!(!l.is_live(1_000), "expires at is inclusive");
        assert!(!l.is_live(1_500));
    }

    #[test]
    fn already_expired_credential_is_rejected_and_state_kept() {
        let mut l = lease();
        assert_eq!(
            l.authenticate(1_000, 1_000),
            Err(RelayAuthError::ExpiredCredential {
                expires_at_ms: 1_000,
                now_ms: 1_000
            })
        );
        assert_eq!(l.state(), RelayAuthState::Unauthenticated);
        assert_eq!(l.expires_at_ms(), None);
    }

    #[test]
    fn authenticated_becomes_expired_exactly_at_expires_at() {
        let mut l = lease();
        l.authenticate(1_000, 0).unwrap();
        assert!(l.poll(999).unwrap().is_none(), "not yet at expiry");
        assert_eq!(l.state(), RelayAuthState::Authenticated);
        let t = l
            .poll(1_000)
            .expect("expiry boundary must transition")
            .expect("poll yields a transition at the expiry");
        assert_eq!(t.from, RelayAuthState::Authenticated);
        assert_eq!(t.to, RelayAuthState::Expired);
        assert_eq!(t.event, RelayAuthEvent::LeaseExpired);
        assert_eq!(t.at_ms, 1_000);
        assert_eq!(l.state(), RelayAuthState::Expired);
        assert_eq!(l.expires_at_ms(), None);
        assert!(!l.is_live(1_000));
        // Expired is stable: further polls change nothing.
        assert!(l.poll(1_001).unwrap().is_none());
        assert_eq!(l.state(), RelayAuthState::Expired);
    }

    #[test]
    fn rejection_moves_any_state_to_rejected() {
        let mut l = lease();
        let t = l.reject(5).unwrap().expect("unauthenticated -> rejected");
        assert_eq!(t.from, RelayAuthState::Unauthenticated);
        assert_eq!(t.event, RelayAuthEvent::CredentialRejected);
        assert_eq!(l.state(), RelayAuthState::Rejected);
        assert!(l.reject(10).unwrap().is_none(), "rejected is stable");
        assert_eq!(l.state(), RelayAuthState::Rejected);

        l.authenticate(500, 20).unwrap();
        let t = l.reject(30).unwrap().expect("authenticated -> rejected");
        assert_eq!(t.from, RelayAuthState::Authenticated);
        assert_eq!(l.state(), RelayAuthState::Rejected);
        assert_eq!(l.expires_at_ms(), None);
        assert!(!l.is_live(31));
    }

    #[test]
    fn rejected_and_expired_relays_can_reauthenticate() {
        let mut l = lease();
        l.reject(0).unwrap();
        l.authenticate(100, 10).unwrap();
        assert!(l.is_live(10));

        l.poll(100).unwrap();
        assert_eq!(l.state(), RelayAuthState::Expired);
        l.authenticate(200, 150).unwrap();
        assert_eq!(l.state(), RelayAuthState::Authenticated);
        assert_eq!(l.expires_at_ms(), Some(200));
        assert!(l.is_live(150));
    }

    #[test]
    fn renewal_updates_expiry_and_reports_change_once() {
        let mut l = lease();
        l.authenticate(100, 0).unwrap();
        let t = l.authenticate(200, 50).unwrap().expect("renewal");
        assert_eq!(t.from, RelayAuthState::Authenticated);
        assert_eq!(t.event, RelayAuthEvent::CredentialAccepted);
        assert_eq!(l.expires_at_ms(), Some(200));
        assert!(l.authenticate(200, 60).unwrap().is_none(), "same expiry");
        assert_eq!(l.expires_at_ms(), Some(200));
    }

    #[test]
    fn clock_may_not_go_backwards() {
        let mut l = lease();
        l.authenticate(1_000, 500).unwrap();
        assert_eq!(
            l.poll(499),
            Err(RelayAuthError::ClockWentBackwards {
                now_ms: 499,
                last_seen_ms: 500
            })
        );
        assert_eq!(
            l.authenticate(2_000, 100),
            Err(RelayAuthError::ClockWentBackwards {
                now_ms: 100,
                last_seen_ms: 500
            })
        );
        assert_eq!(
            l.reject(0),
            Err(RelayAuthError::ClockWentBackwards {
                now_ms: 0,
                last_seen_ms: 500
            })
        );
        // Every failed call left the machine untouched.
        assert_eq!(l.state(), RelayAuthState::Authenticated);
        assert_eq!(l.expires_at_ms(), Some(1_000));
        assert!(l.is_live(500));
    }

    #[test]
    fn state_and_event_strings_are_snake_case_and_distinct() {
        let states = [
            RelayAuthState::Unauthenticated,
            RelayAuthState::Authenticated,
            RelayAuthState::Rejected,
            RelayAuthState::Expired,
        ];
        for s in states {
            assert!(s
                .as_str()
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_'));
        }
        let mut names: Vec<&str> = states.iter().map(|s| s.as_str()).collect();
        names.sort_unstable();
        let unique = names.len();
        names.dedup();
        assert_eq!(names.len(), unique);

        let events = [
            RelayAuthEvent::CredentialAccepted,
            RelayAuthEvent::CredentialRejected,
            RelayAuthEvent::LeaseExpired,
        ];
        for e in events {
            assert!(e
                .as_str()
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_'));
            assert!(!e.as_str().starts_with('_') && !e.as_str().ends_with('_'));
        }
        let mut names: Vec<&str> = events.iter().map(|e| e.as_str()).collect();
        names.sort_unstable();
        let unique = names.len();
        names.dedup();
        assert_eq!(names.len(), unique);
    }
}
