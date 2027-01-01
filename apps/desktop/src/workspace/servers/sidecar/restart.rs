//! Engine restart bookkeeping shared between the sidecar manager and the Egress router.
//!
//! Every bundled-engine restart gets a monotonic generation. The Egress router waits for its
//! generation to be published before it knows the fresh process is serving requests, so an
//! automatic rotation never arms `continue` against the old engine's loaded free-tier state.

#![forbid(unsafe_code)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::version_notice::RestartError;

/// Runs inside the restart worker after the old engine stopped and before the fresh one starts.
pub(crate) type RestartHook = Box<dyn FnOnce() -> Result<(), String> + Send + 'static>;

/// One in-flight restart attempt carried from `restart_bundled` into its connect worker.
pub(super) struct RestartRequest {
    pub(super) generation: u64,
    pub(super) hook: Option<RestartHook>,
}

/// Observable lifecycle of the most recent engine restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RestartStatus {
    Idle,
    Pending { generation: u64 },
    Published { generation: u64 },
    Failed { generation: u64, error: RestartError },
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
static STATUS: Mutex<RestartStatus> = Mutex::new(RestartStatus::Idle);

fn lock() -> std::sync::MutexGuard<'static, RestartStatus> {
    STATUS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Starts tracking a new restart attempt; supersedes any pending or finished one.
pub(super) fn begin(hook: Option<RestartHook>) -> RestartRequest {
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::AcqRel);
    *lock() = RestartStatus::Pending { generation };
    RestartRequest { generation, hook }
}

/// Marks `generation` published when it is still the pending restart.
pub(super) fn publish(generation: Option<u64>) -> bool {
    let Some(generation) = generation else { return false };
    let mut status = lock();
    if matches!(*status, RestartStatus::Pending { generation: current } if current == generation) {
        *status = RestartStatus::Published { generation };
        return true;
    }
    false
}

/// Marks `generation` failed when it is still the pending restart.
pub(super) fn fail(generation: Option<u64>, error: RestartError) -> bool {
    let Some(generation) = generation else { return false };
    let mut status = lock();
    if matches!(*status, RestartStatus::Pending { generation: current } if current == generation) {
        *status = RestartStatus::Failed { generation, error };
        return true;
    }
    false
}

/// Current restart lifecycle snapshot.
pub(crate) fn status() -> RestartStatus {
    lock().clone()
}

/// Clears any pending or finished restart (local server disabled).
pub(super) fn reset() -> bool {
    let mut status = lock();
    if matches!(*status, RestartStatus::Idle) {
        return false;
    }
    *status = RestartStatus::Idle;
    true
}
