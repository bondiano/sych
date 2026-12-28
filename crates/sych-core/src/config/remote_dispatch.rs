//! Remote worker pool dispatch settings (`#372`). Off by default; omitted when unset so
//! existing policy snapshot hashes remain unchanged.

use serde::{Deserialize, Serialize};

/// Default maximum bytes accepted in one remote worker result envelope (`1 MiB`).
pub const DEFAULT_MAX_REMOTE_RESULT_BYTES: u32 = 1_048_576;

const fn default_remote_lease_seconds() -> u32 {
    60
}

const fn default_remote_timeout_seconds() -> u32 {
    300
}

const fn default_remote_max_attempts() -> u32 {
    2
}

const fn default_max_concurrent_per_tenant() -> u32 {
    8
}

const fn default_max_dispatches_per_run() -> u32 {
    16
}

const fn default_max_remote_result_bytes() -> u32 {
    DEFAULT_MAX_REMOTE_RESULT_BYTES
}

const fn default_remote_template_ttl_seconds() -> u32 {
    3600
}

const fn default_worker_heartbeat_timeout_seconds() -> u32 {
    90
}

/// Optional remote isolated worker pool dispatch settings (`#372`). Off by default; setting
/// `enabled: false` (or omitting `remote_dispatch`) returns execution to the local path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RemoteDispatchSettings {
    pub enabled: bool,
    #[serde(default = "default_remote_lease_seconds")]
    pub lease_seconds: u32,
    #[serde(default = "default_remote_timeout_seconds")]
    pub assignment_timeout_seconds: u32,
    #[serde(default = "default_remote_max_attempts")]
    pub max_attempts: u32,
    #[serde(default = "default_max_concurrent_per_tenant")]
    pub max_concurrent_per_tenant: u32,
    #[serde(default = "default_max_dispatches_per_run")]
    pub max_dispatches_per_run: u32,
    #[serde(default = "default_max_remote_result_bytes")]
    pub max_result_bytes: u32,
    #[serde(default = "default_remote_template_ttl_seconds")]
    pub template_ttl_seconds: u32,
    #[serde(default = "default_worker_heartbeat_timeout_seconds")]
    pub worker_heartbeat_timeout_seconds: u32,
    /// When `false` (default), unavailable remote capacity surfaces an explicit coverage gap
    /// instead of silently executing on the control-plane host.
    #[serde(default)]
    pub fallback_to_local: bool,
}

impl Default for RemoteDispatchSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            lease_seconds: default_remote_lease_seconds(),
            assignment_timeout_seconds: default_remote_timeout_seconds(),
            max_attempts: default_remote_max_attempts(),
            max_concurrent_per_tenant: default_max_concurrent_per_tenant(),
            max_dispatches_per_run: default_max_dispatches_per_run(),
            max_result_bytes: default_max_remote_result_bytes(),
            template_ttl_seconds: default_remote_template_ttl_seconds(),
            worker_heartbeat_timeout_seconds: default_worker_heartbeat_timeout_seconds(),
            fallback_to_local: false,
        }
    }
}

impl RemoteDispatchSettings {
    pub(super) fn problems(&self, out: &mut Vec<(String, String)>) {
        let checks = [
            ("lease_seconds", self.lease_seconds),
            (
                "assignment_timeout_seconds",
                self.assignment_timeout_seconds,
            ),
            ("max_attempts", self.max_attempts),
            ("max_concurrent_per_tenant", self.max_concurrent_per_tenant),
            ("max_dispatches_per_run", self.max_dispatches_per_run),
            ("max_result_bytes", self.max_result_bytes),
            ("template_ttl_seconds", self.template_ttl_seconds),
            (
                "worker_heartbeat_timeout_seconds",
                self.worker_heartbeat_timeout_seconds,
            ),
        ];
        for (field, value) in checks {
            if value == 0 {
                out.push((
                    format!("execution.remote_dispatch.{field}"),
                    "must be greater than zero".into(),
                ));
            }
        }
    }
}
