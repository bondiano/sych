//! Isolated Playwright browser scenario executor (`#371`).
//!
//! Validates loopback origin and path allowlists before spawning an isolated headless Chromium
//! runner with a cleared environment, fresh incognito browser context per round, pinned viewport/
//! locale/timezone, off-origin request & redirect blocking, sensitive input masking, and strict
//! artifact redaction or omission. Non-browser profiles never invoke this module and require no
//! browser installation.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use sych_core::runtime_obs::{ObservedArtifact, ObservedEvent, ScalarValue, ScenarioObservation};
use sych_core::typed_checks::{
    BrowserCheckPolicy, BrowserCheckSpec, TypedCheckGap, TypedCheckGapCode, origin_matches_allowed,
    validate_browser_origin,
};
use sych_core::{Redactor, SourceSide};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::timeout;

use super::super::runner::CapturedArtifact;
use super::browser_artifacts::{
    ArtifactContext, RunnerArtifact, collect_sensitive_values, json_to_clean_scalar,
    process_artifact, scrub_text,
};

const PLAYWRIGHT_RUNNER_MJS: &str = include_str!("playwright_runner.mjs");
const PLAYWRIGHT_STEPS_MJS: &str = include_str!("playwright_steps.mjs");
const SAFE_ENV_KEYS: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "NIX_LD",
    "NIX_LD_LIBRARY_PATH",
    "LD_LIBRARY_PATH",
    "FONTCONFIG_PATH",
    "FONTCONFIG_FILE",
];

/// Runtime configuration passed to [`execute_browser_check`] inside one isolated round.
#[derive(Debug, Default, Clone, Copy)]
pub struct BrowserRuntimeConfig<'a> {
    /// Loopback fixture origin for this round (overrides `BrowserCheckSpec::origin`).
    pub origin: Option<&'a str>,
    /// Reviewed side (`DiffBase` or `Head`), used to namespace stored artifact roles cleanly.
    pub side: Option<SourceSide>,
    /// Optional 1-based round number, used to keep per-round artifact roles distinct.
    pub round: Option<u32>,
    /// Optional deterministic scenario seed recorded for observability.
    pub seed: Option<&'a str>,
    /// Optional explicit Node binary path (defaults to `node` on `PATH`).
    pub node_bin: Option<&'a Path>,
    /// Optional explicit path to `playwright-core/index.mjs`.
    pub playwright_core_path: Option<&'a Path>,
    /// Optional explicit Chromium executable path (overrides `PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH`).
    pub browser_executable: Option<&'a Path>,
}

/// Output of executing one validated [`BrowserCheckSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserCheckExecution {
    pub observation: ScenarioObservation,
    pub artifacts_meta: Vec<ObservedArtifact>,
    pub captured_artifacts: Vec<CapturedArtifact>,
}

#[derive(Deserialize)]
struct RunnerResponse {
    ok: bool,
    #[serde(default)]
    gap_code: Option<String>,
    #[serde(default)]
    gap_detail: Option<String>,
    #[serde(default)]
    passed: bool,
    #[serde(default)]
    steps_completed: i64,
    #[serde(default)]
    total_steps: i64,
    #[serde(default)]
    final_path: Option<String>,
    #[serde(default)]
    first_divergent: Option<RunnerDivergent>,
    #[serde(default)]
    blocked_off_origin_subresources: i64,
    #[serde(default)]
    saw_secret_material: bool,
    #[serde(default)]
    events: Vec<RunnerEvent>,
    #[serde(default)]
    artifacts: Vec<RunnerArtifact>,
}

#[derive(Deserialize)]
struct RunnerDivergent {
    step: String,
    expected: String,
    observed: String,
}

#[derive(Deserialize)]
struct RunnerEvent {
    name: String,
    #[serde(default)]
    attributes: BTreeMap<String, Value>,
}

/// Executes one validated [`BrowserCheckSpec`] inside an isolated headless Playwright process.
///
/// # Errors
/// Returns an explicit [`TypedCheckGap`] on policy refusal, off-origin redirect, unavailable
/// browser/runtime, timeout, or malformed runner output.
pub async fn execute_browser_check(
    spec: &BrowserCheckSpec,
    policy: &BrowserCheckPolicy,
    runtime: BrowserRuntimeConfig<'_>,
    redactor: &Redactor,
) -> Result<BrowserCheckExecution, TypedCheckGap> {
    let gap = |code: TypedCheckGapCode, detail: String| TypedCheckGap {
        check_id: spec.id.clone(),
        code,
        detail,
    };
    let sensitive_values = collect_sensitive_values(&spec.steps);

    let effective_origin = resolve_effective_origin(runtime.origin, spec, policy)
        .map_err(|why| gap(TypedCheckGapCode::Refused, why))?;

    let mut allowed_origins = policy.allowed_origins.clone();
    if !allowed_origins.iter().any(|a| a == &effective_origin) {
        allowed_origins.push(effective_origin.clone());
    }

    let (temp_dir, artifacts_dir, runner_script, payload_bytes) =
        stage_browser_payload(spec, policy, runtime, &effective_origin, &allowed_origins)?;

    let node_bin = runtime.node_bin.unwrap_or_else(|| Path::new("node"));
    let stdout = run_isolated_node_runner(
        node_bin,
        &runner_script,
        temp_dir.path(),
        &payload_bytes,
        policy.timeout_ms,
        &spec.id,
    )
    .await?;

    let parsed: RunnerResponse = serde_json::from_slice(&stdout).map_err(|e| {
        let preview = scrub_text(
            redactor,
            &sensitive_values,
            "runner_output",
            &String::from_utf8_lossy(&stdout),
        );
        gap(
            TypedCheckGapCode::InvalidResult,
            format!("malformed Playwright runner output ({e}): {preview}"),
        )
    })?;

    if !parsed.ok {
        let code = parse_gap_code(parsed.gap_code.as_deref());
        let detail = scrub_text(
            redactor,
            &sensitive_values,
            "gap_detail",
            parsed
                .gap_detail
                .as_deref()
                .unwrap_or("browser check failed"),
        );
        return Err(gap(code, detail));
    }

    Ok(build_execution_output(
        spec,
        policy,
        runtime,
        &artifacts_dir,
        parsed,
        &sensitive_values,
        redactor,
    ))
}

fn stage_browser_payload(
    spec: &BrowserCheckSpec,
    policy: &BrowserCheckPolicy,
    runtime: BrowserRuntimeConfig<'_>,
    effective_origin: &str,
    allowed_origins: &[String],
) -> Result<(tempfile::TempDir, PathBuf, PathBuf, Vec<u8>), TypedCheckGap> {
    let gap = |code: TypedCheckGapCode, detail: String| TypedCheckGap {
        check_id: spec.id.clone(),
        code,
        detail,
    };
    let playwright_core = resolve_playwright_core(runtime.playwright_core_path);
    let browser_exe = resolve_browser_executable(runtime.browser_executable);
    if let Some(explicit) = runtime.browser_executable
        && !explicit.is_file()
    {
        return Err(gap(
            TypedCheckGapCode::BrowserUnavailable,
            format!(
                "configured Chromium executable does not exist: {}",
                explicit.display()
            ),
        ));
    }

    let temp_dir = tempfile::tempdir().map_err(|e| {
        gap(
            TypedCheckGapCode::BrowserUnavailable,
            format!("failed to create browser temp dir: {e}"),
        )
    })?;
    let artifacts_dir = temp_dir.path().join("artifacts");
    fs::create_dir(&artifacts_dir).map_err(|e| {
        gap(
            TypedCheckGapCode::BrowserUnavailable,
            format!("failed to create artifacts dir: {e}"),
        )
    })?;
    let runner_script = temp_dir.path().join("playwright_runner.mjs");
    fs::write(&runner_script, PLAYWRIGHT_RUNNER_MJS).map_err(|e| {
        gap(
            TypedCheckGapCode::BrowserUnavailable,
            format!("failed to stage Playwright runner script: {e}"),
        )
    })?;
    let steps_script = temp_dir.path().join("playwright_steps.mjs");
    fs::write(&steps_script, PLAYWRIGHT_STEPS_MJS).map_err(|e| {
        gap(
            TypedCheckGapCode::BrowserUnavailable,
            format!("failed to stage Playwright steps script: {e}"),
        )
    })?;

    let payload = json!({
        "origin": effective_origin,
        "allowed_origins": allowed_origins,
        "allowed_path_prefixes": policy.allowed_path_prefixes,
        "viewport": policy.viewport,
        "locale": policy.locale,
        "timezone": policy.timezone,
        "seed": runtime.seed,
        "timeout_ms": policy.timeout_ms,
        "max_output_bytes": policy.max_output_bytes,
        "max_artifact_bytes": policy.max_artifact_bytes,
        "capture_screenshots": policy.capture_screenshots,
        "capture_trace": policy.capture_trace,
        "mask_selectors": policy.mask_selectors,
        "artifacts_dir": artifacts_dir.display().to_string(),
        "check_id": spec.id,
        "executable_path": browser_exe.as_ref().map(|p| p.display().to_string()),
        "playwright_core_path": playwright_core.as_ref().map(|p| p.display().to_string()),
        "steps": spec.steps,
    });
    let payload_bytes = serde_json::to_vec(&payload).map_err(|e| {
        gap(
            TypedCheckGapCode::InvalidResult,
            format!("failed to serialize browser check payload: {e}"),
        )
    })?;
    Ok((temp_dir, artifacts_dir, runner_script, payload_bytes))
}

async fn run_isolated_node_runner(
    node_bin: &Path,
    runner_script: &Path,
    temp_root: &Path,
    payload: &[u8],
    timeout_ms: u32,
    check_id: &str,
) -> Result<Vec<u8>, TypedCheckGap> {
    let gap = |code: TypedCheckGapCode, detail: String| TypedCheckGap {
        check_id: check_id.to_owned(),
        code,
        detail,
    };
    let mut cmd = Command::new(node_bin);
    cmd.arg(runner_script)
        .current_dir(temp_root)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in SAFE_ENV_KEYS {
        if let Ok(val) = env::var(key) {
            cmd.env(key, val);
        }
    }
    cmd.env("HOME", temp_root);
    cmd.env("TMPDIR", temp_root);
    cmd.env("XDG_CACHE_HOME", temp_root);

    let mut child = cmd.spawn().map_err(|e| {
        gap(
            TypedCheckGapCode::BrowserUnavailable,
            format!("failed to spawn Node Playwright runner: {e}"),
        )
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload).await.map_err(|e| {
            gap(
                TypedCheckGapCode::BrowserUnavailable,
                format!("failed to write browser check input: {e}"),
            )
        })?;
        drop(stdin);
    }

    let hard_timeout = Duration::from_millis(u64::from(timeout_ms).saturating_add(10_000));
    let output = match timeout(hard_timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return Err(gap(
                TypedCheckGapCode::BrowserUnavailable,
                format!("Playwright runner process failed: {e}"),
            ));
        }
        Err(_) => {
            return Err(gap(
                TypedCheckGapCode::Timeout,
                format!("browser check exceeded hard timeout ({timeout_ms} ms)"),
            ));
        }
    };

    if output.stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(gap(
            TypedCheckGapCode::BrowserUnavailable,
            format!(
                "Playwright runner exited ({}) with no output: {}",
                output.status,
                stderr.trim()
            ),
        ));
    }

    Ok(output.stdout)
}

fn build_execution_output(
    spec: &BrowserCheckSpec,
    policy: &BrowserCheckPolicy,
    runtime: BrowserRuntimeConfig<'_>,
    artifacts_dir: &Path,
    parsed: RunnerResponse,
    sensitive_values: &[String],
    redactor: &Redactor,
) -> BrowserCheckExecution {
    let side = runtime.side.unwrap_or(SourceSide::Head);
    let mut scalars = build_browser_scalars(policy, &parsed, sensitive_values, redactor);
    let events: Vec<ObservedEvent> = parsed
        .events
        .into_iter()
        .map(|ev| ObservedEvent {
            name: scrub_text(redactor, sensitive_values, "event", &ev.name),
            attributes: ev
                .attributes
                .into_iter()
                .map(|(k, v)| {
                    let clean_k = scrub_text(redactor, sensitive_values, "key", &k);
                    let clean_v = json_to_clean_scalar(&v, &clean_k, sensitive_values, redactor);
                    (clean_k, clean_v)
                })
                .collect(),
        })
        .collect();

    let mut artifacts_meta = Vec::new();
    let mut captured_artifacts = Vec::new();
    let artifact_ctx = ArtifactContext {
        spec,
        policy,
        side,
        round: runtime.round,
        artifacts_dir,
        saw_sensitive: parsed.saw_secret_material || !sensitive_values.is_empty(),
        sensitive_values,
        redactor,
    };

    for raw in &parsed.artifacts {
        process_artifact(
            raw,
            &artifact_ctx,
            &mut scalars,
            &mut artifacts_meta,
            &mut captured_artifacts,
        );
    }

    BrowserCheckExecution {
        observation: ScenarioObservation {
            id: spec.id.clone(),
            scalars,
            events,
            exit_code: Some(i32::from(!parsed.passed)),
            truncated: false,
            truncation_notes: Vec::new(),
        },
        artifacts_meta,
        captured_artifacts,
    }
}

fn build_browser_scalars(
    policy: &BrowserCheckPolicy,
    parsed: &RunnerResponse,
    sensitive_values: &[String],
    redactor: &Redactor,
) -> BTreeMap<String, ScalarValue> {
    let mut scalars = BTreeMap::new();
    scalars.insert("browser.passed".into(), ScalarValue::Bool(parsed.passed));
    scalars.insert(
        "browser.steps_completed".into(),
        ScalarValue::Integer(parsed.steps_completed),
    );
    scalars.insert(
        "browser.total_steps".into(),
        ScalarValue::Integer(parsed.total_steps),
    );
    scalars.insert(
        "browser.viewport".into(),
        ScalarValue::Text(format!(
            "{}x{}",
            policy.viewport.width, policy.viewport.height
        )),
    );
    scalars.insert(
        "browser.locale".into(),
        ScalarValue::Text(policy.locale.clone()),
    );
    scalars.insert(
        "browser.timezone".into(),
        ScalarValue::Text(policy.timezone.clone()),
    );
    if let Some(path) = &parsed.final_path {
        scalars.insert(
            "browser.final_path".into(),
            ScalarValue::Text(scrub_text(redactor, sensitive_values, "final_path", path)),
        );
    }

    if parsed.blocked_off_origin_subresources > 0 {
        scalars.insert(
            "browser.blocked_off_origin_subresources".into(),
            ScalarValue::Integer(parsed.blocked_off_origin_subresources),
        );
    }

    if let Some(div) = &parsed.first_divergent {
        scalars.insert(
            "browser.first_divergent_step".into(),
            ScalarValue::Text(scrub_text(redactor, sensitive_values, "step", &div.step)),
        );
        scalars.insert(
            "browser.first_divergent_expected".into(),
            ScalarValue::Text(scrub_text(
                redactor,
                sensitive_values,
                "expected",
                &div.expected,
            )),
        );
        scalars.insert(
            "browser.first_divergent_observed".into(),
            ScalarValue::Text(scrub_text(
                redactor,
                sensitive_values,
                "observed",
                &div.observed,
            )),
        );
    }

    scalars
}

fn resolve_effective_origin(
    runtime_origin: Option<&str>,
    spec: &BrowserCheckSpec,
    policy: &BrowserCheckPolicy,
) -> Result<String, String> {
    let candidate = runtime_origin
        .or(spec.origin.as_deref())
        .or_else(|| policy.allowed_origins.first().map(String::as_str))
        .ok_or_else(|| "no loopback fixture origin is available".to_owned())?;
    validate_browser_origin(candidate)?;
    if !policy
        .allowed_origins
        .iter()
        .any(|allowed| origin_matches_allowed(candidate, allowed))
    {
        return Err(format!(
            "origin `{candidate}` is not approved by browser.allowed_origins"
        ));
    }

    Ok(candidate.trim_end_matches('/').to_owned())
}

fn parse_gap_code(raw: Option<&str>) -> TypedCheckGapCode {
    match raw {
        Some("REFUSED") => TypedCheckGapCode::Refused,
        Some("OFF_ORIGIN_REDIRECT") => TypedCheckGapCode::OffOriginRedirect,
        Some("TIMEOUT") => TypedCheckGapCode::Timeout,
        Some("UNREACHABLE_FIXTURE") => TypedCheckGapCode::UnreachableFixture,
        Some("INVALID_RESULT") => TypedCheckGapCode::InvalidResult,
        _ => TypedCheckGapCode::BrowserUnavailable,
    }
}

fn resolve_playwright_core(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }

    if let Ok(p) = env::var("SYCH_PLAYWRIGHT_CORE_PATH") {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }

    if let Ok(node_path) = env::var("NODE_PATH") {
        for entry in env::split_paths(&node_path) {
            let cand = entry.join("playwright-core/index.mjs");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    let manifest_cand = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/node_modules/playwright-core/index.mjs");
    if manifest_cand.is_file() {
        return Some(manifest_cand);
    }

    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors() {
            let cand = ancestor.join("web/node_modules/playwright-core/index.mjs");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    let global_cand = PathBuf::from("/usr/local/lib/node_modules/playwright-core/index.mjs");
    global_cand.is_file().then_some(global_cand)
}

fn resolve_browser_executable(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }

    for var in ["PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH", "CHROME_BIN"] {
        if let Ok(p) = env::var(var) {
            let path = PathBuf::from(p);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    None
}
