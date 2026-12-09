<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import {
  backendGetServerRulesOverview,
  backendOauthStatus,
  type BackendApiRulesAccount,
  type BackendForeignRule,
  type BackendRuleFact,
  type BackendServerRulesOverview,
} from '@/services/backend';
import {
  backendDisableApiServerRules,
  backendEnableApiServerRules,
  backendResolveApiServerRule,
  backendSyncApiServerRules,
} from '@/services/backend/providerRules';
import { listenToBackend } from '@/services/appEvents';
import { useGmailMatchingConsent } from '@/composables/useGmailMatchingConsent';
import { useAccountsStore } from '@/stores/accounts';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { hasOptionalGrant } from '@/utils/oauthGrants';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';

/**
 * Server rules of a Gmail or Outlook account (ADR 0026): Satchel's rules run
 * as Gmail filters or Outlook inbox rules, so they also work while Satchel is
 * closed. Rules the provider holds that Satchel did not create are listed and
 * left alone and never taken over (ADR 0031).
 */
const props = defineProps<{ accountId: string }>();

const { t, te, d } = useI18n();
const accounts = useAccountsStore();
const { confirmGmailMatching } = useGmailMatchingConsent();
const overview = ref<BackendServerRulesOverview | null>(null);
/** `null` until the account's grants were read. */
const granted = ref<boolean | null>(null);
const busy = ref(false);
const error = ref('');

/** The provider's last answer is the account's, also while the section is off. */
const state = computed<BackendApiRulesAccount | null>(
  () => overview.value?.api_accounts.find((entry) => entry.account_id === props.accountId) ?? null,
);
const provider = computed(() => (state.value?.provider === 'outlook' ? 'outlook' : 'gmail'));
const needsPermission = computed(() => state.value?.last_error === 'backend.errors.serverRules.scopeMissing');
const otherError = computed(() => (state.value?.last_error && !needsPermission.value
  ? backendErrorLabel({ key: state.value.last_error }) : null));

const status = computed(() => {
  const current = state.value;
  if (needsPermission.value) return { label: t('settings.apiRules.status.permission'), tone: 'attention' };
  if (current?.cleanup_pending) return { label: t('settings.apiRules.status.cleanup'), tone: 'attention' };
  if (!current?.enabled) return { label: t('settings.apiRules.status.off'), tone: 'muted' };
  if (current.last_error) return { label: t('settings.apiRules.status.failed'), tone: 'attention' };
  if (current.syncing || !current.last_sync_at) return { label: t('settings.apiRules.status.syncing'), tone: 'available' };
  return { label: t('settings.apiRules.status.active'), tone: 'active' };
});

async function load() {
  try {
    const [next, scopes] = await Promise.all([
      backendGetServerRulesOverview(),
      backendOauthStatus(props.accountId).catch(() => null),
    ]);
    overview.value = next;
    granted.value = hasOptionalGrant(provider.value, 'rules', scopes?.granted_scopes);
  } catch (cause) {
    error.value = backendErrorLabel(cause);
  }
}

async function run(action: () => Promise<BackendServerRulesOverview>) {
  if (busy.value) return;
  busy.value = true;
  error.value = '';
  try {
    overview.value = await action();
  } catch (cause) {
    error.value = backendErrorLabel(cause);
  } finally {
    busy.value = false;
  }
}

/** The permission is asked for here, the first time a server rule is wanted. */
async function grant(): Promise<boolean> {
  try {
    await accounts.startReauth(props.accountId, 'rules');
    await load();
    return granted.value === true;
  } catch (cause) {
    error.value = backendErrorLabel(cause);
    return false;
  }
}

async function turnOn() {
  if (busy.value) return;
  if (granted.value !== true && !(await grant())) return;
  // Gmail's own matching is confirmed before rules go there; the backend
  // refuses to turn the account on without it.
  if (state.value && !(await confirmGmailMatching([state.value]))) return;
  await run(() => backendEnableApiServerRules(props.accountId));
}

/** A copy changed at the provider, or one Satchel cannot tell from a stranger's. */
function conflictText(conflict: BackendApiRulesAccount['conflicts'][number]): string {
  const rule = conflict.rule_name ?? t('settings.apiRules.deletedRule');
  if (conflict.kind === 'unresolvedForward') return t('settings.apiRules.conflictUnresolvedForward', { rule });
  if (conflict.kind === 'driftedForward') return t('settings.apiRules.conflictDriftedForward', { rule });
  return conflict.kind === 'unresolved'
    ? t('settings.apiRules.conflictUnresolved', { rule })
    : t('settings.apiRules.conflictDrifted', { rule });
}

async function grantAndSync() {
  if (busy.value || !(await grant())) return;
  await run(() => backendSyncApiServerRules(props.accountId));
}

const hasOtherParts = (rule: BackendForeignRule) =>
  [...rule.conditions, ...rule.actions].some((fact) => !fact.mappable);

function factLabel(fact: BackendRuleFact): string {
  const key = `settings.apiRules.fact.${fact.kind}`;
  const label = te(key) ? t(key) : t('settings.apiRules.fact.other', { name: fact.kind });
  return fact.value ? `${label}: ${fact.value}` : label;
}

let unlisten: (() => void) | undefined;

onMounted(async () => {
  await load();
  // The worker finishing is announced; the open screen reads the outcome then.
  unlisten = await listenToBackend('server-rules:changed', () => void load());
});

onBeforeUnmount(() => unlisten?.());
</script>

<template>
  <section class="api-rules" data-testid="api-server-rules">
    <p v-if="error" role="alert" class="error">{{ error }}</p>
    <div v-if="state" class="setting-group">
      <div class="setting-row setting-row--stack-phone">
        <div class="setting-info">
          <span>
            <span :class="['badge', `badge--${status.tone}`]" data-testid="api-rules-status">{{ status.label }}</span>
          </span>
          <span v-if="state.enabled && state.last_sync_at">
            {{ $t('settings.apiRules.synced', { count: state.synced_rule_count }) }}
            · {{ $t('settings.apiRules.lastSync', { time: d(new Date(state.last_sync_at), 'dateTime') }) }}
          </span>
          <span v-if="otherError" role="alert" class="error" data-testid="api-rules-error">{{ otherError }}</span>
          <span class="hint">
            {{ provider === 'gmail' ? $t('settings.apiRules.gmailHint') : $t('settings.apiRules.outlookHint') }}
          </span>
          <span v-if="state.enabled" class="hint">{{ $t('settings.apiRules.chooseHint') }}</span>
          <span v-if="state.cleanup_pending" class="hint" data-testid="api-rules-cleanup">
            {{ $t('settings.apiRules.cleanupDetail') }}
          </span>
        </div>
        <div class="actions">
          <AppButton v-if="!state.enabled" size="sm" variant="primary" :disabled="busy" @click="void turnOn()">
            {{ $t('settings.apiRules.turnOn') }}
          </AppButton>
          <AppButton
            v-if="state.enabled || state.cleanup_pending"
            size="sm"
            :disabled="busy"
            @click="void run(() => backendSyncApiServerRules(accountId))"
          >
            {{ $t('settings.apiRules.syncNow') }}
          </AppButton>
          <AppButton v-if="state.enabled" size="sm" :disabled="busy" @click="void run(() => backendDisableApiServerRules(accountId))">
            {{ $t('settings.apiRules.turnOff') }}
          </AppButton>
        </div>
      </div>

      <!-- The sync found the permission missing: ask for it, then sync again. -->
      <div v-if="needsPermission" class="setting-row setting-row--single">
        <AppBanner
          tone="warning"
          :title="$t('settings.apiRules.permissionTitle')"
          :detail="$t('settings.apiRules.permissionDetail')"
        >
          <template #actions>
            <AppButton size="sm" variant="primary" :disabled="busy" @click="void grantAndSync()">
              {{ $t('settings.apiRules.grant') }}
            </AppButton>
          </template>
        </AppBanner>
      </div>

      <div v-if="state.conflicts.length > 0" class="setting-row setting-row--single foreign" data-testid="api-rules-conflicts">
        <div class="setting-info">
          <span class="setting-label">{{ $t('settings.apiRules.conflictsTitle') }}</span>
          <span class="hint">{{ $t('settings.apiRules.conflictsHint') }}</span>
        </div>
        <ul class="foreign-list">
          <li v-for="conflict in state.conflicts" :key="conflict.rule_id" class="foreign-item">
            <span>{{ conflictText(conflict) }}</span>
            <div class="actions">
              <AppButton
                v-if="conflict.kind === 'drifted' || conflict.kind === 'driftedForward'"
                size="sm"
                :disabled="busy"
                @click="void run(() => backendResolveApiServerRule(accountId, conflict.rule_id, 'restore'))"
              >{{ $t('settings.apiRules.restore') }}</AppButton>
              <AppButton
                v-if="conflict.kind === 'unresolved'"
                size="sm"
                :disabled="busy"
                data-testid="api-rules-retry"
                @click="void run(() => backendResolveApiServerRule(accountId, conflict.rule_id, 'retry'))"
              >{{ $t('settings.apiRules.retry') }}</AppButton>
              <AppButton
                size="sm"
                :disabled="busy"
                @click="void run(() => backendResolveApiServerRule(accountId, conflict.rule_id, 'release'))"
              >{{ $t('settings.apiRules.release') }}</AppButton>
            </div>
          </li>
        </ul>
      </div>

      <div v-if="state.enabled && state.foreign_rules.length > 0" class="setting-row setting-row--single foreign" data-testid="api-rules-foreign">
        <div class="setting-info">
          <span class="setting-label">{{ $t('settings.apiRules.foreignTitle') }}</span>
          <span class="hint">{{ $t('settings.apiRules.foreignHint') }}</span>
        </div>
        <ul class="foreign-list">
          <li v-for="rule in state.foreign_rules" :key="rule.remote_id" class="foreign-item">
            <strong>{{ rule.name || $t('settings.apiRules.unnamed') }}</strong>
            <span v-if="!rule.enabled" class="badge badge--muted">{{ $t('settings.apiRules.disabled') }}</span>
            <div class="facts">
              <span class="facts-kicker">{{ $t('settings.rules.when') }}</span>
              <span
                v-for="(fact, index) in rule.conditions"
                :key="`c${index}`"
                :class="['fact', { 'fact--other': !fact.mappable }]"
                :title="fact.mappable ? undefined : $t('settings.apiRules.notInSatchel')"
              >{{ factLabel(fact) }}</span>
            </div>
            <div class="facts">
              <span class="facts-kicker">{{ $t('settings.rules.then') }}</span>
              <span
                v-for="(fact, index) in rule.actions"
                :key="`a${index}`"
                :class="['fact', { 'fact--other': !fact.mappable }]"
                :title="fact.mappable ? undefined : $t('settings.apiRules.notInSatchel')"
              >{{ factLabel(fact) }}</span>
            </div>
            <span v-if="hasOtherParts(rule)" class="hint">{{ $t('settings.apiRules.notInSatchelNote') }}</span>
            <span v-else class="hint">{{ $t('settings.apiRules.notExactNote') }}</span>
          </li>
        </ul>
      </div>
    </div>
  </section>
</template>

<style scoped>
.api-rules { display: grid; gap: var(--space-md); }
.hint { color: var(--text-tertiary); font-size: var(--font-size-sm); }
.error { color: var(--accent-red); }
.actions { display: flex; flex-wrap: wrap; gap: var(--space-sm); }
.badge {
  padding: var(--space-2xs) var(--space-1-5);
  border-radius: var(--radius-full);
  background: var(--bg-overlay);
  color: var(--text-tertiary);
  font-size: var(--font-size-2xs);
  text-transform: uppercase;
}
.badge--active { color: var(--accent-green); background: color-mix(in srgb, var(--accent-green) 14%, transparent); }
.badge--available { color: var(--text-accent); background: color-mix(in srgb, var(--accent-primary) 14%, transparent); }
.badge--attention { color: var(--accent-amber); background: color-mix(in srgb, var(--accent-amber) 14%, transparent); }
.foreign { display: grid; gap: var(--space-sm); }
.foreign-list { display: grid; gap: var(--space-sm); margin: 0; padding: 0; list-style: none; }
.foreign-item {
  display: grid;
  gap: var(--space-xs);
  padding: var(--space-sm) var(--space-md);
  border: var(--border-default);
  border-radius: var(--radius-md);
  background: var(--bg-raised);
}
.facts { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-xs); }
.facts-kicker { color: var(--text-tertiary); font-size: var(--font-size-2xs); text-transform: uppercase; }
.fact {
  padding: var(--space-2xs) var(--space-1-5);
  border-radius: var(--radius-full);
  background: var(--bg-overlay);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
  overflow-wrap: anywhere;
}
.fact--other { color: var(--accent-amber); background: color-mix(in srgb, var(--accent-amber) 12%, transparent); }
</style>

<style scoped src="./settingsRows.css"></style>
