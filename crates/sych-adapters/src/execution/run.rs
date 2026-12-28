//! Single-profile execution over `HEAD` and optional `DIFF_BASE`, binding structured
//! observation identities authoritatively and comparing sides cleanly.

use std::sync::atomic::AtomicBool;

use sych_core::config::{CheckRequest, Execution, ExecutionProfile};
use sych_core::invariants::FocusedTestSpec;
use sych_core::runtime_dispatch::verify_comparable_environments;
use sych_core::runtime_env::EnvironmentRecipe;
use sych_core::runtime_obs::{
    CompareInput, ComparisonGap, ComparisonGapCode, DiffBounds, RuntimeObservationReport,
    compare_observations,
};
use sych_core::typed_checks::TypedCheckPlan;
use sych_core::{
    CiFacts, CiFormat, CiGap, EnvironmentId, GitObjectId, Redactor, Sha256Digest, SourceSide,
    canonical_sha256, neutralize_prose, sha256,
};

use crate::ci::{self, ImportOptions};
use crate::git::LocalSnapshot;

use super::dispatch::classify_dispatch_gap;
use super::env_prepare::{load_approved_recipe, resolve_environment_spec};
use super::repeated::{drive_rounds, uses_repeated_stability};
use super::runner::{
    IsolatedRunner, ProfileRunOutcome, SideRunOutput, SideRunRequest, differs, run_unreported,
    side_manifest,
};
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
    pub(super) recipe: Option<EnvironmentRecipe>,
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

    fn side_environment_digest(&self, side: SourceSide) -> Result<Sha256Digest, SideError> {
        let Some(recipe) = self.recipe.as_ref() else {
            return Ok(self.environment_digest.clone());
        };
        let spec =
            resolve_environment_spec(self.snapshot, side, recipe, self.profile_name, self.profile)
                .map_err(SideError::Execution)?;
        Ok(spec.environment_id().0)
    }

    fn side_env(
        &self,
        side: SourceSide,
        commit_oid: &GitObjectId,
        env_digest: &Sha256Digest,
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
            ("SYCH_OBSERVATION_ENV_DIGEST".into(), env_digest.to_string()),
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
        let env_digest = self.side_environment_digest(side)?;
        let env = self.side_env(side, commit_oid, &env_digest, round);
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
        let manifest = side_manifest(
            self.snapshot,
            self.profile,
            self.argv,
            self.label,
            side,
            round,
        );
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
            bind_authoritative_identity(self, side, commit_oid, &env_digest, &report_name, obs);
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
    env_digest: &Sha256Digest,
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
    let combined_env = (env_digest, &report.identity.environment_digest);
    report.identity.environment_digest = canonical_sha256(&combined_env)
        .unwrap_or_else(|_| sha256(env_digest.to_string().as_bytes()));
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

    let recipe = match profile.environment_recipe.as_deref() {
        Some(recipe_name) => match load_approved_recipe(snapshot, recipe_name, name, execution) {
            Ok(r) => Some(r),
            Err(detail) => {
                let code = classify_dispatch_gap(&detail)
                    .map_or("ENVIRONMENT_SETUP_FAILED", |c| c.as_str());
                out.gaps.push(make_gap(code, detail));
                return out;
            }
        },
        None => None,
    };

    let Some(format) = profile.report else {
        run_unreported(
            snapshot,
            name,
            profile,
            &argv,
            &label,
            spec,
            static_plan.as_ref(),
            runner,
            cancel,
            &mut out,
        );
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
        recipe,
        spec,
        typed_checks: static_plan.as_ref(),
        redactor,
        runner,
        cancel,
    };
    dispatch_mode(&ctx, &mut out);
    out
}

fn dispatch_mode(ctx: &RunContext<'_>, out: &mut ProfileRunOutcome) {
    if uses_repeated_stability(ctx.profile, ctx.format)
        && let Some(policy) = ctx.profile.stability.as_ref()
    {
        let repeated = drive_rounds(ctx, policy, &ctx.profile.expectations);
        if let Some(cmp) = repeated.decision.comparison.clone() {
            out.comparisons.push(cmp);
        }

        out.facts.extend(repeated.facts);
        out.gaps.extend(repeated.gaps);
        out.browser_artifacts.extend(repeated.browser_artifacts);
        out.decisions.push(repeated.decision);
        out.sequences.push(repeated.sequence);
    } else if ctx.structured {
        run_structured(ctx, out);
    } else {
        run_legacy(ctx, out);
    }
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
            let code = classify_dispatch_gap(&e).map_or("EXECUTION_FAILED", |c| c.as_str());
            out.gaps.push(ctx.gap(code, e));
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
                SideError::Execution(detail) => {
                    head_exec_failed = true;
                    classify_dispatch_gap(detail).map_or("EXECUTION_FAILED", |c| c.as_str())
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

    finalize_structured_comparison(ctx, base_facts, head_facts, &extra_gaps, out);
}

fn finalize_structured_comparison(
    ctx: &RunContext<'_>,
    base_facts: Option<CiFacts>,
    head_facts: Option<CiFacts>,
    extra_gaps: &[ComparisonGap],
    out: &mut ProfileRunOutcome,
) {
    let base_ev = base_facts.as_ref().map(CiFacts::evidence_id);
    let head_ev = head_facts.as_ref().map(CiFacts::evidence_id);
    if let (Some(b_obs), Some(h_obs)) = (
        base_facts
            .as_ref()
            .and_then(|f| f.runtime_observations.as_deref()),
        head_facts
            .as_ref()
            .and_then(|f| f.runtime_observations.as_deref()),
    ) && let Err(incompat_gap) = verify_comparable_environments(
        &EnvironmentId(b_obs.identity.environment_digest.clone()),
        &EnvironmentId(h_obs.identity.environment_digest.clone()),
        ctx.label,
    ) {
        out.gaps.push(incompat_gap);
    }

    let comparison = compare_observations(&CompareInput {
        base: base_facts
            .as_ref()
            .and_then(|f| f.runtime_observations.as_deref()),
        head: head_facts
            .as_ref()
            .and_then(|f| f.runtime_observations.as_deref()),
        base_evidence_id: base_ev,
        head_evidence_id: head_ev,
        extra_gaps,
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
