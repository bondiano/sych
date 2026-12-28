//! Closed, declarative browser check contract (`#371`).

use std::collections::BTreeMap;
use std::ops::Not;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Default pinned browser viewport width in pixels.
pub const DEFAULT_BROWSER_VIEWPORT_WIDTH: u32 = 1280;
/// Default pinned browser viewport height in pixels.
pub const DEFAULT_BROWSER_VIEWPORT_HEIGHT: u32 = 720;
/// Minimum allowed browser viewport width or height in pixels.
pub const MIN_BROWSER_VIEWPORT_DIM: u32 = 320;
/// Maximum allowed browser viewport width or height in pixels.
pub const MAX_BROWSER_VIEWPORT_DIM: u32 = 3840;
/// Default pinned BCP-47 browser locale.
pub const DEFAULT_BROWSER_LOCALE: &str = "en-US";
/// Default pinned IANA browser timezone.
pub const DEFAULT_BROWSER_TIMEZONE: &str = "UTC";
/// Default maximum number of declarative steps allowed in a single browser check.
pub const DEFAULT_BROWSER_MAX_STEPS: u32 = 32;
/// Hard ceiling for `BrowserCheckPolicy::max_steps`.
pub const MAX_BROWSER_STEPS_CEILING: u32 = 64;
/// Default timeout for a single browser scenario in milliseconds (15 seconds).
pub const DEFAULT_BROWSER_TIMEOUT_MS: u32 = 15_000;
/// Default maximum captured browser text/log output in bytes (64 KiB).
pub const DEFAULT_BROWSER_MAX_OUTPUT_BYTES: usize = 65_536;
/// Hard ceiling for configured browser output cap in bytes (256 KiB).
pub const MAX_BROWSER_OUTPUT_BYTES_CEILING: usize = 262_144;
/// Default maximum size of a single stored browser screenshot or trace artifact (2 MiB).
pub const DEFAULT_BROWSER_MAX_ARTIFACT_BYTES: usize = 2 * 1024 * 1024;
/// Hard ceiling for configured browser artifact size cap (5 MiB).
pub const MAX_BROWSER_ARTIFACT_BYTES_CEILING: usize = 5 * 1024 * 1024;

const fn default_browser_viewport_width() -> u32 {
    DEFAULT_BROWSER_VIEWPORT_WIDTH
}

const fn default_browser_viewport_height() -> u32 {
    DEFAULT_BROWSER_VIEWPORT_HEIGHT
}

fn default_browser_locale() -> String {
    DEFAULT_BROWSER_LOCALE.to_owned()
}

fn default_browser_timezone() -> String {
    DEFAULT_BROWSER_TIMEZONE.to_owned()
}

const fn default_browser_max_steps() -> u32 {
    DEFAULT_BROWSER_MAX_STEPS
}

const fn default_browser_timeout_ms() -> u32 {
    DEFAULT_BROWSER_TIMEOUT_MS
}

const fn default_browser_max_output_bytes() -> usize {
    DEFAULT_BROWSER_MAX_OUTPUT_BYTES
}

const fn default_browser_max_artifact_bytes() -> usize {
    DEFAULT_BROWSER_MAX_ARTIFACT_BYTES
}

const fn default_true() -> bool {
    true
}

/// Closed set of element states checked by [`BrowserStep::AssertState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BrowserElementState {
    Visible,
    Hidden,
    Enabled,
    Disabled,
    Checked,
    Unchecked,
}

impl BrowserElementState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Visible => "visible",
            Self::Hidden => "hidden",
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::Checked => "checked",
            Self::Unchecked => "unchecked",
        }
    }
}

/// One declarative, bounded browser interaction or assertion step (`#371`).
///
/// Arbitrary JavaScript evaluation, external browsing, and raw shell actions are intentionally
/// absent from this closed contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserStep {
    /// Navigate to a relative route inside the approved loopback fixture origin.
    Navigate {
        path: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        query: BTreeMap<String, String>,
    },
    /// Fill an input or textarea matched by `selector`; mark `sensitive: true` for credentials.
    Fill {
        selector: String,
        value: String,
        #[serde(default, skip_serializing_if = "Not::not")]
        sensitive: bool,
    },
    /// Select an option value on a `<select>` element matched by `selector`.
    SelectOption { selector: String, value: String },
    /// Click an interactive element matched by `selector`.
    Click { selector: String },
    /// Wait until an element matched by `selector` becomes visible.
    WaitVisible {
        selector: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u32>,
    },
    /// Assert the visible text of `selector` contains (or equals when `exact: true`) `expected`.
    AssertText {
        selector: String,
        expected: String,
        #[serde(default, skip_serializing_if = "Not::not")]
        exact: bool,
    },
    /// Assert the current page pathname starts with (or equals when `exact: true`) `expected_path`.
    AssertUrl {
        expected_path: String,
        #[serde(default, skip_serializing_if = "Not::not")]
        exact: bool,
    },
    /// Assert the DOM/accessibility state of `selector` matches `expected`.
    AssertState {
        selector: String,
        expected: BrowserElementState,
    },
    /// Capture a bounded, masked screenshot (or omit it if unredactable sensitive text is visible).
    Screenshot { name: String },
}

impl BrowserStep {
    #[must_use]
    pub const fn action_name(&self) -> &'static str {
        match self {
            Self::Navigate { .. } => "navigate",
            Self::Fill { .. } => "fill",
            Self::SelectOption { .. } => "select_option",
            Self::Click { .. } => "click",
            Self::WaitVisible { .. } => "wait_visible",
            Self::AssertText { .. } => "assert_text",
            Self::AssertUrl { .. } => "assert_url",
            Self::AssertState { .. } => "assert_state",
            Self::Screenshot { .. } => "screenshot",
        }
    }
}

/// Isolated headless browser scenario executed against an approved local fixture origin (`#371`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BrowserCheckSpec {
    /// Stable observation ID emitted into `ScenarioObservation.id`.
    pub id: String,
    /// Optional loopback fixture origin (`http://127.0.0.1:<port>`); must match `allowed_origins`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Ordered declarative steps validated completely before launching any browser.
    pub steps: Vec<BrowserStep>,
}

/// Pinned browser viewport dimensions in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BrowserViewport {
    #[serde(default = "default_browser_viewport_width")]
    pub width: u32,
    #[serde(default = "default_browser_viewport_height")]
    pub height: u32,
}

impl Default for BrowserViewport {
    fn default() -> Self {
        Self {
            width: DEFAULT_BROWSER_VIEWPORT_WIDTH,
            height: DEFAULT_BROWSER_VIEWPORT_HEIGHT,
        }
    }
}

/// Trusted server policy bounding isolated Playwright browser scenarios (`#371`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BrowserCheckPolicy {
    /// Loopback-only fixture origins permitted for navigation and subresources.
    pub allowed_origins: Vec<String>,
    /// Relative path prefixes starting with `/` allowed for `navigate` steps.
    pub allowed_path_prefixes: Vec<String>,
    #[serde(default)]
    pub viewport: BrowserViewport,
    #[serde(default = "default_browser_locale")]
    pub locale: String,
    #[serde(default = "default_browser_timezone")]
    pub timezone: String,
    #[serde(default = "default_browser_max_steps")]
    pub max_steps: u32,
    #[serde(default = "default_browser_timeout_ms")]
    pub timeout_ms: u32,
    #[serde(default = "default_browser_max_output_bytes")]
    pub max_output_bytes: usize,
    #[serde(default = "default_browser_max_artifact_bytes")]
    pub max_artifact_bytes: usize,
    #[serde(default = "default_true")]
    pub capture_screenshots: bool,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub capture_trace: bool,
    /// Additional CSS selectors masked in screenshots alongside built-in password/secret masks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mask_selectors: Vec<String>,
}
