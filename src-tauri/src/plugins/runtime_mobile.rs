use std::collections::{HashMap, HashSet};

use crate::plugins::registry::{PluginCapability, PluginDisabledReason, RegisteredPlugin};
pub use crate::plugins::wire::{
    MessageTransformInput, MessageTransformOutput, PluginAuditRecord, PluginMetrics,
    PluginRuntimeLimits,
};

/// Without the `plugins` feature (and on mobile) nothing executes, so no
/// command capabilities apply.
pub fn enforced_plugin_capabilities() -> Vec<PluginCapability> {
    Vec::new()
}

#[derive(Default)]
pub struct PluginRuntime {
    pub limits: PluginRuntimeLimits,
}

impl PluginRuntime {
    pub fn list_plugins(&self) -> Result<Vec<RegisteredPlugin>, String> {
        Ok(Vec::new())
    }

    pub fn audit_log(&self) -> Result<Vec<PluginAuditRecord>, String> {
        Ok(Vec::new())
    }

    pub fn metrics(&self) -> Result<Vec<PluginMetrics>, String> {
        Ok(Vec::new())
    }

    pub fn set_plugin_dirs(&self, _dirs: Vec<std::path::PathBuf>) -> Result<(), String> {
        Ok(())
    }

    pub fn set_permission_grants(
        &self,
        _grants: HashMap<String, HashSet<PluginCapability>>,
    ) -> Result<(), String> {
        Ok(())
    }

    pub fn set_disabled_plugins(
        &self,
        _disabled: HashMap<String, PluginDisabledReason>,
    ) -> Result<(), String> {
        Ok(())
    }

    pub fn record_transform_outcome(&self, _plugin_id: &str, _error: Option<&str>) -> bool {
        false
    }

    pub fn enabled_message_transform_plugins(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    pub fn prewarm_message_transform_plugins(&self) -> Result<(), String> {
        Ok(())
    }

    pub fn dispatch_event(
        &self,
        _event_name: &str,
        _idempotency_key: &str,
        _payload: serde_json::Value,
    ) -> Result<usize, String> {
        Ok(0)
    }

    pub fn execute(
        &self,
        _plugin_id: &str,
        _command: &str,
        _payload: &str,
    ) -> Result<String, String> {
        Err("backend.errors.pluginsUnavailable".to_string())
    }

    pub fn transform_message(
        &self,
        _plugin_id: &str,
        _input: &MessageTransformInput,
    ) -> Result<MessageTransformOutput, String> {
        Ok(MessageTransformOutput::default())
    }
}
