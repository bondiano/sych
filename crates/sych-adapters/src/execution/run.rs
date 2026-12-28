//! Single-profile execution over `HEAD` and optional `DIFF_BASE`, binding structured
//! observation identities authoritatively and comparing sides cleanly.

use std::sync::atomic::AtomicBool;

use sych_core::config::{CheckRequest, Execution, ExecutionProfile};
use sych_core::invariants::FocusedTestSpec;
use sych_core::runtime_obs::{
    CompareInput, ComparisonGap, ComparisonGapCode, DiffBounds, RuntimeObservationReport,
    compare_observations,
};
use sych_core::typed_checks::TypedCheckPlan;
use sych_core::{
    CiFacts, CiFormat, CiGap, CiManifest, CiTest, GitObjectId, Redactor, SchemaVersion,
    Sha256Digest, SourceSide, canonical_sha256, neutralize_prose, sha256,
};

use crate::ci::{self, ImportOptions};
use crate::git::LocalSnapshot;

use super::repeated::{drive_rounds, uses_repeated_stability};
use super::runner::{IsolatedRunner, ProfileRunOutcome, SideRunOutput, SideRunRequest};
use super::typed_checks::validate_profile_and_plan;

pub(super) struct RunContext<'a> {
    pub(super) snapshot: &'a LocalSnapshot,
    pub(super) profile_name: &'a str,
    pub(super) profile: &'a ExecutionProfile,
    pub(super) argv: &'a [String],
    pub(super) label: &'a str,
    pub(super) format: CiFormat,
    pub(super) structured: bool,
    pub(super) input_digest: Sha256Digest,
    pub(super) environment_digest: Sha256Digest,
    pub(super) spec: Option<&'a FocusedTestSpec>,
    pub(super) typed_checks: Option<&'a TypedCheckPlan>,
    pub(super) redactor: &'a Redactor,
    pub(super) runner: &'a dyn IsolatedRunner,
    pub(super) cancel: Option<&'a AtomicBool>,
}

impl RunContext<'_> {
    pub(super) fn gap(&self, code: &str, detail: String) -> CiGap {
        CiGap {
            report: format!("execution:{}", self.label),
            code: code.into(),
            detail,
        }
    }

    fn manifest_for(&self, side: SourceSide, round: Option<u32>) -> CiManifest {
        let suffix = round.map_or_else(String::new, |r| format!(":r{r}"));
        let (job, tested_oid) = match side {
            SourceSide::Head => (
                format!("execution:{}{suffix}", self.label),
                self.snapshot.snapshot.head.hex().to_owned(),
            ),
            SourceSide::DiffBase => (
                format!("execution:{}:diff_base{suffix}", self.label),
                self.snapshot.snapshot.diff_base.hex().to_owned(),
            ),
            SourceSide::TargetTip => (
                format!("execution:{}:target_tip{suffix}", self.label),
                self.snapshot.snapshot.target_tip.hex().to_owned(),
            ),
        };
        CiManifest {
            schema_version: SchemaVersion,
            job,
            tested_oid,
            toolchain: self.profile.image.clone(),
            target: "docker".into(),
            features: Vec::new(),
            command: Some(self.argv.join(" ")),
            config_sha256: None,
            environment: Some("isolated-docker".into()),
            job_url: None,
            target_tip_oid: None,
        }
    }

    fn side_env(
        &self,
        side: SourceSide,
        commit_oid: &GitObjectId,
        round: Option<u32>,
    ) -> Vec<(String, String)> {
        let side_name = match side {
            SourceSide::Head => "head",
            SourceSide::DiffBase => "diff_base",
            SourceSide::TargetTip => "target_tip",
        };
        let mut env = vec![
            ("SYCH_OBSERVATION_SIDE".into(), side_name.into()),
            (
                "SYCH_OBSERVATION_COMMIT".into(),
                commit_oid.hex().to_owned(),
            ),
            ("SYCH_OBSERVATION_SCENARIO".into(), self.label.to_owned()),
            (
                "SYCH_OBSERVATION_INPUT_DIGEST".into(),
                self.input_digest.to_string(),
            ),
            (
                "SYCH_OBSERVATION_ENV_DIGEST".into(),
                self.environment_digest.to_string(),
            ),
        ];
        if let Some(seed) = &self.profile.seed {
            env.push(("SYCH_OBSERVATION_SEED".into(), seed.clone()));
        }

        if let Some(round) = round {
            env.push(("SYCH_OBSERVATION_ROUND".into(), round.to_string()));
        }

        env
    }

    fn run_and_import(&self, side: SourceSide) -> Result<(SideRunOutput, CiFacts), SideError> {
        self.run_and_import_round(side, None)
    }

    pub(super) fn run_and_import_round(
        &self,
        side: SourceSide,
        round: Option<u32>,
    ) -> Result<(SideRunOutput, CiFacts), SideError> {
        let commit_oid = match side {
            SourceSide::Head => &self.snapshot.snapshot.head,
            SourceSide::DiffBase => &self.snapshot.snapshot.diff_base,
            SourceSide::TargetTip => &self.snapshot.snapshot.target_tip,
        };
        let env = self.side_env(side, commit_oid, round);
        let req = SideRunRequest {
            snapshot: self.snapshot,
            profile_name: self.profile_name,
            profile: self.profile,
            argv: self.argv,
            label: self.label,
            side,
            commit_oid,
            env: &env,
            spec: self.spec,
            typed_checks: self.typed_checks,
            cancel: self.cancel,
        };
        let ran = self.runner.run_side(&req).map_err(SideError::Execution)?;
        let manifest = self.manifest_for(side, round);
        let side_tag = match side {
            SourceSide::DiffBase => Some(SourceSide::DiffBase),
            SourceSide::Head if self.structured => Some(SourceSide::Head),
            SourceSide::Head => None,
            SourceSide::TargetTip => Some(SourceSide::TargetTip),
        };
        let report_name = match (side, round) {
            (SourceSide::DiffBase, Some(r)) => format!("{}.base.r{r}.out", self.label),
            (SourceSide::DiffBase, None) => format!("{}.base.out", self.label),
            (SourceSide::Head | SourceSide::TargetTip, Some(r)) => {
                format!("{}.r{r}.out", self.label)
            }
            (SourceSide::Head | SourceSide::TargetTip, None) => format!("{}.out", self.label),
        };
        let mut facts = ci::import_with_options(
            self.snapshot,
            &report_name,
            &ran.stdout,
            ImportOptions {
                manifest: Some(&manifest),
                format: Some(self.format),
                origin: None,
                side: side_tag,
                redactor: self.redactor,
            },
        )
        .map_err(|e| SideError::Parse(e.to_string()))?;
        facts.runner = Some(format!("{} in {}", self.label, self.profile.image));
        if side == SourceSide::Head {
            facts.limitations.extend(ran.exit.clone());
            if ran.left_out > 0 {
                facts.limitations.push(format!(
                    "{} paths of the head were not in the check's workspace (secrets, links, \
                     submodules, tool configs or size)",
                    ran.left_out
                ));
            }
        } else {
            facts
                .limitations
                .extend(ran.exit.clone().map(|e| format!("BASE: {e}")));
            if ran.left_out > 0 {
                facts.limitations.push(format!(
                    "BASE: {} paths of the diff base were not in the check's workspace",
                    ran.left_out
                ));
            }
        }

        if let Some(obs) = facts.runtime_observations.as_deref_mut() {
            bind_authoritative_identity(self, side, commit_oid, &report_name, obs);
        }

        Ok((ran, facts))
    }
}

pub(super) enum SideError {
    Execution(String),
    Parse(String),
}

impl SideError {
    fn detail(&self) -> &str {
        match self {
            Self::Execution(d) | Self::Parse(d) => d,
        }
    }

    fn gap_code(&self, side: SourceSide) -> ComparisonGapCode {
        match (side, self) {
            (SourceSide::DiffBase, Self::Execution(_)) => ComparisonGapCode::BaseExecutionFailed,
            (SourceSide::DiffBase, Self::Parse(_)) => ComparisonGapCode::BaseParseFailed,
            (SourceSide::Head | SourceSide::TargetTip, Self::Execution(_)) => {
                ComparisonGapCode::HeadExecutionFailed
            }
            (SourceSide::Head | SourceSide::TargetTip, Self::Parse(_)) => {
                ComparisonGapCode::HeadParseFailed
            }
        }
    }
}

fn bind_authoritative_identity(
    ctx: &RunContext<'_>,
    side: SourceSide,
    commit_oid: &GitObjectId,
    report_name: &str,
    report: &mut RuntimeObservationReport,
) {
    report.identity.commit_oid = commit_oid.clone();
    report.identity.side = side;
    ctx.profile_name
        .clone_into(&mut report.identity.profile_name);
    report
        .identity
        .runner_image_digest
        .clone_from(&ctx.profile.image);
    if report.identity.scenario_id == report_name {
        ctx.label.clone_into(&mut report.identity.scenario_id);
    }

    let combined_input = (&ctx.input_digest, &report.identity.input_digest);
    report.identity.input_digest = canonical_sha256(&combined_input)
        .unwrap_or_else(|_| sha256(ctx.input_digest.to_string().as_bytes()));
    let combined_env = (&ctx.environment_digest, &report.identity.environment_digest);
    report.identity.environment_digest = canonical_sha256(&combined_env)
        .unwrap_or_else(|_| sha256(ctx.environment_digest.to_string().as_bytes()));
    if report.identity.seed.is_none() {
        report.identity.seed = ctx
            .profile
            .seed
            .as_deref()
            .map(|s| neutralize_prose(&ctx.redactor.redact_field("seed", s)));
    }
}

pub(super) fn run_one_with_spec(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    check: &CheckRequest,
    spec: Option<&FocusedTestSpec>,
    redactor: &Redactor,
    runner: &dyn IsolatedRunner,
    cancel: Option<&AtomicBool>,
) -> ProfileRunOutcome {
    let mut out = ProfileRunOutcome::default();
    let name = check.profile.as_str();
    let label = match spec {
        Some(s) => format!("{}:invariant:{}", check.label(), s.name),
        None => check.label(),
    };
    let make_gap = |code: &str, detail: String| CiGap {
        report: format!("execution:{label}"),
        code: code.into(),
        detail,
    };
    let argv = match execution.command(name, &check.params) {
        Ok(argv) => argv,
        Err(e) => {
            out.gaps.push(make_gap("EXECUTION_REFUSED", e.to_string()));
            return out;
        }
    };
    let Some(profile) = execution.profiles.get(name) else {
        out.gaps.push(make_gap(
            "EXECUTION_REFUSED",
            "profile is not defined".into(),
        ));
        return out;
    };

    let static_plan = match validated_static_plan(profile) {
        Ok(plan) => plan,
        Err(why) => {
            out.gaps.push(make_gap("TYPED_CHECK_REFUSED", why));
            return out;
        }
    };

    let Some(format) = profile.report else {
        let req = SideRunRequest {
            snapshot,
            profile_name: name,
            profile,
            argv: &argv,
            label: &label,
            side: SourceSide::Head,
            commit_oid: &snapshot.snapshot.head,
            env: &[],
            spec,
            typed_checks: static_plan.as_ref(),
            cancel,
        };
        if let Err(e) = runner.run_side(&req) {
            out.gaps.push(make_gap("EXECUTION_FAILED", e));
        }

        return out;
    };

    let structured = profile.structured_observations || format == CiFormat::RuntimeObservation;
    let input_digest = canonical_sha256(&(name, &argv, &check.params, spec, static_plan.as_ref()))
        .unwrap_or_else(|_| sha256(label.as_bytes()));
    let environment_digest = canonical_sha256(&(
        &profile.image,
        profile.memory_mb,
        profile.cpu_millis,
        profile.pids,
        profile.timeout_seconds,
        "isolated-docker",
        &profile.seed,
        &profile.typed_checks,
    ))
    .unwrap_or_else(|_| sha256(profile.image.as_bytes()));

    let ctx = RunContext {
        snapshot,
        profile_name: name,
        profile,
        argv: &argv,
        label: &label,
        format,
        structured,
        input_digest,
        environment_digest,
        spec,
        typed_checks: static_plan.as_ref(),
        redactor,
        runner,
        cancel,
    };

    if uses_repeated_stability(profile, format)
        && let Some(policy) = profile.stability.as_ref()
    {
        let repeated = drive_rounds(&ctx, policy, &profile.expectations);
        if let Some(cmp) = repeated.decision.comparison.clone() {
            out.comparisons.push(cmp);
        }

        out.facts.extend(repeated.facts);
        out.gaps.extend(repeated.gaps);
        out.browser_artifacts.extend(repeated.browser_artifacts);
        out.decisions.push(repeated.decision);
        out.sequences.push(repeated.sequence);
    } else if structured {
        run_structured(&ctx, &mut out);
    } else {
        run_legacy(&ctx, &mut out);
    }

    out
}

fn validated_static_plan(profile: &ExecutionProfile) -> Result<Option<TypedCheckPlan>, String> {
    let Some(policy) = profile.typed_checks.as_ref() else {
        return Ok(None);
    };
    let Some(plan) = policy.static_plan() else {
        return Ok(None);
    };
    validate_profile_and_plan(policy, &plan).map_err(|errs| errs.join("; "))?;
    Ok(Some(plan))
}

fn run_legacy(ctx: &RunContext<'_>, out: &mut ProfileRunOutcome) {
    let (_, mut head_facts) = match ctx.run_and_import(SourceSide::Head) {
        Ok(ok) => ok,
        Err(SideError::Execution(e)) => {
            out.gaps.push(ctx.gap("EXECUTION_FAILED", e));
            return;
        }
        Err(SideError::Parse(e)) => {
            out.gaps.push(ctx.gap("CI_REPORT_MALFORMED", e));
            return;
        }
    };

    if ctx.profile.compare_base {
        match ctx.run_and_import(SourceSide::DiffBase) {
            Ok((ran, base_facts)) => {
                head_facts
                    .limitations
                    .extend(ran.exit.map(|e| format!("BASE: {e}")));
                if ran.left_out > 0 {
                    head_facts.limitations.push(format!(
                        "BASE: {} paths of the diff base were not in the check's workspace",
                        ran.left_out
                    ));
                }

                head_facts
                    .limitations
                    .extend(differs(&base_facts.tests, &head_facts.tests));
            }
            Err(e) => head_facts.limitations.push(format!(
                "BASE_NOT_RUN: {}; head outcomes are not compared",
                e.detail()
            )),
        }
    }

    out.facts.push(head_facts);
}

fn run_structured(ctx: &RunContext<'_>, out: &mut ProfileRunOutcome) {
    let mut extra_gaps = Vec::new();
    let mut head_exec_failed = false;
    let mut head_facts = match ctx.run_and_import(SourceSide::Head) {
        Ok((ran, facts)) => {
            out.browser_artifacts.extend(ran.artifacts);
            Some(facts)
        }
        Err(err) => {
            let gap_code = match &err {
                SideError::Execution(_) => {
                    head_exec_failed = true;
                    "EXECUTION_FAILED"
                }
                SideError::Parse(_) => "CI_REPORT_MALFORMED",
            };
            out.gaps.push(ctx.gap(gap_code, err.detail().to_owned()));
            extra_gaps.push(ComparisonGap {
                code: err.gap_code(SourceSide::Head),
                observation_id: None,
                detail: err.detail().to_owned(),
            });
            None
        }
    };

    if !ctx.profile.compare_base {
        if let Some(head) = head_facts {
            out.facts.push(head);
        }

        return;
    }

    if head_exec_failed {
        let comparison = compare_observations(&CompareInput {
            base: None,
            head: None,
            base_evidence_id: None,
            head_evidence_id: None,
            extra_gaps: &extra_gaps,
            bounds: &DiffBounds::default(),
            redactor: ctx.redactor,
        });
        out.comparisons.push(comparison);
        return;
    }

    let base_facts = match ctx.run_and_import(SourceSide::DiffBase) {
        Ok((ran, base)) => {
            out.browser_artifacts.extend(ran.artifacts);
            if let Some(head) = head_facts.as_mut() {
                head.limitations
                    .extend(ran.exit.map(|e| format!("BASE: {e}")));
                if ran.left_out > 0 {
                    head.limitations.push(format!(
                        "BASE: {} paths of the diff base were not in the check's workspace",
                        ran.left_out
                    ));
                }

                head.limitations.extend(differs(&base.tests, &head.tests));
            }

            Some(base)
        }
        Err(err) => {
            if let Some(head) = head_facts.as_mut() {
                head.limitations.push(format!(
                    "BASE_NOT_RUN: {}; head outcomes are not compared",
                    err.detail()
                ));
            }

            extra_gaps.push(ComparisonGap {
                code: err.gap_code(SourceSide::DiffBase),
                observation_id: None,
                detail: err.detail().to_owned(),
            });
            None
        }
    };

    let base_ev = base_facts.as_ref().map(CiFacts::evidence_id);
    let head_ev = head_facts.as_ref().map(CiFacts::evidence_id);
    let comparison = compare_observations(&CompareInput {
        base: base_facts
            .as_ref()
            .and_then(|f| f.runtime_observations.as_deref()),
        head: head_facts
            .as_ref()
            .and_then(|f| f.runtime_observations.as_deref()),
        base_evidence_id: base_ev,
        head_evidence_id: head_ev,
        extra_gaps: &extra_gaps,
        bounds: &DiffBounds::default(),
        redactor: ctx.redactor,
    });
    out.comparisons.push(comparison);

    if let Some(head) = head_facts {
        out.facts.push(head);
    }

    if let Some(base) = base_facts {
        out.facts.push(base);
    }
}

/// Head outcomes whose status on the diff base was different, by suite and name.
pub(super) fn differs(base: &[CiTest], head: &[CiTest]) -> Vec<String> {
    head.iter()
        .filter_map(|h| {
            let b = base
                .iter()
                .find(|b| b.suite == h.suite && b.name == h.name)?;
            (b.status != h.status).then(|| {
                format!(
                    "BASE_DIFFERS: {}/{} is {:?} on the diff base and {:?} on the head",
                    h.suite, h.name, b.status, h.status
                )
            })
        })
        .collect()
}
