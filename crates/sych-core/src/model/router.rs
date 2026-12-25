//! Role routing and the bounded fallback loop. A run fixes one
//! [`RoutePlan`]: per role the primary profile, then exactly one chain chosen by the priority
//! profile → role → provider. A task visits each profile of its chain at most once; only the
//! configured retryable failures move on, and every hop spends the same run budget in the
//! ledger. A failed profile cools down and is tried again after the cooldown.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::Duration;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::gateway::output_schema;
use super::route_plan::RoutePlan;
use super::{
    AttemptRecord, Checkpoint, CheckpointDeps, Denied, ErrorKind, Gateway, Ledger, Limits,
    ModelProvider, PriceCard, Prompt, Purpose, Route, TaskFailure,
};
use crate::config::{BillingKind, FallbackTrigger, FixedFee, Role};
use crate::{MicroUsd, Redactor, RunId, SchemaVersion, Sha256Digest, Timestamp, canonical_sha256};

/// Re-checks a profile by name before its hop; `Err` is why it cannot be used now.
pub type Recheck = dyn Fn(&str) -> Result<(), String> + Send + Sync;

/// A resolved profile the router may dispatch to.
pub struct Hop<'a, P> {
    pub provider: &'a P,
    pub route: Route,
    pub price: Option<PriceCard>,
    pub fixed_fee: Option<FixedFee>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HopOutcome {
    Answered,
    /// Failed with a configured fallback trigger; the next profile was tried.
    FellBack {
        failure: TaskFailure,
    },
    /// Failed in a way no other route may heal; the task stopped here.
    Stopped {
        failure: TaskFailure,
    },
    Skipped {
        reason: String,
    },
    /// A checkpoint with the same dependencies answered; no call was made.
    Reused {
        run_id: RunId,
    },
}

/// One visited profile of a task, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HopRecord {
    pub role: Role,
    pub profile: String,
    #[serde(flatten)]
    pub outcome: HopOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedOutcome<T> {
    pub value: Result<T, TaskFailure>,
    pub attempts: Vec<AttemptRecord>,
    pub hops: Vec<HopRecord>,
    /// The run whose checkpoint answered this task.
    pub reused_from: Option<RunId>,
    /// What the reused answer's call cost when it was made, when known.
    pub saved: Option<MicroUsd>,
    /// Why the answer could not be checkpointed; a successor will ask again.
    pub unkept: Option<String>,
}

/// What a task's attempts cost in money: settled charges, else the list-price estimate of a
/// metered call; included subscription quota is not money. None when nothing is known.
fn answer_cost(attempts: &[AttemptRecord]) -> Option<MicroUsd> {
    attempts
        .iter()
        .filter_map(|a| match a.billing {
            BillingKind::ApiUsage => a.charge.or(a.reference),
            BillingKind::SubscriptionQuota => a.charge,
        })
        .map(|m| m.0)
        .reduce(u64::saturating_add)
        .map(MicroUsd)
}

pub struct Router<'a, P, L> {
    /// Every profile of the plan: resolved, or why it cannot be used in this run.
    pub hops: BTreeMap<String, Result<Hop<'a, P>, String>>,
    pub plan: RoutePlan,
    pub on: Vec<FallbackTrigger>,
    pub cooldown_seconds: u32,
    pub ledger: &'a L,
    pub tenant_id: String,
    pub run_id: RunId,
    pub purpose: Purpose,
    pub limits: Limits,
    pub deadline: Option<Timestamp>,
    pub now: fn() -> Timestamp,
    pub redactor: &'a Redactor,
    /// Profile → when it may be tried again; empty at the start of a run.
    pub cooldowns: RefCell<BTreeMap<String, Timestamp>>,
    /// Quota failures stay disabled for this run; later tasks retain the original cause.
    pub exhausted: RefCell<BTreeMap<String, TaskFailure>>,
    /// The parent run's checkpoints a successor may reuse; empty otherwise.
    pub reuse: BTreeMap<Sha256Digest, Checkpoint>,
    /// Digest of the trusted model config, a dependency of every checkpoint.
    pub models_revision: String,
    /// Re-checks a profile's mode, billing, egress and credentials right before its hop.
    pub eligible: Option<&'a Recheck>,
}

fn trigger(kind: ErrorKind) -> Option<FallbackTrigger> {
    match kind {
        ErrorKind::QuotaExhausted => Some(FallbackTrigger::QuotaExhausted),
        ErrorKind::RateLimited => Some(FallbackTrigger::RateLimited),
        ErrorKind::Transient => Some(FallbackTrigger::Transient),
        ErrorKind::Timeout => Some(FallbackTrigger::Timeout),
        ErrorKind::Unsupported => Some(FallbackTrigger::UnsupportedCapability),
        // Auth, entitlement, config, billing and cancellation are not healed by another route.
        _ => None,
    }
}

impl<P: ModelProvider, L: Ledger> Router<'_, P, L> {
    fn remember_quota(&self, profile: &str, failure: &TaskFailure) {
        if failure.quota_exhausted() {
            self.exhausted
                .borrow_mut()
                .insert(profile.to_owned(), failure.clone());
        }
    }

    /// Whether `failure` lets the task move to the next profile.
    fn falls_back(&self, failure: &TaskFailure) -> bool {
        match failure {
            TaskFailure::Provider { kind, .. } => {
                trigger(*kind).is_some_and(|t| self.on.contains(&t))
            }
            // This route cannot bound or bill the call; another route reserves anew.
            TaskFailure::Budget {
                denied: Denied::NoPriceBound | Denied::FixedFeeUnknown | Denied::BillingMismatch,
            } => true,
            // Shared caps, deadline, schema, cut or refused output: no route changes them.
            _ => false,
        }
    }

    fn cool_down(&self, profile: &str, failure: &TaskFailure, now: Timestamp) {
        let TaskFailure::Provider {
            kind,
            retry_after_seconds,
            ..
        } = failure
        else {
            return;
        };
        // A slow generation is not an outage: it must not leave the run's other tasks unrouted.
        if *kind == ErrorKind::Timeout && retry_after_seconds.is_none() {
            return;
        }

        let seconds = retry_after_seconds.unwrap_or(0).max(self.cooldown_seconds);
        if let Ok(until) = now.checked_add(Duration::from_secs(seconds.into())) {
            self.cooldowns
                .borrow_mut()
                .insert(profile.to_owned(), until);
        }
    }

    /// One structured task for `role` along its chain; never waits for a quota reset.
    pub async fn structured<T: Serialize + DeserializeOwned + JsonSchema>(
        &self,
        role: Role,
        prompt: &Prompt,
        schema_name: &str,
    ) -> RoutedOutcome<T> {
        self.route(role, prompt, schema_name, self.limits, true)
            .await
    }

    /// [`Self::structured`] under [`Limits::reserving`] `kept` attempts for later passes; a
    /// search keeps at least the verifier's, so it cannot leave candidates without a check.
    pub async fn leaving<T: Serialize + DeserializeOwned + JsonSchema>(
        &self,
        role: Role,
        prompt: &Prompt,
        schema_name: &str,
        kept: u32,
    ) -> RoutedOutcome<T> {
        let limits = self.limits.reserving(kept);
        self.route(role, prompt, schema_name, limits, true).await
    }

    /// [`Self::leaving`] with an optional tighter wall-clock deadline (never looser than the run
    /// deadline), used by bounded passes with their own timeout cap.
    pub async fn leaving_capped<T: Serialize + DeserializeOwned + JsonSchema>(
        &self,
        role: Role,
        prompt: &Prompt,
        schema_name: &str,
        kept: u32,
        pass_deadline: Option<Timestamp>,
    ) -> RoutedOutcome<T> {
        let limits = self.limits.reserving(kept);
        let effective = match (self.deadline, pass_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.route_with_deadline(role, prompt, schema_name, limits, true, effective)
            .await
    }

    /// [`Self::leaving`] for a task the caller splits when its reply is cut, so a cut reply is
    /// not asked again without reasoning.
    pub async fn splittable<T: Serialize + DeserializeOwned + JsonSchema>(
        &self,
        role: Role,
        prompt: &Prompt,
        schema_name: &str,
        kept: u32,
    ) -> RoutedOutcome<T> {
        let limits = self.limits.reserving(kept);
        self.route(role, prompt, schema_name, limits, false).await
    }

    /// [`Self::leaving`] dispatched along an explicit profile chain and optional panel slot index.
    pub async fn leaving_chain<T: Serialize + DeserializeOwned + JsonSchema>(
        &self,
        role: Role,
        chain: &[String],
        slot_index: Option<u32>,
        prompt: &Prompt,
        schema_name: &str,
        kept: u32,
    ) -> RoutedOutcome<T> {
        let limits = self.limits.reserving(kept);
        self.route_chain(
            role,
            chain,
            slot_index,
            prompt,
            schema_name,
            limits,
            true,
            self.deadline,
        )
        .await
    }

    /// [`Self::splittable`] dispatched along an explicit profile chain and optional panel slot
    /// index.
    pub async fn splittable_chain<T: Serialize + DeserializeOwned + JsonSchema>(
        &self,
        role: Role,
        chain: &[String],
        slot_index: Option<u32>,
        prompt: &Prompt,
        schema_name: &str,
        kept: u32,
    ) -> RoutedOutcome<T> {
        let limits = self.limits.reserving(kept);
        self.route_chain(
            role,
            chain,
            slot_index,
            prompt,
            schema_name,
            limits,
            false,
            self.deadline,
        )
        .await
    }

    fn deps<T: JsonSchema>(
        &self,
        role: Role,
        chain: &[String],
        slot_index: Option<u32>,
        prompt: &Prompt,
        schema_name: &str,
    ) -> Option<CheckpointDeps> {
        Some(CheckpointDeps {
            template: prompt.template.clone(),
            schema_name: schema_name.to_owned(),
            role,
            chain: chain.to_vec(),
            messages_sha256: canonical_sha256(&prompt.messages(self.redactor)).ok()?,
            schema_sha256: canonical_sha256(&output_schema::<T>()).ok()?,
            models_revision: self.models_revision.clone(),
            slot_index,
        })
    }

    /// The parent's answer to a task with exactly these dependencies; one that no longer
    /// parses is not reused, and the task runs instead.
    fn reused<T: DeserializeOwned>(
        &self,
        deps: Option<&CheckpointDeps>,
        key: Option<&Sha256Digest>,
    ) -> Option<(T, &Checkpoint)> {
        let c = self.reuse.get(key?).filter(|c| Some(&c.deps) == deps)?;
        Some((serde_json::from_value(c.output.clone()).ok()?, c))
    }

    /// The outcome of a task its parent's checkpoint answered; kept again for this run.
    async fn answered_by<T>(
        &self,
        c: &Checkpoint,
        role: Role,
        value: T,
        mut out: RoutedOutcome<T>,
    ) -> RoutedOutcome<T> {
        out.unkept = self.ledger.checkpoint(c).await.err().map(|e| e.to_string());
        out.hops.push(HopRecord {
            role,
            profile: c.profile.clone(),
            outcome: HopOutcome::Reused { run_id: c.run_id },
        });
        out.reused_from = Some(c.run_id);
        out.saved = c.cost;
        out.value = Ok(value);
        out
    }

    /// Checkpoints this run's accepted answer to a task with these dependencies; why not,
    /// when it could not be kept.
    async fn keep<T: Serialize>(
        &self,
        deps: Option<&CheckpointDeps>,
        key: Option<&Sha256Digest>,
        profile: &str,
        value: &T,
        cost: Option<MicroUsd>,
    ) -> Option<String> {
        let (Some(deps), Some(key)) = (deps, key) else {
            return Some("the task's dependencies cannot be hashed".into());
        };
        let output = match serde_json::to_value(value) {
            Ok(output) => output,
            Err(e) => return Some(format!("the answer cannot be stored: {e}")),
        };
        let checkpoint = Checkpoint {
            schema_version: SchemaVersion,
            key: key.clone(),
            deps: deps.clone(),
            profile: profile.to_owned(),
            run_id: self.run_id,
            output,
            cost,
        };
        self.ledger
            .checkpoint(&checkpoint)
            .await
            .err()
            .map(|e| e.to_string())
    }

    /// The resolved hop of `profile` if it may take a task now: not cooling down and still
    /// eligible. A route without a native schema gets it in the prompt from the gateway.
    fn usable(&self, profile: &str) -> Result<&Hop<'_, P>, String> {
        let now = (self.now)();
        if let Some(until) = self.cooldowns.borrow().get(profile).filter(|t| **t > now) {
            return Err(format!("cooling down until {until}"));
        }

        let h = match self.hops.get(profile) {
            Some(Ok(h)) => h,
            Some(Err(reason)) => return Err(reason.clone()),
            None => return Err("not resolved for this run".into()),
        };
        if let Some(eligible) = self.eligible {
            eligible(profile)?;
        }

        Ok(h)
    }

    async fn route<T: Serialize + DeserializeOwned + JsonSchema>(
        &self,
        role: Role,
        prompt: &Prompt,
        schema_name: &str,
        limits: Limits,
        retry_flat: bool,
    ) -> RoutedOutcome<T> {
        self.route_with_deadline(role, prompt, schema_name, limits, retry_flat, self.deadline)
            .await
    }

    async fn route_with_deadline<T: Serialize + DeserializeOwned + JsonSchema>(
        &self,
        role: Role,
        prompt: &Prompt,
        schema_name: &str,
        limits: Limits,
        retry_flat: bool,
        deadline: Option<Timestamp>,
    ) -> RoutedOutcome<T> {
        let Some(chain) = self.plan.chains.get(&role) else {
            return RoutedOutcome {
                value: Err(TaskFailure::NoEligibleRoute {
                    reasons: vec![format!("no route is planned for {role:?}")],
                }),
                attempts: Vec::new(),
                hops: Vec::new(),
                reused_from: None,
                saved: None,
                unkept: None,
            };
        };
        self.route_chain(
            role,
            chain,
            None,
            prompt,
            schema_name,
            limits,
            retry_flat,
            deadline,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn route_chain<T: Serialize + DeserializeOwned + JsonSchema>(
        &self,
        role: Role,
        chain: &[String],
        slot_index: Option<u32>,
        prompt: &Prompt,
        schema_name: &str,
        limits: Limits,
        retry_flat: bool,
        deadline: Option<Timestamp>,
    ) -> RoutedOutcome<T> {
        let mut out = RoutedOutcome {
            value: Err(TaskFailure::NoEligibleRoute {
                reasons: Vec::new(),
            }),
            attempts: Vec::new(),
            hops: Vec::new(),
            reused_from: None,
            saved: None,
            unkept: None,
        };
        if chain.is_empty() {
            out.value = Err(TaskFailure::NoEligibleRoute {
                reasons: vec![format!("no route is planned for {role:?}")],
            });
            return out;
        }

        let deps = self.deps::<T>(role, chain, slot_index, prompt, schema_name);
        let key = deps.as_ref().and_then(CheckpointDeps::key);
        if let Some((value, c)) = self.reused::<T>(deps.as_ref(), key.as_ref()) {
            return self.answered_by(c, role, value, out).await;
        }

        let mut reasons = Vec::new();
        let mut last = None;
        for profile in chain {
            let hop = |outcome| HopRecord {
                role,
                profile: profile.clone(),
                outcome,
            };
            if let Some(failure) = self.exhausted.borrow().get(profile).cloned() {
                if !self.falls_back(&failure) {
                    out.hops.push(hop(HopOutcome::Stopped {
                        failure: failure.clone(),
                    }));
                    out.value = Err(failure);
                    return out;
                }

                out.hops.push(hop(HopOutcome::Skipped {
                    reason: "model usage limit reached for this run".into(),
                }));
                last = Some(failure);
                continue;
            }

            let resolved = self.usable(profile);
            let h = match resolved {
                Ok(h) => h,
                Err(reason) => {
                    reasons.push(format!("{profile}: {reason}"));
                    out.hops.push(hop(HopOutcome::Skipped { reason }));
                    continue;
                }
            };
            let gateway = Gateway {
                provider: h.provider,
                ledger: self.ledger,
                route: h.route.clone(),
                price: h.price,
                fixed_fee: h.fixed_fee,
                tenant_id: self.tenant_id.clone(),
                run_id: self.run_id,
                purpose: self.purpose,
                limits,
                deadline,
                now: self.now,
                redactor: self.redactor,
                retry_flat,
            };
            let task = gateway.structured::<T>(prompt, schema_name).await;
            let cost = answer_cost(&task.attempts);
            out.attempts.extend(task.attempts);
            let failure = match task.value {
                Ok(value) => {
                    out.unkept = self
                        .keep(deps.as_ref(), key.as_ref(), profile, &value, cost)
                        .await;
                    out.hops.push(hop(HopOutcome::Answered));
                    out.value = Ok(value);
                    return out;
                }
                Err(failure) => failure,
            };
            self.remember_quota(profile, &failure);
            if !self.falls_back(&failure) {
                out.hops.push(hop(HopOutcome::Stopped {
                    failure: failure.clone(),
                }));
                out.value = Err(failure);
                return out;
            }

            self.cool_down(profile, &failure, (self.now)());
            out.hops.push(hop(HopOutcome::FellBack {
                failure: failure.clone(),
            }));
            last = Some(failure);
        }
        out.value = Err(last.unwrap_or(TaskFailure::NoEligibleRoute { reasons }));
        out
    }
}
