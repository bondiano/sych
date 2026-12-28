//! Control-plane [`AssignmentDispatcher`] backed by durable [`sych_storage::Storage`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use sych_adapters::execution::{
    AssignmentDispatcher, DispatchError, DispatchRequest, classify_dispatch_gap,
};
use sych_core::config::RemoteDispatchSettings;
use sych_core::runtime_dispatch::{AssignmentResultEnvelope, AssignmentState, DispatchGapCode};
use sych_core::{AssignmentId, RunId};
use sych_storage::{EnqueueAssignmentOutcome, NewAssignment};
use tokio::runtime::Handle;

use super::super::App;

/// Control-plane metadata binding every dispatched assignment of one review run to its
/// tenant, scope, run, generation, and parent job lease fence.
#[derive(Debug, Clone)]
pub struct DispatchContext {
    pub tenant_id: String,
    pub access_scope: String,
    pub run_id: RunId,
    pub change_id: Option<i64>,
    pub generation: u64,
    pub parent_job_id: Option<i64>,
    pub parent_lease_epoch: i64,
    pub settings: RemoteDispatchSettings,
    pub poll_interval: Duration,
}

/// Enqueues bounded check assignments into `app.storage`, polls until an authorized worker
/// submits validated evidence (or cancellation/timeout occurs), and maps failures to explicit
/// [`DispatchError`] coverage gaps.
pub struct StorageDispatcher {
    app: Arc<App>,
    rt: Handle,
    ctx: DispatchContext,
}

impl StorageDispatcher {
    #[must_use]
    pub fn new(app: Arc<App>, rt: Handle, ctx: DispatchContext) -> Self {
        Self { app, rt, ctx }
    }

    fn enqueue_for_dispatch(
        &self,
        req: &DispatchRequest<'_>,
        deadline: i64,
    ) -> Result<AssignmentId, DispatchError> {
        let now = (self.app.now)();
        let min_hb =
            now.as_second() - i64::from(self.ctx.settings.worker_heartbeat_timeout_seconds);
        let has_worker = self
            .rt
            .block_on(self.app.storage.has_matching_active_worker(
                &self.ctx.tenant_id,
                req.profile_name,
                req.platform,
                min_hb,
            ))
            .map_err(|e| DispatchError::ExecutionFailed(e.to_string()))?;
        if !has_worker {
            return Err(DispatchError::CapacityUnavailable(format!(
                "no active worker available for profile `{}` on platform `{}`",
                req.profile_name, req.platform
            )));
        }

        let enqueued = self
            .rt
            .block_on(self.app.storage.enqueue_assignment(
                &NewAssignment {
                    tenant_id: &self.ctx.tenant_id,
                    access_scope: &self.ctx.access_scope,
                    run_id: self.ctx.run_id,
                    change_id: self.ctx.change_id,
                    generation: self.ctx.generation,
                    parent_job_id: self.ctx.parent_job_id,
                    parent_lease_epoch: self.ctx.parent_lease_epoch,
                    side: req.side,
                    commit_oid: req.commit_oid,
                    scenario_id: req.scenario_id,
                    profile_name: req.profile_name,
                    platform: req.platform,
                    environment_id: &req.environment_id,
                    input_digest: &req.input_digest,
                    seed: req.seed,
                    payload: &req.payload,
                    deadline,
                    max_attempts: self.ctx.settings.max_attempts,
                    max_concurrent_per_tenant: self.ctx.settings.max_concurrent_per_tenant,
                    max_dispatches_per_run: self.ctx.settings.max_dispatches_per_run,
                },
                now,
            ))
            .map_err(|e| DispatchError::ExecutionFailed(e.to_string()))?;

        match enqueued {
            EnqueueAssignmentOutcome::Enqueued(a) => Ok(a.assignment_id),
            EnqueueAssignmentOutcome::TenantQuotaExceeded { active, limit } => {
                Err(DispatchError::CapacityUnavailable(format!(
                    "tenant concurrent assignment quota exhausted ({active}/{limit})"
                )))
            }
            EnqueueAssignmentOutcome::RunQuotaExceeded { dispatched, limit } => {
                Err(DispatchError::CapacityUnavailable(format!(
                    "run assignment dispatch quota exhausted ({dispatched}/{limit})"
                )))
            }
            EnqueueAssignmentOutcome::RunInactiveOrStale => Err(DispatchError::Cancelled(
                "parent run is no longer active or was superseded".into(),
            )),
        }
    }

    fn await_assignment(
        &self,
        assignment_id: AssignmentId,
        deadline: i64,
        cancel: Option<&AtomicBool>,
    ) -> Result<AssignmentResultEnvelope, DispatchError> {
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                let _ = self.rt.block_on(self.app.storage.cancel_assignment(
                    &self.ctx.tenant_id,
                    assignment_id,
                    "cancelled by review run",
                    (self.app.now)(),
                ));
                return Err(DispatchError::Cancelled(
                    "remote check assignment cancelled".into(),
                ));
            }

            let snap = self
                .rt
                .block_on(
                    self.app
                        .storage
                        .get_assignment(&self.ctx.tenant_id, assignment_id),
                )
                .map_err(|e| DispatchError::ExecutionFailed(e.to_string()))?
                .ok_or_else(|| {
                    DispatchError::ExecutionFailed("dispatched assignment disappeared".into())
                })?;

            match snap.assignment.state {
                AssignmentState::Accepted => {
                    return snap.result.ok_or_else(|| {
                        DispatchError::EvidenceRejected(
                            "accepted assignment has no stored result envelope".into(),
                        )
                    });
                }
                AssignmentState::Cancelled => {
                    return Err(DispatchError::Cancelled(
                        snap.assignment
                            .error
                            .unwrap_or_else(|| "assignment cancelled".into()),
                    ));
                }
                AssignmentState::Expired => {
                    return Err(DispatchError::TimedOut(
                        snap.assignment
                            .error
                            .unwrap_or_else(|| "assignment expired".into()),
                    ));
                }
                AssignmentState::Failed => {
                    let detail = snap
                        .assignment
                        .error
                        .unwrap_or_else(|| "worker reported failure".into());
                    return Err(map_failure_detail(detail));
                }
                AssignmentState::Queued | AssignmentState::Claimed => {
                    let current_now = (self.app.now)();
                    if current_now.as_second() > deadline {
                        let _ = self
                            .rt
                            .block_on(self.app.storage.reap_assignments(current_now));
                        return Err(DispatchError::TimedOut(format!(
                            "assignment `{assignment_id}` exceeded deadline {deadline}"
                        )));
                    }

                    thread::sleep(self.ctx.poll_interval);
                }
            }
        }
    }
}

impl AssignmentDispatcher for StorageDispatcher {
    fn dispatch_side(
        &self,
        req: &DispatchRequest<'_>,
    ) -> Result<AssignmentResultEnvelope, DispatchError> {
        let deadline =
            (self.app.now)().as_second() + i64::from(self.ctx.settings.assignment_timeout_seconds);
        let assignment_id = self.enqueue_for_dispatch(req, deadline)?;
        self.await_assignment(assignment_id, deadline, req.cancel)
    }
}

fn map_failure_detail(detail: String) -> DispatchError {
    match classify_dispatch_gap(&detail) {
        Some(DispatchGapCode::EnvironmentSetupFailed) => DispatchError::SetupFailed(detail),
        Some(DispatchGapCode::EnvironmentIncompatible) => {
            DispatchError::IncompatibleEnvironment(detail)
        }
        Some(DispatchGapCode::RemoteCapacityUnavailable) => {
            DispatchError::CapacityUnavailable(detail)
        }
        Some(DispatchGapCode::AssignmentTimedOut) => DispatchError::TimedOut(detail),
        Some(DispatchGapCode::AssignmentCancelled) => DispatchError::Cancelled(detail),
        Some(DispatchGapCode::AssignmentEvidenceRejected) => {
            DispatchError::EvidenceRejected(detail)
        }
        _ => DispatchError::ExecutionFailed(detail),
    }
}
