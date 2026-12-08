//! Wire types of the plugin runtime. Shared by the real runtime and the stub so
//! the generated IPC bindings do not depend on the `plugins` feature.
use serde::{Deserialize, Serialize};

use crate::plugins::registry::PluginCapability;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/plugins/runtime/"))]
pub struct PluginRuntimeLimits {
    pub fuel: u64,
    pub timeout_ms: u64,
}

impl Default for PluginRuntimeLimits {
    fn default() -> Self {
        Self {
            fuel: 2_000_000,
            timeout_ms: 5_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/plugins/runtime/"))]
pub struct PluginAuditRecord {
    pub plugin_id: String,
    pub command: String,
    pub capability: Option<PluginCapability>,
    pub decision: String,
    pub reason: Option<String>,
    pub duration_ms: Option<u128>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/plugins/runtime/"))]
pub struct PluginMetrics {
    pub plugin_id: String,
    pub calls: u64,
    pub allowed: u64,
    pub denied: u64,
    pub errors: u64,
    pub timeouts: u64,
    pub total_duration_ms: u128,
    pub last_error: Option<String>,
    pub last_called_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/plugins/runtime/"))]
pub struct MessageTransformInput {
    pub subject: String,
    pub snippet: String,
    pub body_text: String,
    pub body_html: Option<String>,
    pub has_pgp_private_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/plugins/runtime/"))]
pub struct MessageTransformOutput {
    pub subject: Option<String>,
    pub snippet: Option<String>,
    pub body_text: Option<String>,
    pub body_html: Option<String>,
    pub labels: Vec<String>,
    pub pgp_state: Option<String>,
    pub pgp_error_detail: Option<String>,
    pub pgp_signer_name: Option<String>,
    pub pgp_signer_fingerprint: Option<String>,
}
