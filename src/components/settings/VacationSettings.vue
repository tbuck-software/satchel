<script setup lang="ts">
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { backendErrorKey } from '@/utils/backendErrors';
import { computed, onMounted, onScopeDispose, ref, watch } from 'vue';
import { TriangleAlert } from 'lucide';
import { useI18n } from 'vue-i18n';
import { useAccountsStore } from '@/stores/accounts';
import {
  backendCommandsAvailable,
  backendGetServerRulesOverview,
  backendGetVacation,
  backendOauthStatus,
  backendOpenExternalUrl,
  backendSetVacation,
  type BackendServerRulesAccount,
  type BackendVacationSettings,
} from '@/services/backend';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import ToggleSwitch from '@/components/ui/ToggleSwitch.vue';
import { hasOptionalGrant } from '@/utils/oauthGrants';
import { webmailFor } from '@/utils/webmailLinks';

const { t } = useI18n();
const accounts = useAccountsStore();
const accountId = ref<string>('');
const enabled = ref(false);
const subject = ref('');
const body = ref('');
const startsAt = ref<string>('');
const endsAt = ref<string>('');
const startInput = ref<HTMLInputElement | null>(null);
const endInput = ref<HTMLInputElement | null>(null);
const onlyContacts = ref(false);
const error = ref('');
const saved = ref(false);
const loading = ref(false);
const loaded = ref(false);
const saving = ref(false);
const authorizing = ref(false);
const granted = ref(false);
const remoteUnconfirmed = ref(false);
const persisted = ref<BackendVacationSettings | null>(null);

let selection = 0;
const pendingChanges = new Map<string, Promise<unknown>>();

/** Where an IMAP user sets the reply instead, when their provider is known. */
const webmail = computed(() => {
  const account = accounts.emailAccounts.find((acc) => acc.id === accountId.value);
  return account ? webmailFor(account.email) : null;
});

function openWebmail() {
  if (webmail.value) void backendOpenExternalUrl(webmail.value);
}

const selectedAccount = computed(() => accounts.emailAccounts.find((acc) => acc.id === accountId.value));
const oauthProvider = computed(() => {
  const provider = selectedAccount.value?.provider;
  return provider === 'gmail' || provider === 'outlook' ? provider : null;
});

/** Server rules (ManageSieve) of each IMAP account; the reply rides in that script. */
const sieve = ref<BackendServerRulesAccount | null>(null);
const isImapAccount = computed(() => selectedAccount.value?.provider === 'imap');
/** An IMAP account whose server runs Satchel's script and knows `vacation`. */
const serverVacation = computed(() =>
  isImapAccount.value && sieve.value !== null && sieve.value.server_active && sieve.value.vacation_available);
/** Where the reply can be set from here at all. */
const canSetReply = computed(() => oauthProvider.value !== null || serverVacation.value);
/** A Sieve server without `date`/`relational` cannot honour a start or end. */
const showWindow = computed(() => !serverVacation.value || sieve.value?.vacation_window_available === true);
const needsPermission = computed(() => loaded.value && oauthProvider.value !== null && !granted.value);
const canEdit = computed(() =>
  canSetReply.value && loaded.value && !needsPermission.value && !saving.value && !authorizing.value);

function localDateTime(date: Date): string {
  if (!Number.isFinite(date.getTime())) return '';
  return new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

function applyVacation(value: BackendVacationSettings | null) {
  persisted.value = value;
  enabled.value = value?.enabled === 1;
  subject.value = value ? value.subject ?? '' : t('settings.vacation.defaultSubject');
  body.value = value?.body ?? '';
  startsAt.value = value?.starts_at ? localDateTime(new Date(value.starts_at)) : '';
  endsAt.value = value?.ends_at ? localDateTime(new Date(value.ends_at)) : '';
  onlyContacts.value = value?.only_contacts === 1;
}

onMounted(async () => {
  const request = selection;
  await accounts.load();
  if (request !== selection) return;
  accountId.value = accounts.emailAccounts.find((account) => account.id === accounts.activeAccountId)?.id
    || accounts.emailAccounts[0]?.id
    || '';
});

onScopeDispose(() => { selection += 1; });

async function loadVacation(id: string) {
  const request = ++selection;
  applyVacation(null);
  sieve.value = null;
  error.value = '';
  saved.value = false;
  loaded.value = false;
  saving.value = false;
  authorizing.value = false;
  granted.value = false;
  remoteUnconfirmed.value = false;
  loading.value = Boolean(id && backendCommandsAvailable());
  if (!loading.value) return;
  const provider = oauthProvider.value;
  const imap = isImapAccount.value;
  try {
    // On A → B → A, wait for the first visit's save before reading A again.
    const pending = pendingChanges.get(id);
    if (pending) await pending.catch(() => {});
    if (request !== selection) return;
    const [vacation, oauth, overview] = await Promise.all([
      backendGetVacation(id),
      provider ? backendOauthStatus(id) : null,
      imap ? backendGetServerRulesOverview() : null,
    ]);
    if (request !== selection) return;
    applyVacation(vacation);
    const sieveState = overview?.accounts.find((state) => state.account_id === id) ?? null;
    sieve.value = sieveState;
    granted.value = provider !== null && hasOptionalGrant(provider, 'rules', oauth?.granted_scopes);
    if (vacation) {
      if (provider) {
        remoteUnconfirmed.value = !vacation.remote_confirmed;
      } else if (imap) {
        // Sieve retains the draft for script retries and tracks its last push separately.
        remoteUnconfirmed.value = !vacation.remote_confirmed || !sieveState?.enabled
          || !sieveState.server_active || Boolean(sieveState.last_error)
          || sieveState.pushed_vacation !== (vacation.enabled === 1);
      }
    }
    loaded.value = true;
  } catch (cause) {
    if (request === selection) error.value = backendErrorLabel(cause);
  } finally {
    if (request === selection) loading.value = false;
  }
}

watch(accountId, loadVacation, { flush: 'sync' });

const PERMISSION_REQUIRED = 'backend.errors.vacationPermissionRequired';

async function grantPermission() {
  const provider = oauthProvider.value;
  if (!provider || !needsPermission.value || authorizing.value) return;
  const id = accountId.value;
  const request = selection;
  authorizing.value = true;
  error.value = '';
  const pending = (async () => {
    await accounts.startReauth(id, 'rules');
    return backendOauthStatus(id);
  })();
  pendingChanges.set(id, pending);
  try {
    const oauth = await pending;
    if (request !== selection) return;
    granted.value = hasOptionalGrant(provider, 'rules', oauth.granted_scopes);
    if (!granted.value) error.value = t('backend.errors.vacationPermissionRequired');
  } catch (cause) {
    if (request === selection) error.value = backendErrorLabel(cause);
  } finally {
    pendingChanges.delete(id);
    if (request === selection) authorizing.value = false;
  }
}

function parseLocalDateTime(value: string, original?: string | null): Date | null {
  if (!value) return null;
  // Keep the original instant at minute precision in the UI, including the
  // second occurrence of a repeated hour when daylight saving time ends.
  const prior = original ? new Date(original) : null;
  if (prior && localDateTime(prior) === value) return prior;
  const parsed = new Date(value);
  if (localDateTime(parsed) !== value) {
    throw new Error(t('backend.errors.vacationInvalidDateTime'));
  }
  return parsed;
}

function vacationWindow(): { startsAt: string | null; endsAt: string | null } {
  if (showWindow.value) {
    try {
      if (startInput.value?.validity.badInput || endInput.value?.validity.badInput) {
        throw new Error(t('backend.errors.vacationInvalidDateTime'));
      }
      const start = parseLocalDateTime(startsAt.value, persisted.value?.starts_at);
      const end = parseLocalDateTime(endsAt.value, persisted.value?.ends_at);
      if (oauthProvider.value === 'outlook' && (start === null) !== (end === null)) {
        throw new Error(t('backend.errors.vacationOutlookWindowRequired'));
      }
      if (start && end && start >= end) {
        throw new Error(t('backend.errors.vacationInvalidWindowOrder'));
      }
      return { startsAt: start?.toISOString() ?? null, endsAt: end?.toISOString() ?? null };
    } catch (cause) {
      // An invalid draft schedule must not prevent turning off a reply.
      if (enabled.value) throw cause;
    }
  }
  return { startsAt: null, endsAt: null };
}

async function save() {
  if (!canEdit.value) return;
  const id = accountId.value;
  const request = selection;
  error.value = '';
  saved.value = false;
  try {
    const window = vacationWindow();
    saving.value = true;
    const pending = backendSetVacation({
      accountId: id,
      enabled: enabled.value,
      subject: subject.value || null,
      body: body.value,
      ...window,
      onlyContacts: oauthProvider.value !== null && onlyContacts.value,
    });
    pendingChanges.set(id, pending);
    const result = await pending;
    if (request !== selection) return;
    applyVacation(result);
    remoteUnconfirmed.value = !result.remote_confirmed;
    saved.value = result.remote_confirmed;
  } catch (cause) {
    if (request !== selection) return;
    const key = backendErrorKey(cause);
    if (saving.value) remoteUnconfirmed.value = true;
    if (key === PERMISSION_REQUIRED) granted.value = false;
    error.value = backendErrorLabel(cause);
  } finally {
    pendingChanges.delete(id);
    if (request === selection) saving.value = false;
  }
}
</script>

<template>
  <section :aria-busy="loading || saving || authorizing">
    <h3 class="settings-page-title">{{ $t('settings.sections.vacation.label') }}</h3>
    <p class="hint">{{ $t('settings.vacation.hint') }}</p>

    <!-- Rows like every other section: the switch on the right, the reply
         itself as one card that opens up while the switch is on. -->
    <div class="setting-group">
      <label class="setting-row">
        <span class="setting-label">{{ $t('settings.vacation.account') }}</span>
        <select v-model="accountId">
          <option v-for="a in accounts.emailAccounts" :key="a.id" :value="a.id">
            {{ a.displayName }} &lt;{{ a.email }}&gt;
          </option>
        </select>
      </label>
      <!-- An account without a server-side reply to set: say so instead of
           offering a switch that would do nothing. IMAP gets one through
           its server rules (Sieve). -->
      <div v-if="loaded && !canSetReply" class="setting-row setting-row--single">
        <p class="notice" role="note">
          <AppIcon class="notice__icon" :icon="TriangleAlert" />
          <span v-if="isImapAccount && sieve?.server_active">{{ $t('settings.vacation.imapNoVacation') }}</span>
          <span v-else-if="isImapAccount">{{ $t('settings.vacation.imapServerRulesHint') }}</span>
          <span v-else>{{ $t('settings.vacation.imapWarning') }}</span>
          <AppButton v-if="webmail" class="notice__action" variant="secondary" size="sm" @click="openWebmail">
            {{ $t('settings.vacation.openWebmail') }}
          </AppButton>
        </p>
      </div>
      <div v-if="canSetReply" class="setting-row">
        <span class="setting-label">{{ $t('settings.vacation.enable') }}</span>
        <ToggleSwitch v-model="enabled" :disabled="!canEdit" :label="$t('settings.vacation.enable')" />
      </div>
    </div>

    <p v-if="loading" class="status" role="status">{{ $t('common.loading') }}</p>
    <AppBanner v-if="remoteUnconfirmed" :title="$t('settings.vacation.remoteUnconfirmed')" />
    <AppBanner v-if="needsPermission" :title="$t('settings.vacation.permissionHint')" variant="card">
      <template #actions>
        <AppButton size="sm" :disabled="authorizing" @click="grantPermission">
          {{ authorizing ? $t('common.loading') : $t('settings.vacation.grantPermission') }}
        </AppButton>
      </template>
    </AppBanner>

    <div v-if="loaded && enabled && canSetReply" class="editor">
      <label class="field">
        <span>{{ $t('common.subject') }}</span>
        <input v-model="subject" :disabled="!canEdit" />
      </label>
      <label class="field">
        <span>{{ $t('settings.vacation.bodyLabel') }}</span>
        <textarea v-model="body" rows="6" :disabled="!canEdit" />
      </label>
      <p v-if="!showWindow" class="hint">{{ $t('settings.vacation.imapNoWindow') }}</p>
      <!-- Run both: Satchel's script goes first, so its reply is the one sent. -->
      <p v-if="serverVacation && sieve?.activation_mode === 'wrapper'" class="hint">
        {{ $t('settings.vacation.imapWrapperOrder', { script: sieve.previous_active_script ?? '' }) }}
      </p>
      <p v-if="oauthProvider === 'outlook'" class="hint">{{ $t('settings.vacation.outlookWindowHint') }}</p>
      <div v-if="showWindow" class="pair">
        <label class="field">
          <span>{{ $t('common.from') }}</span>
          <input ref="startInput" v-model="startsAt" type="datetime-local" step="60" :disabled="!canEdit" />
        </label>
        <label class="field">
          <span>{{ $t('settings.vacation.until') }}</span>
          <input ref="endInput" v-model="endsAt" type="datetime-local" step="60" :disabled="!canEdit" />
        </label>
      </div>
      <div v-if="oauthProvider" class="setting-row setting-row--inline">
        <span class="setting-label">{{ $t('settings.vacation.onlyContacts') }}</span>
        <ToggleSwitch v-model="onlyContacts" :disabled="!canEdit" :label="$t('settings.vacation.onlyContacts')" />
      </div>
    </div>

    <div v-if="canSetReply" class="actions">
      <AppButton variant="primary" size="sm" :disabled="!canEdit" @click="save">
        {{ saving ? $t('common.saving') : $t('common.save') }}
      </AppButton>
    </div>
    <p v-if="saved" class="status" role="status">{{ $t('settings.vacation.saved') }}</p>
    <AppBanner v-if="error" :title="error" tone="danger">
      <template v-if="!loaded" #actions>
        <AppButton size="sm" @click="loadVacation(accountId)">{{ $t('common.retry') }}</AppButton>
        <AppButton v-if="isImapAccount && webmail" size="sm" @click="openWebmail">
          {{ $t('settings.vacation.openWebmail') }}
        </AppButton>
      </template>
    </AppBanner>
  </section>
</template>

<style scoped>
.notice {
  display: flex;
  align-items: flex-start;
  gap: var(--space-sm);
  margin: 0;
  padding: var(--space-sm) var(--space-md);
  border: 1px solid color-mix(in srgb, var(--accent-amber) 35%, transparent);
  border-radius: var(--radius-sm);
  background: color-mix(in srgb, var(--accent-amber) 8%, transparent);
  color: var(--text-primary);
  font-size: var(--font-size-sm);
  line-height: 1.45;
}
.notice__action {
  flex-shrink: 0;
  margin-inline-start: auto;
}

.notice__icon {
  flex-shrink: 0;
  margin-top: 2px;
  color: var(--accent-amber);
}

.pair { display: grid; grid-template-columns: 1fr 1fr; gap: var(--space-md); }
/* A switch inside the form card: no row padding of its own. */
.setting-row.setting-row--inline { padding: 0; }

@media (max-width: 520px) {
  .pair { grid-template-columns: minmax(0, 1fr); }
}
</style>

<style scoped src="./settingsForms.css"></style>

<style scoped src="./settingsRows.css"></style>
