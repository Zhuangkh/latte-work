//! Server-side timeout policy resolution with per-connection task-local scoping.
//!
//! Each daemon captures its immutable `HOST_BASE_POLICY` once from `TimeoutPolicy::from_env()`.
//! Every incoming connection starts from that host baseline: standard handshakes (omitting
//! `timeout_profile`) stay on `host_base_policy()` so a prior high-latency client never
//! inflates server timeouts for subsequent standard connections. When a client advertises a
//! `TimeoutProfile`, that connection runs inside `timeouts::scope(...)` with its negotiated
//! policy, while the daemon-wide background policy (used by async turn snapshots outside an
//! RPC scope) conservatively retains `max_with` so slow-disk hosts keep longer snapshot caps.
use continue_protocol::{TimeoutPolicy, TimeoutProfile};
use std::{
    future::Future,
    sync::{OnceLock, RwLock},
};

static HOST_BASE_POLICY: OnceLock<TimeoutPolicy> = OnceLock::new();
static DAEMON_POLICY: OnceLock<RwLock<TimeoutPolicy>> = OnceLock::new();

tokio::task_local! {
    static REQUEST_POLICY: TimeoutPolicy;
}

/// Immutable startup policy derived from the host environment (`TimeoutPolicy::from_env()`).
/// Used to initialize new connections and standard handshakes that omit `timeout_profile`.
pub fn host_base_policy() -> TimeoutPolicy {
    *HOST_BASE_POLICY.get_or_init(TimeoutPolicy::from_env)
}

fn daemon_lock() -> &'static RwLock<TimeoutPolicy> {
    DAEMON_POLICY.get_or_init(|| RwLock::new(host_base_policy()))
}

/// Active daemon-wide background policy (used by async actors/snapshots outside an RPC scope).
pub fn daemon_policy() -> TimeoutPolicy {
    *daemon_lock().read().unwrap_or_else(|e| e.into_inner())
}

/// Negotiate a per-connection policy during `Request::Hello`.
///
/// - When `profile` is `Some(p)`, compute the connection policy for `p` (still honoring local
///   env overrides) and conservatively elevate the daemon background snapshot baseline via
///   `max_with`.
/// - When `profile` is `None` (standard/legacy client), reset this connection to
///   `host_base_policy()` so a previously connected high-latency client never causes timeout
///   inversion on subsequent standard connections.
pub fn negotiate_connection_policy(profile: Option<TimeoutProfile>) -> TimeoutPolicy {
    match profile {
        Some(profile) => {
            let conn_policy = TimeoutPolicy::from_env_with_profile(Some(profile));
            let mut guard = daemon_lock().write().unwrap_or_else(|e| e.into_inner());
            *guard = guard.max_with(conn_policy);
            conn_policy
        }
        None => host_base_policy(),
    }
}

/// Effective policy for the current async task (request-scoped when inside an RPC,
/// falling back to the daemon background baseline for background actors and tests).
pub fn current() -> TimeoutPolicy {
    REQUEST_POLICY
        .try_with(|p| *p)
        .unwrap_or_else(|_| daemon_policy())
}

/// Execute `fut` with a request-scoped `TimeoutPolicy`.
pub async fn scope<F: Future>(policy: TimeoutPolicy, fut: F) -> F::Output {
    REQUEST_POLICY.scope(policy, fut).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scope_overrides_current_without_mutating_sibling_tasks() {
        let slow = TimeoutPolicy::for_profile(TimeoutProfile::SlowDisk);
        let high = TimeoutPolicy::for_profile(TimeoutProfile::HighLatency);
        let (a, b) = tokio::join!(
            scope(slow, async {
                tokio::task::yield_now().await;
                current()
            }),
            scope(high, async {
                tokio::task::yield_now().await;
                current()
            }),
        );
        assert_eq!(a, slow);
        assert_eq!(b, high);
    }

    #[test]
    fn standard_connection_after_high_latency_uses_host_base_while_background_keeps_max() {
        let base = host_base_policy();
        let high = negotiate_connection_policy(Some(TimeoutProfile::HighLatency));
        assert!(high.server_heavy > base.server_heavy);
        assert!(daemon_policy().snapshot_max >= high.snapshot_max);

        // A subsequent standard client omits `timeout_profile` (`None`) and must get the
        // host base policy, never inheriting the prior high-latency client's server timeouts.
        let standard = negotiate_connection_policy(None);
        assert_eq!(standard, base);
        assert!(standard.server_heavy < standard.client_heavy);
    }
}
