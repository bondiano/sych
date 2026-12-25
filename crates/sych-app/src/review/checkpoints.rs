//! The parent checkpoints and prior CI facts a successor or local re-review (`#219`) may reuse.

use std::collections::BTreeMap;

use sych_core::model::{Checkpoint, reusable};
use sych_core::{RunFacts, RunId, Sha256Digest};
use sych_storage::{CHECKPOINT_ROLE, RunHandle, Storage};

/// The parent's checkpoints in this run's partition; unreadable ones only mean fresh calls.
pub(super) async fn parent(
    storage: &Storage,
    run: &RunHandle,
    parent: Option<RunId>,
) -> BTreeMap<Sha256Digest, Checkpoint> {
    let Some(parent) = parent else {
        return BTreeMap::new();
    };
    match storage
        .load_artifacts(&run.partition, parent, CHECKPOINT_ROLE)
        .await
    {
        Ok(found) => reusable(found),
        Err(e) => {
            tracing::warn!(run = %run.id, %parent, error = %e, "parent checkpoints not read");
            BTreeMap::new()
        }
    }
}

/// The parent run's stored `RunFacts` in this run's partition, for strict CI evidence reuse
/// (`#288` + `#219`). Unreadable or missing facts only mean no prior CI evidence is reused.
pub(super) async fn parent_facts(
    storage: &Storage,
    run: &RunHandle,
    parent: Option<RunId>,
) -> Option<RunFacts> {
    let parent = parent?;
    match storage
        .load_artifact::<RunFacts>(&run.partition.tenant_id, parent, "facts")
        .await
    {
        Ok(facts) => Some(facts),
        Err(e) => {
            tracing::debug!(run = %run.id, %parent, error = %e, "parent facts not read for CI reuse");
            None
        }
    }
}
