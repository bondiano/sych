//! The worker half of the server: claim a job, fetch the pinned commits, wait
//! for expected CI until its deadline, freeze the inputs and review under the lease. No SQL
//! transaction is held across git, model or SCM calls.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::json;
use sych_adapters::execution::{DispatchedRunner, DockerRunner, IsolatedRunner};
use sych_adapters::git::{SnapshotError, fetch_commits};
use sych_adapters::github::{self, Secret, TokenScope};
use sych_core::Redactor;
use sych_core::config::{ExpectedCheck, ExpectedReport, RuleException};
use sych_core::glob_match;
use sych_core::schedule::{CI_WAIT_SECONDS, Trigger, retry_at};
use sych_core::scm::ScmErrorKind;
use sych_storage::{ChangeRow, Claim};
use tokio::runtime::Handle;
use tokio::sync::{oneshot, watch};
use tokio::time;

use super::ci::{Collected, Head};
use super::engine::{Conn, Engine};
use super::mirrors;
use super::runtime_workers::{DispatchContext, StorageDispatcher};
use crate::args::Comparison;
use crate::review::{self, Parent, Request};

const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

/// What the PREPARE step found at the target tip's policy.
struct Prepared {
    expected: Vec<ExpectedReport>,
    expected_checks: Vec<ExpectedCheck>,
    wait_seconds: u32,
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Engine {
    fn mirror(&self, connection: &str, repo: &str) -> PathBuf {
        mirrors::path(&self.store.artifacts, connection, repo)
    }

    fn review_request(&self, mirror: PathBuf, full_name: &str, claim: &Claim) -> Request {
        let comparison = Comparison {
            repo: mirror,
            base: claim.inputs.base_sha.clone(),
            head: claim.inputs.head_sha.clone(),
            diff_base: None,
            fork: claim.inputs.fork,
        };
        Request {
            config: Some(self.review.config.clone()),
            semantic: self.review.semantic,
            checks: claim.inputs.targeted.clone(),
            run_mode: self.review.mode,
            deep: matches!(claim.inputs.trigger, Trigger::Manual { deep: true, .. }),
            parent: match &claim.inputs.trigger {
                Trigger::Successor { parent, .. } => parent
                    .parse()
                    .ok()
                    .map_or(Parent::None, |id| Parent::Run(sych_core::RunId(id))),
                _ => Parent::None,
            },
            repository_full_name: Some(full_name.to_owned()),
            target_ref: Some(claim.inputs.base_ref.clone()),
            ..Request::new(comparison, Some(self.review.models.clone()))
        }
    }

    /// Claims and works one job; `false` when nothing was ready.
    pub async fn work_once(&self) -> anyhow::Result<bool> {
        let storage = &self.app.storage;
        let Some(claim) = storage
            .claim(&self.owner, self.lease_seconds, (self.now)())
            .await?
        else {
            return Ok(false);
        };
        tracing::info!(run = %claim.run.id, epoch = claim.fence.epoch, stage = %claim.stage, "job claimed");
        if let Err(e) = self.work(&claim).await {
            let reason = format!("{e:#}");
            tracing::warn!(run = %claim.run.id, error = %reason, "job failed");
            storage
                .fail_claimed(&claim.fence, &claim.run.id, &reason, (self.now)())
                .await?;
            // A failure is published as one where checks are on, never as silence.
            storage
                .enqueue_failure_check(&claim.run, (self.now)().as_second())
                .await?;
        }

        Ok(true)
    }

    /// The whole claim is held: preparation under [`Self::holding`], analysis in
    /// [`Self::analyze`].
    async fn work(&self, claim: &Claim) -> anyhow::Result<()> {
        match self.holding(claim, Box::pin(self.prepare(claim))).await? {
            Some(args) => Box::pin(self.analyze(claim, args)).await,
            None => Ok(()),
        }
    }

    /// Runs `step` while heartbeats keep the lease; `None` when the lease is lost first, since
    /// another worker may already hold the job. Both are polled together: `step` may hold the
    /// store's only connection while a heartbeat waits for it.
    async fn holding<T>(
        &self,
        claim: &Claim,
        step: impl Future<Output = anyhow::Result<Option<T>>>,
    ) -> anyhow::Result<Option<T>> {
        let lost = async {
            loop {
                time::sleep(self.heartbeat).await;
                let now = (self.now)();
                if !self
                    .app
                    .storage
                    .heartbeat(&claim.fence, self.lease_seconds, now)
                    .await?
                {
                    return anyhow::Ok(());
                }
            }
        };
        tokio::select! {
            out = step => out,
            lost = lost => {
                lost?;
                tracing::warn!(run = %claim.run.id, "lease lost; abandoning preparation");
                Ok(None)
            }
        }
    }

    /// Fetches, pins and collects CI; the arguments of the analysis when it is due now.
    async fn prepare(&self, claim: &Claim) -> anyhow::Result<Option<Request>> {
        let storage = &self.app.storage;
        let change = storage.change(claim.change_id).await?;
        let conn = self.conns.get(&change.connection_id).ok_or_else(|| {
            anyhow::anyhow!("connection `{}` is not configured", change.connection_id)
        })?;
        let mirror = self.mirror(&conn.config.id, &change.full_name);
        let token = match self.token(conn, &change, TokenScope::Read).await {
            Ok(token) => token,
            Err(e) => {
                return self
                    .retry_or_fail(claim, e.kind, e.retry_after_seconds, &e.to_string())
                    .await
                    .map(|()| None);
            }
        };
        let url = format!(
            "{}/{}.git",
            conn.config.git_base_url.trim_end_matches('/'),
            change.full_name
        );
        if let Err(e) = fetch(&mirror, url, &token, claim).await? {
            // A fork head may be gone; anything else at the transport is worth a retry.
            return self
                .retry_or_fail(claim, ScmErrorKind::Transient, None, &e.to_string())
                .await
                .map(|()| None);
        }

        if let Err(e) = mirrors::touch(&mirror, (self.now)().as_second()) {
            tracing::warn!(error = %e, "cannot record the mirror's use");
        }

        let args = Box::new(self.review_request(mirror, &change.full_name, claim));
        let (args, pinned) = blocking(move || {
            let pinned = review::pin(&args).and_then(|p| Ok((p.policy()?, Box::new(p))));
            (args, pinned)
        })
        .await?;
        let (policy, pinned) = pinned?;
        let prepared = expected_sources(&pinned);
        let ids: Vec<&str> = prepared
            .expected
            .iter()
            .map(|r| r.id.as_str())
            .chain(prepared.expected_checks.iter().map(|c| c.name.as_str()))
            .collect();
        let now = (self.now)().as_second();
        let deadline = match claim.evidence_deadline {
            Some(deadline) => Some(deadline),
            None if prepared.expected.is_empty() && prepared.expected_checks.is_empty() => None,
            None => Some(now + i64::from(prepared.wait_seconds)),
        };
        let expected = json!({ "expected": ids });
        if let Some(deadline) = deadline {
            // Retries stay possible after the whole CI wait the policy allows.
            storage
                .extend_deadline(
                    &claim.fence,
                    deadline + self.after_evidence_seconds,
                    (self.now)(),
                )
                .await?;
        }

        let current = storage
            .prepare_run(
                &claim.fence,
                &claim.run,
                &pinned.snap.snapshot.id,
                &policy.id,
                pinned.blocks(),
                &expected,
                deadline,
                (self.now)(),
            )
            .await?;
        if !current {
            return Ok(None);
        }

        self.collect_and_freeze(
            claim, &change, conn, &token, *args, &pinned, &prepared, &ids, deadline, now,
        )
        .await
    }

    #[expect(clippy::too_many_arguments, reason = "internal preparation handoff")]
    async fn collect_and_freeze(
        &self,
        claim: &Claim,
        change: &ChangeRow,
        conn: &Conn,
        token: &Secret,
        mut args: Request,
        pinned: &review::Pinned,
        prepared: &Prepared,
        ids: &[&str],
        deadline: Option<i64>,
        now: i64,
    ) -> anyhow::Result<Option<Request>> {
        let storage = &self.app.storage;
        let collected = Head {
            conn,
            repo: &change.full_name,
            sha: &claim.inputs.head_sha,
            token,
            snap: &pinned.snap,
            mirror: &args.comparison.repo,
        }
        .collect_with_checks(&prepared.expected, &prepared.expected_checks)
        .await;
        if let Some(deadline) = deadline.filter(|d| *d > now && collected.pending()) {
            storage
                .release(&claim.fence, deadline, None, (self.now)())
                .await?;
            tracing::info!(run = %claim.run.id, deadline, "waiting for evidence");
            return Ok(None);
        }

        let intent = match conn.gh.pull(&change.full_name, change.number, token).await {
            Ok(pull) => pull.description(),
            Err(err) => {
                if let Some(at) = retry_at(
                    err.kind,
                    claim.attempts,
                    err.retry_after_seconds,
                    0,
                    (self.now)().as_second(),
                    claim.deadline,
                ) {
                    tracing::info!(run = %claim.run.id, at, error = %err, "job retried later");
                    storage
                        .release(&claim.fence, at, Some(&err.to_string()), (self.now)())
                        .await?;
                    return Ok(None);
                }

                tracing::warn!(
                    run = %claim.run.id,
                    change = change.id,
                    error = %err,
                    "cannot read pull request description; using commit messages"
                );
                None
            }
        };
        let sources = frozen_sources(ids, &collected);
        if !storage
            .freeze(&claim.fence, &claim.run.id, &sources, (self.now)())
            .await?
        {
            return Ok(None);
        }

        args.intent = intent;
        args.ci_gaps = collected.gaps.iter().map(ToString::to_string).collect();
        args.ci_imported = collected.facts;
        args.ci_checks = collected.checks;
        args.waivers = self.waivers(change.id, now).await?;
        args.kept_checks = storage
            .active_kept_checks_for_repo(
                &change.partition.tenant_id,
                change.repository_id,
                &change.partition.access_scope,
            )
            .await?;
        args.prior_revision = self
            .prior_revision(&change.partition.tenant_id, change.id)
            .await?;
        Ok(Some(args))
    }

    async fn waivers(&self, change: i64, at: i64) -> anyhow::Result<Vec<(String, RuleException)>> {
        let active = self.app.storage.active_waivers(change, at).await?;
        Ok(active
            .into_iter()
            .map(|w| (w.rule_id, w.exception))
            .collect())
    }

    fn dispatched_runner(&self, claim: &Claim) -> Option<Arc<dyn IsolatedRunner>> {
        let remote = self
            .app
            .execution
            .remote_dispatch
            .as_ref()
            .filter(|r| r.enabled)?;
        let dispatcher = Arc::new(StorageDispatcher::new(
            Arc::clone(&self.app),
            Handle::current(),
            DispatchContext {
                tenant_id: claim.run.partition.tenant_id.clone(),
                access_scope: claim.run.partition.access_scope.clone(),
                run_id: claim.run.id,
                change_id: Some(claim.change_id),
                generation: claim.run.generation,
                parent_job_id: Some(claim.fence.job_id),
                parent_lease_epoch: claim.fence.epoch,
                settings: (**remote).clone(),
                poll_interval: Duration::from_millis(50),
            },
        ));
        let fallback: Option<Arc<dyn IsolatedRunner>> = remote
            .fallback_to_local
            .then(|| Arc::new(DockerRunner) as Arc<dyn IsolatedRunner>);
        Some(Arc::new(DispatchedRunner::new(
            dispatcher,
            self.app.execution.clone(),
            Redactor::builtin().clone(),
            fallback,
        )))
    }

    /// Reviews on a blocking thread while heartbeats keep the lease; a lost lease cancels it.
    async fn analyze(&self, claim: &Claim, mut args: Request) -> anyhow::Result<()> {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        args.cancel_flag = Some(Arc::clone(&cancel_flag));
        if args.isolated_runner.is_none() {
            args.isolated_runner = self.dispatched_runner(claim);
        }

        let _cancel_guard = CancelOnDrop(Arc::clone(&cancel_flag));
        let (store, run) = (self.store.clone(), claim.run.clone());
        let (done_tx, mut done_rx) = oneshot::channel();
        thread::spawn(move || {
            let outcome = review::run_claimed(&args, store, run, cancel_rx).map(drop);
            let _ = done_tx.send(outcome);
        });
        // The analysis stops itself at its deadline; one stuck past it and the slack (a call that
        // never returns) is cancelled and given up, so it cannot hold the job and the worker.
        let until = (self.now)().as_second() + self.after_evidence_seconds;
        let outcome = loop {
            tokio::select! {
                outcome = &mut done_rx => break outcome?,
                () = time::sleep(self.heartbeat) => {
                    let now = (self.now)();
                    if now.as_second() > until {
                        cancel_flag.store(true, Ordering::SeqCst);
                        let _ = cancel_tx.send(true);
                        anyhow::bail!("the analysis outlasted its {} s", self.after_evidence_seconds);
                    }

                    let alive = self.app.storage.heartbeat(&claim.fence, self.lease_seconds, now).await?;
                    if !alive {
                        tracing::warn!(run = %claim.run.id, "lease lost; cancelling analysis");
                        cancel_flag.store(true, Ordering::SeqCst);
                        let _ = cancel_tx.send(true);
                    }
                }
            }
        };
        // `session.save` marks a failed run under its fence once reached; `fail_claimed` covers
        // an earlier failure (such as `pin`, `model_profile` or `derived_facts`) and is a no-op
        // once the run is already terminal or no longer under this fence.
        if let Err(e) = outcome {
            let reason = format!("{e:#}");
            tracing::warn!(run = %claim.run.id, error = %reason, "analysis ended without a result");
            self.app
                .storage
                .fail_claimed(&claim.fence, &claim.run.id, &reason, (self.now)())
                .await?;
            self.app
                .storage
                .enqueue_failure_check(&claim.run, (self.now)().as_second())
                .await?;
        }

        Ok(())
    }

    async fn retry_or_fail(
        &self,
        claim: &Claim,
        kind: ScmErrorKind,
        retry_after: Option<u64>,
        error: &str,
    ) -> anyhow::Result<()> {
        let now = (self.now)().as_second();
        match retry_at(kind, claim.attempts, retry_after, 0, now, claim.deadline) {
            Some(at) => {
                tracing::info!(run = %claim.run.id, at, error, "job retried later");
                self.app
                    .storage
                    .release(&claim.fence, at, Some(error), (self.now)())
                    .await?;
                Ok(())
            }
            None => Err(anyhow::anyhow!("{error}")),
        }
    }
}

/// Expected CI reports whose `applies_to` matches a changed path; default wait.
/// What a frozen run records about its CI sources: expected, imported and missing.
fn frozen_sources(ids: &[&str], collected: &Collected) -> serde_json::Value {
    let imported: Vec<_> = collected
        .facts
        .iter()
        .filter_map(|f| f.origin.as_ref())
        .map(|o| {
            json!({"report": o.report_path, "run": o.run_id, "attempt": o.run_attempt,
            "job": o.job_id, "artifact": o.artifact_id, "binding": o.binding})
        })
        .collect();
    let missing: Vec<&str> = collected.gaps.iter().map(|g| g.report.as_str()).collect();
    json!({"expected": ids, "imported": imported, "gaps": collected.gaps, "missing": missing})
}

fn expected_sources(pinned: &review::Pinned) -> Prepared {
    let ci = &pinned.effective.repository.config.ci;
    let paths: Vec<&str> = pinned
        .snap
        .manifest
        .files
        .iter()
        .filter_map(|f| f.new.as_ref().or(f.old.as_ref()))
        .map(|side| side.path.as_str())
        .collect();
    let expected = ci
        .expected_reports
        .iter()
        .filter(|r| {
            r.applies_to.is_empty()
                || r.applies_to
                    .iter()
                    .any(|g| paths.iter().any(|p| glob_match(g, p)))
        })
        .cloned()
        .collect();
    let expected_checks = ci
        .expected_checks
        .iter()
        .filter(|c| {
            c.applies_to.is_empty()
                || c.applies_to
                    .iter()
                    .any(|g| paths.iter().any(|p| glob_match(g, p)))
        })
        .cloned()
        .collect();
    Prepared {
        expected,
        expected_checks,
        wait_seconds: if ci.wait_seconds == 0 {
            CI_WAIT_SECONDS
        } else {
            ci.wait_seconds
        },
    }
}

/// Fetches the head and target commits of the claim into the mirror.
async fn fetch(
    mirror: &Path,
    url: String,
    token: &Secret,
    claim: &Claim,
) -> anyhow::Result<Result<(), SnapshotError>> {
    let commits = [claim.inputs.head_sha.clone(), claim.inputs.base_sha.clone()];
    let (mirror, token) = (mirror.to_owned(), token.expose().to_owned());
    blocking(move || {
        let commits: Vec<&str> = commits.iter().map(String::as_str).collect();
        fetch_commits(
            &mirror,
            &url,
            Some((github::FETCH_USER, &token)),
            &commits,
            FETCH_TIMEOUT,
        )
    })
    .await
}

/// Runs blocking work (git, snapshot) off the async thread.
pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> anyhow::Result<T> {
    let (tx, rx) = oneshot::channel();
    thread::spawn(move || {
        let _ = tx.send(f());
    });
    Ok(rx.await?)
}
