//! Targeted checks: off by default. When an admin enables it, a
//! command comes only from an approved profile, an absolute executable with arguments that
//! are literals or a choice from a closed list; neither the model nor the repository writes
//! a command line. This module is the authorization boundary; the docker runner is
//! `sych_adapters::execution`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::CiFormat;
use crate::runtime_decision::{ComparisonPolicy, RuntimeExpectation};
use crate::runtime_env::is_valid_recipe_name;
use crate::typed_checks::TypedChecksProfile;

use super::RemoteDispatchSettings;

/// One argument of a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ProfileArg {
    Literal(String),
    /// Filled from a request parameter, which must be one of `one_of`.
    Choice {
        param: String,
        one_of: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionProfile {
    /// The docker image it runs in, pinned by digest (`…@sha256:…`); docker is the only backend.
    pub image: String,
    /// Absolute path inside the image; no lookup in `PATH`.
    pub executable: String,
    #[serde(default)]
    pub args: Vec<ProfileArg>,
    pub timeout_seconds: u32,
    /// Format of what the command prints on stdout; imported like a CI report of the head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<CiFormat>,
    #[serde(default = "memory_mb")]
    pub memory_mb: u32,
    /// CPU share in thousandths of a core.
    #[serde(default = "cpu_millis")]
    pub cpu_millis: u32,
    #[serde(default = "pids")]
    pub pids: u32,
    /// Also run on the diff base and name every outcome that differs on the head, so a
    /// failure/retry/cancel trace shows what the change broke rather than what was broken.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compare_base: bool,
    /// Opt-in structured runtime observations (named scalars and ordered events) bound to each
    /// side's commit and compared in `sych-core`. Omitted when false to keep existing configs
    /// and policy hashes identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub structured_observations: bool,
    /// Optional deterministic seed passed as `SYCH_OBSERVATION_SEED` to structured fixtures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    /// Optional multi-round stability comparison policy (`#368`); enables repeated rounds with
    /// regression vs flaky vs pre-existing classification. Omitted when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stability: Option<ComparisonPolicy>,
    /// Optional explicit assertions evaluated across stable rounds to prove regressions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expectations: Vec<RuntimeExpectation>,
    /// Optional closed policy and checks for typed HTTP, read-only SQL, and functional checks (`#369`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed_checks: Option<TypedChecksProfile>,
    /// Optional approved target-branch environment recipe name under `.sych/environments/<name>.yaml` (`#372`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_recipe: Option<String>,
    /// Optional execution platform (e.g. `linux/amd64`) matched against worker capabilities (`#372`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

const fn memory_mb() -> u32 {
    2048
}

const fn cpu_millis() -> u32 {
    2000
}

const fn pids() -> u32 {
    512
}

/// A requested run of one allowed profile with its parameters; `Execution::command` still
/// decides whether it runs and what its argv is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckRequest {
    pub profile: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

impl CheckRequest {
    /// The check's identity in facts and gaps: the profile, with its parameters as JSON when
    /// given, so distinct parameter maps stay distinct runs whatever their values contain.
    pub fn label(&self) -> String {
        if self.params.is_empty() {
            return self.profile.clone();
        }

        let params = serde_json::to_string(&self.params).expect("a string map serializes");
        format!("{}{params}", self.profile)
    }

    /// `PROFILE[:param=value,...]`, the CLI form.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (profile, rest) = text.split_once(':').unwrap_or((text, ""));
        if profile.is_empty() {
            return Err(format!("`{text}` names no profile"));
        }

        let params = rest
            .split(',')
            .filter(|p| !p.is_empty())
            .map(|p| {
                p.split_once('=')
                    .filter(|(k, _)| !k.is_empty())
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .ok_or_else(|| format!("`{p}` is not `param=value`"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            profile: profile.to_owned(),
            params,
        })
    }
}

/// Default maximum relevant kept checks replayed per review when unset.
pub const DEFAULT_MAX_KEPT_CHECKS_PER_REVIEW: u32 = 5;
/// Default wall-clock budget in seconds across all kept checks in one review when unset.
pub const DEFAULT_MAX_KEPT_CHECK_SECONDS: u32 = 180;

/// Repository code execution; off unless the server explicitly allows profiles.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Execution {
    pub enabled: bool,
    pub allowed_profiles: Vec<String>,
    /// Skipped when empty, so configs without profiles keep their hash.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, ExecutionProfile>,
    /// Optional cap on relevant kept regression checks replayed per review (`#362`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_kept_checks_per_review: Option<u32>,
    /// Optional total wall-clock budget in seconds across kept checks in one review (`#362`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_kept_check_seconds: Option<u32>,
    /// Optional isolated worker pool dispatch settings (`#372`). Omitted when unset so existing
    /// policy snapshot hashes do not change when remote execution is disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_dispatch: Option<Box<RemoteDispatchSettings>>,
}

impl Execution {
    /// Effective per-review cap on replayed kept checks.
    #[must_use]
    pub fn effective_max_kept_checks(&self) -> u32 {
        self.max_kept_checks_per_review
            .unwrap_or(DEFAULT_MAX_KEPT_CHECKS_PER_REVIEW)
    }

    /// Effective total kept-check wall-clock budget in seconds.
    #[must_use]
    pub fn effective_max_kept_check_seconds(&self) -> u32 {
        self.max_kept_check_seconds
            .unwrap_or(DEFAULT_MAX_KEPT_CHECK_SECONDS)
    }
}

/// Why a targeted check did not run; recorded as such, never as a passed check.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExecutionRefused {
    #[error("execution is disabled on this server")]
    Disabled,
    #[error("profile `{0}` is not allowed")]
    NotAllowed(String),
    #[error("parameter `{0}` is missing")]
    Missing(String),
    #[error("parameter `{param}` value `{value}` is not one of the profile's choices")]
    Invalid { param: String, value: String },
}

/// `name@sha256:<64 lowercase hex>`, nothing after the digest.
fn pinned(image: &str) -> bool {
    image.split_once("@sha256:").is_some_and(|(name, digest)| {
        !name.is_empty()
            && digest.len() == 64
            && digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

impl Execution {
    /// The argv of an allowed profile with checked parameters; parameters a profile does not
    /// name are ignored, so a request cannot add arguments.
    pub fn command(
        &self,
        profile: &str,
        params: &BTreeMap<String, String>,
    ) -> Result<Vec<String>, ExecutionRefused> {
        if !self.enabled {
            return Err(ExecutionRefused::Disabled);
        }

        let p = self
            .profiles
            .get(profile)
            .filter(|_| self.allowed_profiles.iter().any(|a| a == profile))
            .ok_or_else(|| ExecutionRefused::NotAllowed(profile.to_owned()))?;
        let mut argv = vec![p.executable.clone()];
        for arg in &p.args {
            argv.push(match arg {
                ProfileArg::Literal(s) => s.clone(),
                ProfileArg::Choice { param, one_of } => {
                    let value = params
                        .get(param)
                        .ok_or_else(|| ExecutionRefused::Missing(param.clone()))?;
                    if !one_of.contains(value) {
                        return Err(ExecutionRefused::Invalid {
                            param: param.clone(),
                            value: value.clone(),
                        });
                    }

                    value.clone()
                }
            });
        }
        Ok(argv)
    }

    /// Config problems as `(field, message)`.
    pub fn problems(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if self.enabled && self.allowed_profiles.is_empty() {
            out.push((
                "execution.allowed_profiles".to_owned(),
                "enabled execution needs at least one admin-approved profile".into(),
            ));
        }

        if self.max_kept_checks_per_review == Some(0) {
            out.push((
                "execution.max_kept_checks_per_review".to_owned(),
                "must be greater than zero when set".into(),
            ));
        }

        if self.max_kept_check_seconds == Some(0) {
            out.push((
                "execution.max_kept_check_seconds".to_owned(),
                "must be greater than zero when set".into(),
            ));
        }

        if let Some(remote) = &self.remote_dispatch {
            remote.problems(&mut out);
        }

        for name in &self.allowed_profiles {
            if !self.profiles.contains_key(name) {
                out.push((
                    format!("execution.allowed_profiles.{name}"),
                    "names a profile that is not defined".into(),
                ));
            }
        }
        for (name, p) in &self.profiles {
            profile_problems(name, p, &mut out);
        }
        out
    }
}

fn profile_problems(name: &str, p: &ExecutionProfile, out: &mut Vec<(String, String)>) {
    if !pinned(&p.image) {
        out.push((
            format!("execution.profiles.{name}.image"),
            "must be pinned by digest (image@sha256:…)".into(),
        ));
    }

    if !p.executable.starts_with('/') {
        out.push((
            format!("execution.profiles.{name}.executable"),
            "must be an absolute path".into(),
        ));
    }

    // Docker reads a zero limit as no limit at all.
    if [p.memory_mb, p.cpu_millis, p.pids].contains(&0) {
        out.push((
            format!("execution.profiles.{name}"),
            "memory_mb, cpu_millis and pids must be greater than zero".into(),
        ));
    }

    if p.compare_base && p.report.is_none() {
        out.push((
            format!("execution.profiles.{name}.compare_base"),
            "needs a report to compare".into(),
        ));
    }

    if p.structured_observations
        && !matches!(
            p.report,
            Some(CiFormat::SychManifest | CiFormat::RuntimeObservation)
        )
    {
        out.push((
            format!("execution.profiles.{name}.structured_observations"),
            "requires report to be sych_manifest or runtime_observation".into(),
        ));
    }

    if p.seed.as_deref().is_some_and(|s| s.trim().is_empty()) {
        out.push((
            format!("execution.profiles.{name}.seed"),
            "must not be empty when set".into(),
        ));
    }

    if let Some(stability) = &p.stability {
        if !p.compare_base || !p.structured_observations {
            out.push((
                format!("execution.profiles.{name}.stability"),
                "requires compare_base: true and structured_observations: true".into(),
            ));
        }

        for (field, msg) in stability.problems() {
            out.push((
                format!("execution.profiles.{name}.stability.{field}"),
                msg.into(),
            ));
        }
    }

    if let Some(typed) = &p.typed_checks {
        if !p.structured_observations
            || !matches!(
                p.report,
                Some(CiFormat::SychManifest | CiFormat::RuntimeObservation)
            )
        {
            out.push((
                format!("execution.profiles.{name}.typed_checks"),
                "requires structured_observations: true and report: runtime_observation or sych_manifest"
                    .into(),
            ));
        }

        for (sub, msg) in typed.problems(p.timeout_seconds) {
            let path = if sub.is_empty() {
                format!("execution.profiles.{name}.typed_checks")
            } else {
                format!("execution.profiles.{name}.typed_checks.{sub}")
            };
            out.push((path, msg));
        }
    }

    if p.timeout_seconds == 0 {
        out.push((
            format!("execution.profiles.{name}.timeout_seconds"),
            "must be greater than zero".into(),
        ));
    }

    if let Some(recipe) = &p.environment_recipe
        && !is_valid_recipe_name(recipe)
    {
        out.push((
            format!("execution.profiles.{name}.environment_recipe"),
            "must be a non-empty ASCII alphanumeric, `_`, or `-` recipe name".into(),
        ));
    }

    if p.platform.as_deref().is_some_and(|pl| pl.trim().is_empty()) {
        out.push((
            format!("execution.profiles.{name}.platform"),
            "must not be empty when set".into(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn execution(enabled: bool) -> Execution {
        let yaml = "enabled: true\nallowed_profiles: [go-test]\nprofiles:\n  go-test:\n    image: golang:1.26@sha256:0000000000000000000000000000000000000000000000000000000000000000\n    executable: /usr/local/go/bin/go\n    args: [test, {param: race, one_of: [-race, -count=1]}, ./...]\n    timeout_seconds: 300\n";
        Execution {
            enabled,
            ..serde_saphyr::from_str(yaml).expect("execution")
        }
    }

    fn params(race: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("race".to_owned(), race.to_owned())])
    }

    #[test]
    fn only_an_allowed_profile_with_listed_values_builds_a_command() {
        assert_eq!(
            execution(false).command("go-test", &params("-race")),
            Err(ExecutionRefused::Disabled)
        );
        let on = execution(true);
        assert_eq!(
            on.command("go-test", &params("-race")).expect("argv"),
            ["/usr/local/go/bin/go", "test", "-race", "./..."]
        );
        assert!(matches!(
            on.command("go-test", &params("-race; rm -rf /")),
            Err(ExecutionRefused::Invalid { .. })
        ));
        assert_eq!(
            on.command("sh", &params("-race")),
            Err(ExecutionRefused::NotAllowed("sh".into()))
        );
        assert_eq!(
            on.command("go-test", &BTreeMap::new()),
            Err(ExecutionRefused::Missing("race".into()))
        );
        assert!(on.problems().is_empty(), "{:?}", on.problems());
    }

    #[test]
    fn a_check_request_parses_its_cli_form() {
        assert_eq!(
            CheckRequest::parse("go-test:race=-race,tags=x=y").expect("check"),
            CheckRequest {
                profile: "go-test".into(),
                params: BTreeMap::from([
                    ("race".into(), "-race".into()),
                    ("tags".into(), "x=y".into()),
                ]),
            }
        );
        assert_eq!(
            CheckRequest::parse("go-test").expect("check").params,
            BTreeMap::new()
        );
        assert_eq!(
            CheckRequest::parse("go-test:race=-race,tags=x")
                .expect("check")
                .label(),
            r#"go-test{"race":"-race","tags":"x"}"#
        );
        let one = CheckRequest {
            profile: "p".into(),
            params: BTreeMap::from([("a".into(), "x,b=y".into())]),
        };
        let two = CheckRequest {
            profile: "p".into(),
            params: BTreeMap::from([("a".into(), "x".into()), ("b".into(), "y".into())]),
        };
        assert_ne!(one.label(), two.label(), "separators in values stay apart");
        assert_eq!(
            CheckRequest::parse("go-test").expect("check").label(),
            "go-test"
        );
        assert!(CheckRequest::parse(":race=-race").is_err());
        assert!(CheckRequest::parse("go-test:race").is_err());
        assert!(CheckRequest::parse("go-test:=x").is_err());
    }

    #[test]
    fn profiles_must_be_defined_absolute_and_bounded() {
        let mut e = execution(true);
        e.allowed_profiles.push("missing".into());
        e.profiles
            .get_mut("go-test")
            .map(|p| {
                p.image = "golang:1.26@sha256:latest".into();
                p.executable = "go".into();
                p.timeout_seconds = 0;
                p.pids = 0;
                p.compare_base = true;
            })
            .expect("profile");
        let fields: Vec<String> = e.problems().into_iter().map(|(f, _)| f).collect();
        assert_eq!(
            fields,
            [
                "execution.allowed_profiles.missing",
                "execution.profiles.go-test.image",
                "execution.profiles.go-test.executable",
                "execution.profiles.go-test",
                "execution.profiles.go-test.compare_base",
                "execution.profiles.go-test.timeout_seconds",
            ]
        );
    }

    #[test]
    fn disabled_remote_dispatch_omits_optional_fields_from_serialized_json() {
        let default_json = serde_json::to_value(Execution::default()).expect("serialize default");
        assert_eq!(
            default_json,
            serde_json::json!({"enabled": false, "allowed_profiles": []}),
            "existing policy snapshot hashes stay unchanged when remote dispatch is unset"
        );
        let profile = execution(true);
        let json = serde_json::to_value(&profile).expect("serialize profile");
        assert!(json.get("remote_dispatch").is_none());
        assert!(
            json["profiles"]["go-test"]
                .get("environment_recipe")
                .is_none()
        );
        assert!(json["profiles"]["go-test"].get("platform").is_none());
    }
}
