<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { Puzzle } from 'lucide';
import { useI18n } from 'vue-i18n';
import {
  backendListPluginAuditLog,
  backendListPluginMetrics,
  backendListPlugins,
  backendOpenPluginsFolder,
  backendSetPluginEnabled,
  backendSetPluginPermission,
  type BackendPluginAuditRecord,
  type BackendPluginMetrics,
  type BackendPlugin,
} from '@/services/backend';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { useToast } from '@/composables/useToast';
import AppButton from '@/components/ui/AppButton.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import ToggleSwitch from '@/components/ui/ToggleSwitch.vue';
import { useMessagesStore } from '@/stores/messages';


const { t } = useI18n();
const toast = useToast();
const messages = useMessagesStore();

interface PluginView {
  id: string;
  name: string;
  version: string;
  enabled: boolean;
  apiVersion: string;
  capabilities: string[];
  events: string[];
  uiSlots: string[];
  trust: string;
  signatureVerified: boolean;
  manifestErrors: string[];
  disabledBy: 'user' | 'timeouts' | null;
  grantedCapabilities: string[];
  enforcedCapabilities: string[];
}
const pgpPluginId = 'satchel-plugin-pgp';

const loadingPlugins = ref(false);

const plugins = ref<PluginView[]>([]);
const pluginMetrics = ref<BackendPluginMetrics[]>([]);
const pluginAudit = ref<BackendPluginAuditRecord[]>([]);
const statusText = ref('');

function prettifyPluginName(id: string): string {
  return id
    .replace(/^satchel-plugin-/, '')
    .split(/[-_]+/)
    .filter(Boolean)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(' ');
}

function pluginDescription(id: string): string {
  return t(id === pgpPluginId ? 'settings.plugins.pgpPluginDescription' : 'settings.plugins.installedPluginDescription');
}

function toViewModel(plugin: BackendPlugin): PluginView {
  return {
    id: plugin.id,
    name: prettifyPluginName(plugin.id),
    version: plugin.version,
    enabled: plugin.enabled,
    apiVersion: plugin.api_version,
    capabilities: plugin.capabilities,
    events: plugin.event_subscriptions,
    uiSlots: plugin.ui_slots,
    trust: plugin.trust,
    signatureVerified: plugin.signature_verified,
    manifestErrors: plugin.manifest_errors,
    disabledBy: plugin.disabled_by ?? null,
    grantedCapabilities: plugin.granted_capabilities,
    enforcedCapabilities: plugin.enforced_capabilities ?? [],
  };
}

const metricsByPlugin = computed(() => new Map(pluginMetrics.value.map((row) => [row.plugin_id, row])));

function hasGrant(plugin: PluginView, capability: string): boolean {
  return plugin.grantedCapabilities.includes(capability);
}

// The runtime gates commands on only a subset of the declared capabilities;
// the rest persist a switch that changes nothing. Name them instead of showing
// eight toggles that look equally effective.
function unenforcedCapabilities(plugin: PluginView): string[] {
  return plugin.capabilities.filter(
    (capability) => !plugin.enforcedCapabilities.includes(capability),
  );
}

async function toggleCapability(plugin: PluginView, capability: string) {
  const granted = !hasGrant(plugin, capability);
  try {
    await backendSetPluginPermission({
      pluginId: plugin.id,
      capability,
      granted,
    });
    await loadPlugins();
    if (plugin.id === pgpPluginId) await messages.reloadPgpMessages();
  } catch (error) {
    statusText.value = t('settings.plugins.permissionUpdateFailed', {
      error: backendErrorLabel(error),
    });
  }
}

async function setPluginEnabled(plugin: PluginView, enabled: boolean) {
  try {
    await backendSetPluginEnabled({ pluginId: plugin.id, enabled });
    await loadPlugins();
    if (plugin.id === pgpPluginId) await messages.reloadPgpMessages();
  } catch (error) {
    statusText.value = t('settings.plugins.enableFailed', {
      error: backendErrorLabel(error),
    });
  }
}

async function openPluginsFolder() {
  try {
    await backendOpenPluginsFolder();
  } catch (error) {
    toast.error(backendErrorLabel(error));
  }
}

async function loadPlugins() {
  loadingPlugins.value = true;
  try {
    const rows = await backendListPlugins();
    plugins.value = rows.map(toViewModel);
    pluginMetrics.value = await backendListPluginMetrics();
    pluginAudit.value = (await backendListPluginAuditLog()).slice(-20).reverse();
  } catch {
    plugins.value = [];
    pluginMetrics.value = [];
    pluginAudit.value = [];
  } finally {
    loadingPlugins.value = false;
  }
}

onMounted(() => {
  void loadPlugins();
});
</script>

<template>
  <div class="section">
    <header class="section-header">
      <h3 class="settings-page-title">{{ $t('settings.sections.plugins.label') }}</h3>
      <p class="section-desc">{{ $t('settings.plugins.description') }}</p>
    </header>

    <p v-if="loadingPlugins" class="empty">{{ $t('settings.plugins.loading') }}</p>
    <!-- Plugins install like editor or game add-ons: a folder in the profile.
         The way there is a button, not a path to look up. -->
    <div class="setting-group plugins-folder">
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-label">{{ $t('settings.plugins.addTitle') }}</span>
          <span class="setting-hint">{{ $t('settings.plugins.addHint') }}</span>
        </div>
        <AppButton variant="secondary" size="sm" @click="openPluginsFolder">
          {{ $t('settings.plugins.openFolder') }}
        </AppButton>
      </div>
    </div>
    <EmptyState
      v-if="!loadingPlugins && plugins.length === 0"
      class="plugins-empty"
      :title="$t('settings.plugins.noneFound')"
      :description="$t('settings.plugins.noneFoundHint')"
    >
      <template #icon>
        <AppIcon size="lg" :icon="Puzzle" />
      </template>
    </EmptyState>

    <div v-if="plugins.length > 0" class="plugin-list">
      <article v-for="plugin in plugins" :key="plugin.id" class="plugin-card">
        <div class="plugin-info">
          <span class="plugin-name">{{ plugin.name }} <small class="plugin-version">v{{ plugin.version }}</small></span>
          <span class="plugin-desc">{{ pluginDescription(plugin.id) }}</span>
          <span class="plugin-meta">API {{ plugin.apiVersion }} · {{ plugin.trust.replace('_', ' ') }}</span>
          <span class="plugin-meta">{{ $t('settings.plugins.signature', { status: plugin.signatureVerified ? $t('settings.plugins.signatureVerified') : $t('settings.plugins.signatureUnverified') }) }}</span>
          <span class="plugin-meta">{{ $t('settings.plugins.capabilities', { list: plugin.capabilities.join(', ') || $t('settings.plugins.noCapabilities') }) }}</span>
          <div v-if="plugin.capabilities.length" class="permission-grid">
            <ToggleSwitch
              v-for="capability in plugin.capabilities"
              :key="capability"
              class="permission-toggle"
              :model-value="hasGrant(plugin, capability)"
              @update:model-value="toggleCapability(plugin, capability)"
            >
              {{ capability }}
            </ToggleSwitch>
          </div>
          <span v-if="unenforcedCapabilities(plugin).length" class="plugin-meta">
            {{ $t('settings.plugins.capabilitiesNotEnforced', { list: unenforcedCapabilities(plugin).join(', ') }) }}
          </span>
          <span v-if="plugin.events.length" class="plugin-meta">{{ $t('settings.plugins.events', { list: plugin.events.join(', ') }) }}</span>
          <span v-if="plugin.uiSlots.length" class="plugin-meta">{{ $t('settings.plugins.uiSlots', { list: plugin.uiSlots.join(', ') }) }}</span>
          <span v-if="metricsByPlugin.get(plugin.id)" class="plugin-meta">
            {{ $t('settings.plugins.metrics', {
              calls: metricsByPlugin.get(plugin.id)?.calls ?? 0,
              denied: metricsByPlugin.get(plugin.id)?.denied ?? 0,
              errors: metricsByPlugin.get(plugin.id)?.errors ?? 0,
            }) }}
          </span>
          <span v-if="plugin.manifestErrors.length" class="plugin-error">
            {{ plugin.manifestErrors.join('; ') }} {{ $t('settings.plugins.disabledByManifest') }}
          </span>
          <span v-else-if="plugin.disabledBy === 'timeouts'" class="plugin-error">{{ $t('settings.plugins.disabledByTimeouts') }}</span>
        </div>
        <ToggleSwitch
          class="plugin-enabled"
          :label="$t('settings.plugins.enabledSwitch')"
          :model-value="plugin.enabled"
          :disabled="plugin.manifestErrors.length > 0"
          @update:model-value="setPluginEnabled(plugin, $event)"
        />
      </article>
    </div>

    <section v-if="pluginAudit.length > 0" class="keys">
      <header class="keys-header">
        <h4>{{ $t('settings.plugins.auditTitle') }}</h4>
      </header>
      <div class="audit-list">
        <div v-for="record in pluginAudit" :key="`${record.created_at}-${record.plugin_id}-${record.command}`" class="audit-row">
          <span>{{ record.plugin_id }}</span>
          <span>{{ record.command }}</span>
          <span :class="record.decision === 'allowed' ? 'audit-ok' : 'audit-denied'">{{ record.decision }}</span>
          <small>{{ record.reason || record.capability || record.created_at }}</small>
        </div>
      </div>
    </section>

    <p v-if="statusText" class="status">{{ statusText }}</p>
  </div>
</template>

<style scoped>

.section {
  display: grid;
  min-width: 0;
  gap: 20px;
}

.section-header h3 {
  margin: 0;
  font-size: var(--font-size-2xl);
  font-weight: var(--weight-bold);
  letter-spacing: -0.02em;
  color: var(--text-primary);
}

.section-desc {
  margin: 4px 0 0;
  font-size: var(--font-size-sm);
  color: var(--text-tertiary);
}

.plugin-list {
  display: grid;
  gap: 0;
  border-radius: var(--radius-md);
  background: var(--bg-raised);
  overflow: hidden;
}

.plugin-card {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 14px 16px;
}

.plugin-card + .plugin-card {
  border-top: 1px solid var(--border-color-muted);
}

.plugin-info {
  display: grid;
  gap: 2px;
  min-width: 0;
}

.plugin-name {
  font-size: var(--font-size-md);
  font-weight: var(--weight-semibold);
  color: var(--text-primary);
}

.plugin-version {
  font-weight: var(--weight-medium);
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
}

.plugin-desc {
  font-size: var(--font-size-xs);
  color: var(--text-tertiary);
  line-height: 1.4;
}

.plugin-meta,
.plugin-error,
.plugin-contract {
  font-size: var(--font-size-xs);
  color: var(--text-tertiary);
  line-height: 1.4;
}

.plugin-error {
  color: var(--accent-red-soft);
}

.plugin-contract {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  padding-top: 8px;
}

.permission-grid {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  padding-top: 6px;
}

.plugin-enabled {
  flex-shrink: 0;
}

.audit-list {
  display: grid;
  gap: 6px;
}

.audit-row {
  display: grid;
  grid-template-columns: minmax(0, 1.4fr) minmax(0, 1fr) auto minmax(0, 1.6fr);
  gap: 8px;
  align-items: center;
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}

.audit-row span,
.audit-row small {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.audit-ok {
  color: var(--accent-green);
}

.audit-denied {
  color: var(--accent-red-soft);
}

.status {
  margin: 0;
  color: var(--text-accent);
  font-size: var(--font-size-xs);
  font-family: var(--font-mono);
}

.empty {
  margin: 0;
  color: var(--text-tertiary);
  font-size: var(--font-size-sm);
}

</style>

<style scoped>
.plugins-empty {
  padding: var(--space-xl) var(--space-lg);
  border: 1px solid var(--border-color-muted);
  border-radius: var(--radius-md);
  background: var(--bg-surface);
}
</style>

<style scoped src="./settingsRows.css"></style>
