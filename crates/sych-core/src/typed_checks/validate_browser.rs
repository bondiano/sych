//! Pure configuration and scenario validation for browser checks (`#371`).

use std::collections::{BTreeMap, BTreeSet};

use super::helpers::{
    origin_matches_allowed, path_matches_prefix, validate_artifact_name, validate_browser_locale,
    validate_browser_origin, validate_browser_selector, validate_browser_timezone,
    validate_relative_path,
};
use super::{
    BrowserCheckPolicy, BrowserCheckSpec, BrowserStep, MAX_BROWSER_ARTIFACT_BYTES_CEILING,
    MAX_BROWSER_OUTPUT_BYTES_CEILING, MAX_BROWSER_STEPS_CEILING, MAX_BROWSER_VIEWPORT_DIM,
    MIN_BROWSER_VIEWPORT_DIM,
};

pub(super) fn validate_browser_policy(
    browser: &BrowserCheckPolicy,
    max_ms: u32,
    out: &mut Vec<(String, String)>,
) {
    if browser.allowed_origins.is_empty() {
        out.push((
            "browser.allowed_origins".into(),
            "must allow at least one loopback fixture origin".into(),
        ));
    }

    for (i, origin) in browser.allowed_origins.iter().enumerate() {
        if let Err(why) = validate_browser_origin(origin) {
            out.push((format!("browser.allowed_origins[{i}]"), why));
        }
    }

    if browser.allowed_path_prefixes.is_empty() {
        out.push((
            "browser.allowed_path_prefixes".into(),
            "must allow at least one relative path prefix starting with `/`".into(),
        ));
    }

    for (i, prefix) in browser.allowed_path_prefixes.iter().enumerate() {
        if let Err(why) = validate_relative_path(prefix) {
            out.push((format!("browser.allowed_path_prefixes[{i}]"), why));
        }
    }

    if !(MIN_BROWSER_VIEWPORT_DIM..=MAX_BROWSER_VIEWPORT_DIM).contains(&browser.viewport.width)
        || !(MIN_BROWSER_VIEWPORT_DIM..=MAX_BROWSER_VIEWPORT_DIM).contains(&browser.viewport.height)
    {
        out.push((
            "browser.viewport".into(),
            format!(
                "width and height must be between {MIN_BROWSER_VIEWPORT_DIM} and \
                 {MAX_BROWSER_VIEWPORT_DIM}"
            ),
        ));
    }

    if let Err(why) = validate_browser_locale(&browser.locale) {
        out.push(("browser.locale".into(), why));
    }

    if let Err(why) = validate_browser_timezone(&browser.timezone) {
        out.push(("browser.timezone".into(), why));
    }

    if browser.max_steps == 0 || browser.max_steps > MAX_BROWSER_STEPS_CEILING {
        out.push((
            "browser.max_steps".into(),
            format!("must be between 1 and {MAX_BROWSER_STEPS_CEILING}"),
        ));
    }

    if browser.timeout_ms == 0 || (max_ms > 0 && browser.timeout_ms > max_ms) {
        out.push((
            "browser.timeout_ms".into(),
            "must be > 0 and within profile timeout_seconds".into(),
        ));
    }

    if browser.max_output_bytes == 0 || browser.max_output_bytes > MAX_BROWSER_OUTPUT_BYTES_CEILING
    {
        out.push((
            "browser.max_output_bytes".into(),
            format!("must be between 1 and {MAX_BROWSER_OUTPUT_BYTES_CEILING}"),
        ));
    }

    if browser.max_artifact_bytes == 0
        || browser.max_artifact_bytes > MAX_BROWSER_ARTIFACT_BYTES_CEILING
    {
        out.push((
            "browser.max_artifact_bytes".into(),
            format!("must be between 1 and {MAX_BROWSER_ARTIFACT_BYTES_CEILING}"),
        ));
    }

    for (i, sel) in browser.mask_selectors.iter().enumerate() {
        if let Err(why) = validate_browser_selector(sel) {
            out.push((format!("browser.mask_selectors[{i}]"), why));
        }
    }
}

pub(super) fn validate_browser_spec(
    spec: &BrowserCheckSpec,
    policy: Option<&BrowserCheckPolicy>,
    errors: &mut Vec<String>,
) {
    let Some(policy) = policy else {
        errors.push(format!(
            "check `{}`: browser checks are not enabled on this profile",
            spec.id
        ));
        return;
    };

    if let Some(origin) = &spec.origin {
        if let Err(why) = validate_browser_origin(origin) {
            errors.push(format!("check `{}`: {why}", spec.id));
        } else if !policy
            .allowed_origins
            .iter()
            .any(|allowed| origin_matches_allowed(origin, allowed))
        {
            errors.push(format!(
                "check `{}`: origin `{origin}` is outside browser.allowed_origins",
                spec.id
            ));
        }
    }

    if spec.steps.is_empty() {
        errors.push(format!(
            "check `{}`: browser scenario must contain at least one step",
            spec.id
        ));
        return;
    }

    let max_steps = usize::try_from(policy.max_steps).unwrap_or(usize::MAX);
    if spec.steps.len() > max_steps {
        errors.push(format!(
            "check `{}`: browser scenario has {} steps, exceeding browser.max_steps ({})",
            spec.id,
            spec.steps.len(),
            policy.max_steps
        ));
    }

    let mut seen_screenshots = BTreeSet::new();
    for (idx, step) in spec.steps.iter().enumerate() {
        validate_browser_step(spec, idx, step, policy, &mut seen_screenshots, errors);
    }
}

fn validate_browser_navigate(
    spec_id: &str,
    step_num: usize,
    path: &str,
    query: &BTreeMap<String, String>,
    policy: &BrowserCheckPolicy,
    errors: &mut Vec<String>,
) {
    if let Err(why) = validate_relative_path(path) {
        errors.push(format!("check `{spec_id}` step {step_num}: {why}"));
    } else if !policy
        .allowed_path_prefixes
        .iter()
        .any(|prefix| path_matches_prefix(path, prefix))
    {
        errors.push(format!(
            "check `{spec_id}` step {step_num}: navigate path `{path}` is outside \
             browser.allowed_path_prefixes"
        ));
    }

    for (k, v) in query {
        if k.trim().is_empty() || k.chars().any(char::is_control) || v.chars().any(char::is_control)
        {
            errors.push(format!(
                "check `{spec_id}` step {step_num}: invalid query parameter `{k}`"
            ));
        }
    }
}

fn validate_browser_step<'a>(
    spec: &BrowserCheckSpec,
    idx: usize,
    step: &'a BrowserStep,
    policy: &BrowserCheckPolicy,
    seen_screenshots: &mut BTreeSet<&'a str>,
    errors: &mut Vec<String>,
) {
    let step_num = idx + 1;
    match step {
        BrowserStep::Navigate { path, query } => {
            validate_browser_navigate(&spec.id, step_num, path, query, policy, errors);
        }
        BrowserStep::Fill {
            selector, value, ..
        }
        | BrowserStep::SelectOption { selector, value } => {
            if let Err(why) = validate_browser_selector(selector) {
                errors.push(format!("check `{}` step {step_num}: {why}", spec.id));
            }

            if value.len() > policy.max_output_bytes || value.contains('\0') {
                errors.push(format!(
                    "check `{}` step {step_num}: input value exceeds bounds or contains NUL",
                    spec.id
                ));
            }
        }
        BrowserStep::Click { selector } | BrowserStep::AssertState { selector, .. } => {
            if let Err(why) = validate_browser_selector(selector) {
                errors.push(format!("check `{}` step {step_num}: {why}", spec.id));
            }
        }
        BrowserStep::WaitVisible {
            selector,
            timeout_ms,
        } => {
            if let Err(why) = validate_browser_selector(selector) {
                errors.push(format!("check `{}` step {step_num}: {why}", spec.id));
            }

            if let Some(t) = timeout_ms
                && (*t == 0 || *t > policy.timeout_ms)
            {
                errors.push(format!(
                    "check `{}` step {step_num}: wait_visible timeout_ms ({t}) must be between 1 \
                     and browser.timeout_ms ({})",
                    spec.id, policy.timeout_ms
                ));
            }
        }
        BrowserStep::AssertText {
            selector, expected, ..
        } => {
            if let Err(why) = validate_browser_selector(selector) {
                errors.push(format!("check `{}` step {step_num}: {why}", spec.id));
            }

            if expected.contains('\0') || expected.len() > policy.max_output_bytes {
                errors.push(format!(
                    "check `{}` step {step_num}: expected text exceeds bounds or contains NUL",
                    spec.id
                ));
            }
        }
        BrowserStep::AssertUrl { expected_path, .. } => {
            if let Err(why) = validate_relative_path(expected_path) {
                errors.push(format!("check `{}` step {step_num}: {why}", spec.id));
            }
        }
        BrowserStep::Screenshot { name } => {
            if let Err(why) = validate_artifact_name(name) {
                errors.push(format!("check `{}` step {step_num}: {why}", spec.id));
            } else if !seen_screenshots.insert(name.as_str()) {
                errors.push(format!(
                    "check `{}` step {step_num}: duplicate screenshot name `{name}`",
                    spec.id
                ));
            }
        }
    }
}
