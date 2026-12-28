//! The scheduler half of the server: due intents become decisions over
//! the API state of the change; open changes are reconciled after downtime and periodically.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use sych_adapters::github::{Github, PullState, Secret, TokenScope, capabilities};
use sych_core::Timestamp;
use sych_core::config::{GithubConnection, Retention, RunMode};
use sych_core::schedule::{
    CI_WAIT_SECONDS, Decision, IntentKind, MAX_RETRIES, RunInputs, ScmState, decide, retry_at,
};
use sych_core::scm::{ChangeSignal, RepositoryRef, ScmError, WebhookEvent};
use sych_core::{canonical_json, sha256};
use sych_storage::{ChangeRow, Connection, Intent, StoreConfig};
use tokio::sync::watch;
use tokio::{task, time};

use super::App;
use super::findings::WAIVER_PERMISSIONS;
use crate::args::{ModelSelection, Switch};

/// Transport slack of one analysis job on top of its active deadline.
pub const JOB_SLACK_SECONDS: i64 = 120;
/// Write access lets an actor run commands.
const COMMAND_PERMISSIONS: &[&str] = &["admin", "maintain", "write"];

/// One GitHub connection with its client.
pub struct Conn {
    pub config: GithubConnection,
    pub gh: Github,
    pub binding: Connection,
}

/// How server runs review: the trusted config file and the model and semantic settings.
#[derive(Clone)]
pub struct ReviewSettings {
    pub config: PathBuf,
    pub models: ModelSelection,
    pub semantic: Switch,
    /// `personal_service` or `corporate`: never the local-only mode of a signed-in owner.
    pub mode: RunMode,
}

pub struct Engine {
    pub app: Arc<App>,
    pub conns: BTreeMap<String, Conn>,
    pub store: StoreConfig,
    pub review: ReviewSettings,
    pub owner: String,
    pub lease_seconds: i64,
    /// Bound of one analysis job once its evidence is due: the active analysis deadline
    /// (`budgets.analysis.active_deadline_seconds`) and [`JOB_SLACK_SECONDS`].
    pub after_evidence_seconds: i64,
    /// Interval of lease renewals while a job is held (`workers.heartbeat_seconds`).
    pub heartbeat: Duration,
    /// `http.public_base_url`, for links to full results.
    pub public_base_url: Option<String>,
    /// `storage.retention`, applied by the daily prune.
    pub retention: Retention,
    /// `notifications.weekly_digest` with its channels; `None` when not configured.
    pub digest: Option<super::digest::Digest>,
    pub now: fn() -> Timestamp,
}

pub fn binding(config: &GithubConnection) -> Connection {
    Connection {
        tenant_id: config.tenant_id.clone(),
        connection_id: config.id.clone(),
        provider_instance: config.provider_instance.clone(),
    }
}

pub(super) fn scm_state(pull: &PullState, full_name: &str) -> ScmState {
    ScmState {
        open: pull.open,
        merged: pull.merged,
        draft: pull.draft,
        head_sha: pull.head_sha.clone(),
        base_sha: pull.base_sha.clone(),
        base_ref: pull.base_ref.clone(),
        fork: pull.fork(full_name),
        merge_commit_sha: pull.merge_commit_sha.clone(),
        merged_at: pull.merged_at.map(Timestamp::as_second),
    }
}

impl Engine {
    /// Default bound of one analysis job, retries included: the default CI wait, then
    /// [`Engine::after_evidence_seconds`]. PREPARE extends it to the wait the target's policy asks
    /// for.
    pub(super) fn job_seconds(&self) -> i64 {
        i64::from(CI_WAIT_SECONDS) + self.after_evidence_seconds
    }

    pub(super) async fn token(
        &self,
        conn: &Conn,
        change: &ChangeRow,
        scope: TokenScope,
    ) -> Result<Secret, ScmError> {
        let now = (self.now)().as_second();
        let installation = match change.installation_id {
            Some(id) => id,
            None => conn.gh.installation(&change.full_name, now).await?.id,
        };
        conn.gh
            .token(installation, &change.full_name, scope, now)
            .await
    }

    /// Handles every due intent once; returns how many it handled.
    pub async fn schedule_once(&self) -> anyhow::Result<usize> {
        let now = (self.now)();
        let due: Vec<Intent> = self
            .app
            .storage
            .open_intents()
            .await?
            .into_iter()
            .filter(|i| i.due_at <= now.as_second())
            .collect();
        for intent in &due {
            // One intent that cannot be handled must not stop the ones after it.
            if let Err(e) = self.handle(intent).await {
                tracing::warn!(intent = intent.id, error = %format!("{e:#}"), "intent not handled");
            }
        }
        Ok(due.len())
    }

    async fn handle(&self, intent: &Intent) -> anyhow::Result<()> {
        let storage = &self.app.storage;
        let now = (self.now)();
        let change = storage.change(intent.change_id).await?;
        let Some(conn) = self.conns.get(&change.connection_id) else {
            storage
                .log_event(change.id, None, "SKIPPED", "CONNECTION_REMOVED", now)
                .await?;
            return Ok(storage.consume_intent(intent.id, now).await?);
        };
        let Some(kind) = IntentKind::parse(&intent.kind) else {
            return Ok(storage.consume_intent(intent.id, now).await?);
        };
        let read = async {
            let token = self.token(conn, &change, TokenScope::Read).await?;
            let pull = conn
                .gh
                .pull(&change.full_name, change.number, &token)
                .await?;
            let actor = match kind {
                IntentKind::Rerun | IntentKind::Deep | IntentKind::Stop | IntentKind::Dismiss => {
                    self.authorized_actor(conn, &change, intent, &token, COMMAND_PERMISSIONS)
                        .await?
                }
                IntentKind::Keep => {
                    self.authorized_actor(conn, &change, intent, &token, WAIVER_PERMISSIONS)
                        .await?
                }
                _ => None,
            };
            Ok::<_, ScmError>((pull, actor))
        };
        let (pull, actor) = match read.await {
            Ok(read) => read,
            Err(e) => {
                // Counted per failure, so a provider that keeps failing is given up on; the
                // intent id spreads the retries of intents that failed together.
                let attempt = u32::try_from(intent.failures + 1).unwrap_or(u32::MAX);
                let at = now.as_second();
                let retry = retry_at(
                    e.kind,
                    attempt,
                    e.retry_after_seconds,
                    intent.id.unsigned_abs(),
                    at,
                    at + self.job_seconds(),
                );
                storage
                    .log_event(change.id, None, "SCM_READ_FAILED", &e.to_string(), now)
                    .await?;
                match retry {
                    Some(due) => storage.postpone_intent(intent.id, due).await?,
                    None => storage.consume_intent(intent.id, now).await?,
                }
                return Ok(());
            }
        };
        if kind == IntentKind::Dismiss {
            self.dismiss(conn, &change, intent, actor.as_deref())
                .await?;
            return Ok(storage.consume_intent(intent.id, now).await?);
        }

        if kind == IntentKind::Keep {
            self.keep_command(&change, intent, actor.as_deref()).await?;
            return Ok(storage.consume_intent(intent.id, now).await?);
        }

        let state = scm_state(&pull, &change.full_name);
        storage.sync_change(change.id, &state, now).await?;
        let latest = storage.latest(change.id).await?;
        let decision = decide(kind, &state, latest.as_ref(), actor.as_deref());
        tracing::info!(change = change.id, intent = %intent.kind, ?decision, "intent decided");
        match &decision {
            Decision::Skip { reason } => {
                storage
                    .log_event(change.id, None, "SKIPPED", reason, now)
                    .await?;
            }
            Decision::Generate { inputs } => {
                let deadline = now.as_second() + self.job_seconds();
                let inputs = RunInputs {
                    publish: conn.config.publish,
                    checks: conn.config.publish && conn.config.checks,
                    ..inputs.clone()
                };
                storage
                    .generate(change.id, &inputs, deadline, MAX_RETRIES + 1, now)
                    .await?;
            }
            Decision::Cancel { reason } => {
                storage.cancel_change(change.id, reason, now).await?;
                self.on_merged_cancel(&change, &state, now).await?;
            }
            Decision::Wake { run_id } => {
                storage.wake(run_id, now).await?;
                storage
                    .log_event(change.id, Some(run_id), "WOKEN", "CI_COMPLETED", now)
                    .await?;
            }
        }
        Ok(storage.consume_intent(intent.id, now).await?)
    }

    /// The command's author if their repository permission is in `allowed`; refusals are logged,
    /// not answered.
    async fn authorized_actor(
        &self,
        conn: &Conn,
        change: &ChangeRow,
        intent: &Intent,
        token: &Secret,
        allowed: &[&str],
    ) -> Result<Option<String>, ScmError> {
        let event = self.app.storage.inbox_event(intent.last_inbox_id).await;
        let Ok(WebhookEvent {
            signal: Some(ChangeSignal::Command { actor, .. }),
            ..
        }) = event
        else {
            return Ok(None);
        };
        let level = conn.gh.permission(&change.full_name, &actor, token).await?;
        Ok(allowed.contains(&level.as_str()).then_some(actor))
    }

    /// Binds every listed repository with its capabilities and turns the provider's open
    /// changes into intents; a change believed open but no longer listed gets a close intent.
    /// Synthetic delivery ids make a repeat a no-op.
    pub async fn reconcile_once(&self) -> anyhow::Result<()> {
        let storage = &self.app.storage;
        let now = (self.now)();
        for conn in self.conns.values() {
            for full_name in &conn.config.repositories {
                let read = async {
                    let installation = conn.gh.installation(full_name, now.as_second()).await?;
                    let token = conn
                        .gh
                        .token(
                            installation.id,
                            full_name,
                            TokenScope::Read,
                            now.as_second(),
                        )
                        .await?;
                    let repo = conn.gh.repository(full_name, &token).await?;
                    let pulls = conn.gh.open_pulls(full_name, &token).await?;
                    Ok::<_, ScmError>((installation, repo, pulls))
                };
                let (installation, repo, pulls) = match read.await {
                    Ok(read) => read,
                    Err(e) => {
                        tracing::warn!(repository = %full_name, error = %e, "reconciliation skipped");
                        self.app
                            .counters
                            .reconcile_failed
                            .fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                };
                let caps = capabilities(&installation.permissions);
                let missing = caps.missing(conn.config.checks);
                if !missing.is_empty() {
                    tracing::warn!(repository = %full_name, ?missing, "connection lacks capabilities");
                }

                storage
                    .bind_repository(&conn.binding, &repo, installation.id, &caps, now)
                    .await?;
                let open: Vec<u64> = pulls.iter().map(|p| p.number).collect();
                for pull in &pulls {
                    let delivery = format!(
                        "reconcile:{}:{}:{}",
                        pull.number, pull.head_sha, pull.base_sha
                    );
                    self.synthetic(
                        conn,
                        &repo,
                        installation.id,
                        pull.number,
                        &delivery,
                        ChangeSignal::Opened,
                    )
                    .await?;
                }
                for change in storage.open_changes(&conn.config.id).await? {
                    if change.full_name == repo.full_name && !open.contains(&change.number) {
                        let delivery =
                            format!("reconcile-closed:{}:{}", change.number, now.as_second());
                        let signal = ChangeSignal::Closed { merged: false };
                        self.synthetic(
                            conn,
                            &repo,
                            installation.id,
                            change.number,
                            &delivery,
                            signal,
                        )
                        .await?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn synthetic(
        &self,
        conn: &Conn,
        repo: &RepositoryRef,
        installation: u64,
        number: u64,
        delivery: &str,
        signal: ChangeSignal,
    ) -> anyhow::Result<()> {
        let event = WebhookEvent {
            event: "reconcile".into(),
            action: None,
            repository: Some(repo.clone()),
            installation_id: Some(installation),
            change_numbers: vec![number],
            fork: false,
            sender: None,
            signal: Some(signal),
            comment_id: None,
            comment_created_at: None,
        };
        let digest = sha256(&canonical_json(&event)?);
        self.app
            .storage
            .admit(&conn.binding, delivery, &digest, &event, true, (self.now)())
            .await?;
        Ok(())
    }
}

/// Reconciliation period after the startup pass.
const RECONCILE_SECONDS: i64 = 600;
/// Reaper period.
const REAP_SECONDS: i64 = 15;
/// Prune period: artifacts and history rows past retention.
const PRUNE_SECONDS: i64 = 86_400;
/// How often the scheduler checks whether the weekly digest is due.
const DIGEST_SECONDS: i64 = 60;

impl Engine {
    /// Scheduler with reconcile and reaper on one task, publications on another and the worker
    /// on a third, until `stop`.
    pub async fn run(self: Arc<Self>, stop: watch::Receiver<bool>) {
        let engine = self;
        let scheduler = {
            let (engine, mut stop) = (Arc::clone(&engine), stop.clone());
            task::spawn_local(async move {
                let (mut reconciled, mut reaped, mut verified, mut pruned, mut digested) =
                    (i64::MIN, i64::MIN, i64::MIN, i64::MIN, i64::MIN);
                let mut tick = time::interval(Duration::from_secs(1));
                loop {
                    tokio::select! {
                        _ = stop.changed() => break,
                        _ = tick.tick() => {}
                    }
                    let now = (engine.now)().as_second();
                    if now.saturating_sub(reconciled) >= RECONCILE_SECONDS {
                        reconciled = now;
                        report(engine.reconcile_once().await, "reconcile");
                    }

                    if now.saturating_sub(reaped) >= REAP_SECONDS {
                        reaped = now;
                        report(engine.reap_once().await, "reap");
                    }

                    if now.saturating_sub(verified) >= RECONCILE_SECONDS {
                        verified = now;
                        report(
                            engine.verify_published_once().await.map(drop),
                            "verify publications",
                        );
                    }

                    if now.saturating_sub(pruned) >= PRUNE_SECONDS {
                        pruned = now;
                        report(engine.prune_once().await, "prune");
                    }

                    if now.saturating_sub(digested) >= DIGEST_SECONDS {
                        digested = now;
                        report(engine.digest_once().await, "weekly digest");
                    }

                    report(engine.schedule_once().await.map(drop), "schedule");
                }
            })
        };
        // Publications on a task of their own: an analysis of minutes does not hold them back.
        let publisher = {
            let (engine, mut stop) = (Arc::clone(&engine), stop.clone());
            task::spawn_local(async move {
                let mut tick = time::interval(Duration::from_secs(1));
                loop {
                    tokio::select! {
                        _ = stop.changed() => break,
                        _ = tick.tick() => {}
                    }
                    while !*stop.borrow() {
                        match engine.publish_once().await {
                            Ok(true) => {}
                            Ok(false) => break,
                            Err(e) => {
                                report::<()>(Err(e), "publish");
                                break;
                            }
                        }
                    }
                }
            })
        };
        let worker = {
            let (engine, mut stop) = (Arc::clone(&engine), stop);
            task::spawn_local(async move {
                let mut tick = time::interval(Duration::from_secs(1));
                loop {
                    tokio::select! {
                        _ = stop.changed() => break,
                        _ = tick.tick() => {}
                    }
                    while !*stop.borrow() {
                        match engine.work_once().await {
                            Ok(true) => {}
                            Ok(false) => break,
                            Err(e) => {
                                report::<()>(Err(e), "work");
                                break;
                            }
                        }
                    }
                }
            })
        };
        let _ = tokio::join!(scheduler, publisher, worker);
    }
}

impl Engine {
    /// Expired job leases back to the queue, lost publishing leases to `UNCERTAIN`, and one
    /// reconciliation pass over uncertain publications.
    pub async fn reap_once(&self) -> anyhow::Result<()> {
        let storage = &self.app.storage;
        let now = (self.now)();
        storage.reap(now).await?;
        storage.reap_assignments(now).await?;
        storage
            .reap_publications(super::publisher::UNCERTAIN_WINDOW, now)
            .await?;
        self.lineage_once().await?;
        self.reconcile_publications_once().await
    }
}

impl Engine {
    /// Artifacts and history rows past retention, as `sych cache prune` deletes them; mirrors
    /// stay with the CLI. Every worker may run it: each deletion rechecks eligibility.
    pub async fn prune_once(&self) -> anyhow::Result<()> {
        let storage = &self.app.storage;
        let now = (self.now)();
        let artifacts = storage.prune(now, false).await?;
        let records = storage.prune_records(now, &self.retention, false).await?;
        tracing::info!(
            artifacts = artifacts.deleted,
            records = records.iter().map(|r| r.rows).sum::<i64>(),
            "prune finished"
        );
        Ok(())
    }
}

fn report<T>(outcome: anyhow::Result<T>, step: &str) {
    if let Err(e) = outcome {
        tracing::warn!(step, error = %format!("{e:#}"), "server step failed");
    }
}
