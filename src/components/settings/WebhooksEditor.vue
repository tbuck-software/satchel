<script setup lang="ts">
import { computed, nextTick, onMounted, ref } from 'vue';
import { Plus } from 'lucide';
import { useI18n } from 'vue-i18n';
import AppButton from '@/components/ui/AppButton.vue';
import AppCheckbox from '@/components/ui/AppCheckbox.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import CollectionLoadState from '@/components/ui/CollectionLoadState.vue';
import ToggleSwitch from '@/components/ui/ToggleSwitch.vue';
import { useConfirm } from '@/composables/useConfirm';
import { useToast } from '@/composables/useToast';
import {
  backendCommandsAvailable,
  backendListMailboxes,
  type BackendMailbox,
  type BackendWebhook,
  type BackendWebhookDelivery,
} from '@/services/backend';
import {
  backendDeleteWebhook,
  backendListWebhookDeliveries,
  backendListWebhooks,
  backendTestWebhook,
  backendUpsertWebhook,
} from '@/services/backend/webhooksAdmin';
import { writeClipboardText } from '@/services/clipboard';
import { useAccountsStore } from '@/stores/accounts';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { formatMoment } from '@/utils/listTime';
import { generateWebhookSecret } from '@/utils/webhookSecret';

/**
 * Webhooks: where Satchel posts when something happens. Outbound only; what is
 * sent is metadata about the event, and the editor says exactly which.
 */
const { t } = useI18n();
const { ask } = useConfirm();
const toast = useToast();
const accounts = useAccountsStore();

const EVENT_NAMES = ['message.received', 'thread.updated'] as const;

/** Read here rather than through the mailbox store, which would split that store out of the startup chunk. */
const mailboxes = ref<BackendMailbox[]>([]);
const webhooks = ref<BackendWebhook[]>([]);
const history = ref<BackendWebhookDelivery[]>([]);
/** `''` is a new webhook; otherwise the id being edited; `null` is no editor. */
const editingId = ref<string | null>(null);
const busy = ref(false);
const testing = ref(false);
const nameInput = ref<HTMLInputElement | null>(null);

const form = ref({
  name: '',
  url: '',
  events: [...EVENT_NAMES] as string[],
  includePreview: false,
  accountIds: [] as string[],
  folderIds: [] as string[],
  senders: '',
});
/** The stored filter could not be read; saving stays off until it is replaced on purpose. */
const filterUnreadable = ref(false);
/** A secret that was just made: the only time it can be read or copied. */
const freshSecret = ref<string | null>(null);
/** Whether `freshSecret` is already stored: copying it is then all that is left to do. */
const freshSecretStored = ref(false);
/** Whether saving drops the stored secret. */
const dropSecret = ref(false);
const sign = ref(true);

const editing = computed(() => (editingId.value ? webhooks.value.find((hook) => hook.id === editingId.value) ?? null : null));
const mailAccounts = computed(() => accounts.emailAccounts);
const eventDescriptions = computed(() => ({
  'message.received': t('webhooks.events.messageReceived'),
  'thread.updated': t('webhooks.events.threadUpdated'),
}));

/** A failed load is not an empty list: it gets a retry, not "No webhooks yet". */
const loadFailed = ref(false);
const loading = ref(false);

async function load() {
  if (!backendCommandsAvailable()) return;
  loading.value = true;
  try {
    webhooks.value = await backendListWebhooks();
    loadFailed.value = false;
  } catch {
    loadFailed.value = true;
  } finally {
    loading.value = false;
  }
}

function eventList(webhook: BackendWebhook): string[] {
  try {
    const parsed: unknown = JSON.parse(webhook.events_json);
    return Array.isArray(parsed) ? parsed.map((event) => String(event)) : [];
  } catch {
    return [];
  }
}

interface StoredFilter { account_ids: string[]; senders: string[]; folders: string[] }

const FILTER_KEYS = ['account_ids', 'senders', 'folders'];

/**
 * Reads a stored filter as strictly as the backend does. `null` means
 * unreadable, which the backend treats as "send nothing": the editor must not
 * turn it into an empty filter and write that back.
 */
function filterOf(webhook: BackendWebhook): StoredFilter | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(webhook.filter_json);
  } catch {
    return null;
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return null;
  const record = parsed as Record<string, unknown>;
  if (Object.keys(record).some((key) => !FILTER_KEYS.includes(key))) return null;
  const list = (key: string): string[] | null => {
    const value = record[key];
    if (value === undefined) return [];
    if (!Array.isArray(value)) return null;
    if (!value.every((entry) => typeof entry === 'string' && entry.trim() !== '')) return null;
    return value as string[];
  };
  const account_ids = list('account_ids');
  const senders = list('senders');
  const folders = list('folders');
  if (!account_ids || !senders || !folders) return null;
  return { account_ids, senders, folders };
}

function eventLabel(event: string): string {
  return event === 'message.received' ? t('webhooks.eventNames.messageReceived')
    : event === 'thread.updated' ? t('webhooks.eventNames.threadUpdated')
      : event;
}

function title(webhook: BackendWebhook): string {
  if (webhook.name) return webhook.name;
  try {
    return new URL(webhook.url).host;
  } catch {
    return webhook.url;
  }
}

/** A stored delivery error is a code: `http 500`, `timeout`, `connect` or `request`. */
function errorLabel(code: string | null): string {
  if (!code) return '';
  if (code.startsWith('http ')) return t('webhooks.error.http', { status: code.slice(5) });
  if (code === 'timeout') return t('webhooks.error.timeout');
  if (code === 'connect') return t('webhooks.error.connect');
  return t('webhooks.error.request');
}

function statusText(webhook: BackendWebhook): string {
  if (!webhook.last_delivery_status) return t('webhooks.noDeliveries');
  const when = formatMoment(webhook.last_delivery_at) ?? '';
  return webhook.last_delivery_status === 'delivered'
    ? t('webhooks.lastDelivered', { when })
    : t('webhooks.lastFailed', { when, reason: errorLabel(webhook.last_error) });
}

function summary(webhook: BackendWebhook): string {
  const parts = [eventList(webhook).map(eventLabel).join(', ') || t('webhooks.noEvents')];
  const filter = filterOf(webhook);
  if (!filter) parts.push(t('webhooks.filterUnreadableShort'));
  else if (filter.account_ids.length || filter.senders.length || filter.folders.length) parts.push(t('webhooks.filtered'));
  parts.push(webhook.has_secret ? t('webhooks.signed') : t('webhooks.unsigned'));
  return parts.join(' · ');
}

function startAdding() {
  editingId.value = '';
  form.value = { name: '', url: '', events: [...EVENT_NAMES], includePreview: false, accountIds: [], folderIds: [], senders: '' };
  filterUnreadable.value = false;
  history.value = [];
  sign.value = true;
  dropSecret.value = false;
  freshSecretStored.value = false;
  freshSecret.value = generateWebhookSecret();
  void nextTick(() => nameInput.value?.focus());
}

async function startEditing(webhook: BackendWebhook) {
  editingId.value = webhook.id;
  const filter = filterOf(webhook);
  filterUnreadable.value = filter === null;
  form.value = {
    name: webhook.name,
    url: webhook.url,
    events: eventList(webhook),
    includePreview: webhook.include_preview !== 0,
    accountIds: filter?.account_ids ?? [],
    folderIds: filter?.folders ?? [],
    senders: (filter?.senders ?? []).join('\n'),
  };
  freshSecret.value = null;
  freshSecretStored.value = false;
  dropSecret.value = false;
  sign.value = webhook.has_secret;
  history.value = [];
  void nextTick(() => nameInput.value?.focus());
  try {
    history.value = await backendListWebhookDeliveries(webhook.id, 10);
  } catch {
    history.value = [];
  }
}

function closeEditor() {
  editingId.value = null;
  freshSecret.value = null;
  history.value = [];
}

function newSecret() {
  freshSecret.value = generateWebhookSecret();
  freshSecretStored.value = false;
  dropSecret.value = false;
  sign.value = true;
}

function removeSecret() {
  freshSecret.value = null;
  dropSecret.value = true;
  sign.value = false;
}

async function copySecret() {
  if (!freshSecret.value) return;
  try {
    await writeClipboardText(freshSecret.value);
    toast.success(t('webhooks.secretCopied'));
  } catch (error) {
    toast.error(t('webhooks.secretCopyFailed', { error: backendErrorLabel(error) }));
  }
}

function toggleEvent(event: string, on: boolean) {
  form.value.events = on
    ? [...form.value.events, event]
    : form.value.events.filter((entry) => entry !== event);
}

function toggleAccount(id: string, on: boolean) {
  form.value.accountIds = on
    ? [...form.value.accountIds, id]
    : form.value.accountIds.filter((entry) => entry !== id);
}

function toggleFolder(id: string, on: boolean) {
  form.value.folderIds = on
    ? [...form.value.folderIds, id]
    : form.value.folderIds.filter((entry) => entry !== id);
}

/** Folders the user can pick, plus stored ids that no longer exist so they stay visible. */
const folderChoices = computed(() => {
  const known = mailboxes.value
    .filter((box) => box.mailbox_type !== 'aside')
    .map((box) => ({
      id: box.id,
      label: mailAccounts.value.length > 1 ? `${box.account_email} · ${box.name}` : box.name,
      missing: false,
    }));
  const ids = new Set(known.map((entry) => entry.id));
  const missing = form.value.folderIds
    .filter((id) => !ids.has(id))
    .map((id) => ({ id, label: t('webhooks.folderMissing'), missing: true }));
  return [...known, ...missing];
});

function senderList(): string[] {
  return form.value.senders.split(/[\n,]/).map((entry) => entry.trim()).filter(Boolean);
}

const sameSet = (left: string[], right: string[]) =>
  left.length === right.length && [...left].sort().join('\n') === [...right].sort().join('\n');

/** The test posts with what is stored, so unsaved edits to any of it must be saved first. */
const testNeedsSave = computed(() => {
  const stored = editing.value;
  if (!stored) return false;
  const secretChanged = dropSecret.value || (Boolean(freshSecret.value) && sign.value && !freshSecretStored.value);
  const filter = filterOf(stored);
  const filterChanged = filter === null
    ? !filterUnreadable.value
    : filterUnreadable.value
      || !sameSet(form.value.accountIds, filter.account_ids)
      || !sameSet(form.value.folderIds, filter.folders)
      || !sameSet(senderList(), filter.senders);
  return form.value.url.trim() !== stored.url
    || secretChanged
    || filterChanged
    || !sameSet(form.value.events, eventList(stored))
    || form.value.includePreview !== (stored.include_preview !== 0);
});

/** A sender filter never matches a thread change, so say so before saving it. */
const senderFilterHidesThreads = computed(() =>
  senderList().length > 0 && form.value.events.includes('thread.updated'));

async function save() {
  if (busy.value || filterUnreadable.value) return;
  busy.value = true;
  try {
    const saved = await backendUpsertWebhook({
      id: editingId.value || undefined,
      name: form.value.name.trim(),
      url: form.value.url.trim(),
      events: form.value.events,
      enabled: editing.value ? editing.value.enabled !== 0 : true,
      // A stored secret stays unless it is replaced or dropped here.
      secret: sign.value ? freshSecret.value ?? undefined : undefined,
      clearSecret: dropSecret.value || undefined,
      filter: { account_ids: form.value.accountIds, senders: senderList(), folders: form.value.folderIds },
      includePreview: form.value.includePreview,
    });
    await load();
    if (editingId.value === '' && freshSecret.value && sign.value) {
      // The editor stays open on the new webhook: this is the one chance to copy the secret.
      editingId.value = saved.id;
      freshSecretStored.value = true;
      dropSecret.value = false;
      toast.success(t('webhooks.savedCopySecret'));
    } else {
      closeEditor();
      toast.success(t('webhooks.saved'));
    }
  } catch (error) {
    toast.error(t('webhooks.saveFailed', { error: backendErrorLabel(error) }));
  } finally {
    busy.value = false;
  }
}

async function setEnabled(webhook: BackendWebhook, enabled: boolean) {
  const previous = webhook.enabled;
  // Optimistic: the switch has to move under the finger, not after a round trip.
  webhook.enabled = enabled ? 1 : 0;
  try {
    // Only what changed: name, filter, secret and preview stay as stored.
    await backendUpsertWebhook({ id: webhook.id, url: webhook.url, events: eventList(webhook), enabled });
  } catch (error) {
    webhook.enabled = previous;
    toast.error(t('webhooks.toggleFailed', { error: backendErrorLabel(error) }));
  }
}

async function sendTest() {
  const id = editingId.value;
  if (!id || testing.value) return;
  testing.value = true;
  try {
    await backendTestWebhook(id);
    toast.success(t('webhooks.testOk'));
  } catch (error) {
    toast.error(t('webhooks.testFailed', { error: backendErrorLabel(error) }));
  } finally {
    testing.value = false;
    await load();
    try {
      history.value = await backendListWebhookDeliveries(id, 10);
    } catch {
      history.value = [];
    }
  }
}

async function remove(webhook: BackendWebhook) {
  const confirmed = await ask({
    title: t('webhooks.deleteTitle'),
    body: t('webhooks.deleteConfirm', { url: webhook.url }),
    confirmLabel: t('webhooks.delete'),
    tone: 'danger',
  });
  if (!confirmed) return;
  try {
    await backendDeleteWebhook(webhook.id);
    webhooks.value = webhooks.value.filter((entry) => entry.id !== webhook.id);
    if (editingId.value === webhook.id) closeEditor();
    toast.success(t('webhooks.deleted', { url: webhook.url }));
  } catch (error) {
    toast.error(t('webhooks.deleteFailed', { error: backendErrorLabel(error) }));
  }
}

function repairFilter() {
  filterUnreadable.value = false;
}

onMounted(() => {
  void load();
  if (backendCommandsAvailable()) {
    backendListMailboxes().then((rows) => { mailboxes.value = rows; }, () => { mailboxes.value = []; });
  }
});
</script>

<template>
  <section class="webhooks" :aria-label="$t('settings.sections.webhooks.label')">
    <header class="webhooks__head">
      <h3 class="settings-page-title">{{ $t('settings.sections.webhooks.label') }}</h3>
      <p>{{ $t('webhooks.description') }}</p>
    </header>

    <details class="webhooks__sent">
      <summary>{{ $t('webhooks.sentTitle') }}</summary>
      <p>{{ $t('webhooks.sentIntro') }}</p>
      <ul>
        <li><code>{{ 'message.received' }}</code> — {{ $t('webhooks.sent.messageReceived') }}</li>
        <li><code>{{ 'thread.updated' }}</code> — {{ $t('webhooks.sent.threadUpdated') }}</li>
      </ul>
      <p>{{ $t('webhooks.sentNever') }}</p>
      <p>{{ $t('webhooks.sentSignature') }}</p>
    </details>

    <div class="setting-group">
      <template v-for="webhook in webhooks" :key="webhook.id">
        <div class="setting-row webhook-row">
          <div class="setting-info">
            <span class="setting-label webhook-name">{{ title(webhook) }}</span>
            <span class="setting-hint webhook-url" :title="webhook.url">{{ webhook.url }}</span>
            <span class="setting-hint webhook-events">{{ summary(webhook) }}</span>
            <span
              class="setting-hint webhook-status"
              :class="{ 'webhook-status--failed': webhook.last_delivery_status === 'failed' }"
            >
              {{ statusText(webhook) }}
              <template v-if="webhook.failed_count > 0"> · {{ $t('webhooks.failedCount', { count: webhook.failed_count }, webhook.failed_count) }}</template>
            </span>
          </div>
          <div class="webhooks__actions">
            <ToggleSwitch
              :model-value="webhook.enabled !== 0"
              :label="title(webhook)"
              @update:model-value="setEnabled(webhook, $event)"
            />
            <AppButton
              variant="ghost"
              size="sm"
              :aria-expanded="editingId === webhook.id"
              @click="editingId === webhook.id ? closeEditor() : startEditing(webhook)"
            >
              {{ editingId === webhook.id ? $t('common.done') : $t('common.edit') }}
            </AppButton>
          </div>
        </div>
      </template>

      <CollectionLoadState
        :loading="loading"
        :failed="loadFailed"
        :has-content="webhooks.length > 0"
        :error-label="$t('webhooks.loadFailed')"
        @retry="load"
      />

      <div v-if="webhooks.length === 0 && editingId === null && !loadFailed" class="setting-row setting-row--single">
        <span class="setting-hint">{{ $t('webhooks.empty') }}</span>
      </div>

      <form
        v-if="editingId !== null"
        class="setting-row setting-row--single webhooks__form"
        @submit.prevent="save"
      >
        <div class="webhooks__fields">
          <label class="field">
            <span class="setting-label">{{ $t('common.name') }}</span>
            <input ref="nameInput" v-model="form.name" maxlength="80" :placeholder="$t('webhooks.namePlaceholder')" />
          </label>
          <label class="field">
            <span class="setting-label">{{ $t('webhooks.url') }}</span>
            <input v-model="form.url" type="url" required :placeholder="$t('webhooks.urlPlaceholder')" />
            <span class="setting-hint">{{ $t('webhooks.urlHint') }}</span>
          </label>

          <fieldset class="field webhooks__group">
            <legend class="setting-label">{{ $t('webhooks.eventsLabel') }}</legend>
            <AppCheckbox
              v-for="event in EVENT_NAMES"
              :key="event"
              :model-value="form.events.includes(event)"
              @update:model-value="toggleEvent(event, $event)"
            >
              <strong>{{ eventLabel(event) }}</strong>
              <template #hint>{{ eventDescriptions[event] }}</template>
            </AppCheckbox>
          </fieldset>

          <ToggleSwitch v-model="form.includePreview">{{ $t('webhooks.includePreview') }}</ToggleSwitch>
          <p class="setting-hint">{{ $t('webhooks.includePreviewHint') }}</p>

          <div v-if="filterUnreadable" class="field webhooks__unreadable" role="alert">
            <span class="setting-label">{{ $t('webhooks.filterUnreadableTitle') }}</span>
            <p class="setting-hint">{{ $t('webhooks.filterUnreadableBody') }}</p>
            <AppButton variant="secondary" size="sm" @click="repairFilter">{{ $t('webhooks.filterRepair') }}</AppButton>
          </div>

          <fieldset v-if="mailAccounts.length > 1" class="field webhooks__group">
            <legend class="setting-label">{{ $t('webhooks.accountsLabel') }}</legend>
            <AppCheckbox
              v-for="account in mailAccounts"
              :key="account.id"
              :model-value="form.accountIds.includes(account.id)"
              @update:model-value="toggleAccount(account.id, $event)"
            >{{ account.email }}</AppCheckbox>
            <span class="setting-hint">{{ $t('webhooks.accountsHint') }}</span>
          </fieldset>

          <fieldset v-if="folderChoices.length" class="field webhooks__group">
            <legend class="setting-label">{{ $t('webhooks.foldersLabel') }}</legend>
            <AppCheckbox
              v-for="folder in folderChoices"
              :key="folder.id"
              :model-value="form.folderIds.includes(folder.id)"
              @update:model-value="toggleFolder(folder.id, $event)"
            >{{ folder.label }}</AppCheckbox>
            <span class="setting-hint">{{ $t('webhooks.foldersHint') }}</span>
          </fieldset>

          <label class="field">
            <span class="setting-label">{{ $t('webhooks.sendersLabel') }}</span>
            <textarea v-model="form.senders" rows="2" :placeholder="$t('webhooks.sendersPlaceholder')" />
            <span class="setting-hint">{{ $t('webhooks.sendersHint') }}</span>
          </label>
          <p v-if="senderFilterHidesThreads" class="setting-hint webhooks__warn" role="status">
            {{ $t('webhooks.senderFilterThreads') }}
          </p>

          <div class="field">
            <span class="setting-label">{{ $t('webhooks.secretLabel') }}</span>
            <div v-if="freshSecret && sign" class="webhooks__secret">
              <code class="webhooks__secret-value">{{ freshSecret }}</code>
              <AppButton variant="secondary" size="sm" @click="copySecret">{{ $t('common.copy') }}</AppButton>
            </div>
            <p v-if="freshSecret && sign" class="setting-hint">{{ $t('webhooks.secretOnce') }}</p>
            <p v-else-if="editing?.has_secret && !dropSecret" class="setting-hint">{{ $t('webhooks.secretStored') }}</p>
            <p v-else class="setting-hint">{{ $t('webhooks.secretNone') }}</p>
            <div class="webhooks__secret-actions">
              <AppButton variant="ghost" size="sm" @click="newSecret">
                {{ editing?.has_secret || freshSecret ? $t('webhooks.secretReplace') : $t('webhooks.secretCreate') }}
              </AppButton>
              <AppButton
                v-if="(editing?.has_secret && !dropSecret) || (freshSecret && sign)"
                variant="ghost"
                size="sm"
                @click="removeSecret"
              >
                {{ $t('webhooks.secretRemove') }}
              </AppButton>
            </div>
          </div>

          <div v-if="editing" class="field">
            <span class="setting-label">{{ $t('webhooks.historyLabel') }}</span>
            <p v-if="history.length === 0" class="setting-hint">{{ $t('webhooks.historyEmpty') }}</p>
            <ul v-else class="webhooks__history">
              <li
                v-for="row in history"
                :key="row.id"
                :class="{ 'webhooks__history--failed': row.status === 'failed' }"
              >
                <span>{{ formatMoment(row.updated_at) }}</span>
                <span>{{ row.event_name === 'webhook.test' ? $t('webhooks.eventNames.test') : eventLabel(row.event_name) }}</span>
                <span>
                  {{ row.status === 'delivered' ? $t('webhooks.delivery.delivered')
                    : row.status === 'failed' ? $t('webhooks.delivery.failed', { reason: errorLabel(row.last_error) })
                      : $t('webhooks.delivery.pending', { count: row.attempt_count }, row.attempt_count) }}
                </span>
              </li>
            </ul>
          </div>

          <div class="webhooks__form-actions">
            <AppButton
              v-if="editing"
              variant="ghost"
              size="sm"
              :disabled="testing || testNeedsSave"
              :title="testNeedsSave ? $t('webhooks.testUnsaved') : undefined"
              @click="sendTest"
            >
              {{ testing ? $t('webhooks.testing') : $t('webhooks.test') }}
            </AppButton>
            <AppButton v-if="editing" variant="ghost" size="sm" @click="remove(editing)">{{ $t('webhooks.delete') }}</AppButton>
            <span class="webhooks__spacer" />
            <AppButton variant="ghost" size="sm" @click="closeEditor">{{ $t('common.cancel') }}</AppButton>
            <AppButton type="submit" variant="primary" size="sm" :disabled="!form.url.trim() || busy || filterUnreadable">
              {{ editing ? $t('common.save') : $t('webhooks.add') }}
            </AppButton>
          </div>
        </div>
      </form>

      <div v-else class="setting-row setting-row--single">
        <AppButton variant="secondary" size="sm" @click="startAdding">
          <template #icon><AppIcon :icon="Plus" /></template>
          {{ $t('webhooks.new') }}
        </AppButton>
      </div>
    </div>
  </section>
</template>

<style scoped>
.webhooks {
  display: grid;
  gap: var(--space-md);
}

.webhooks__head h3,
.webhooks__head p {
  margin: 0;
}

.webhooks__head p {
  margin-top: var(--space-xs);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.webhooks__sent {
  padding: var(--space-md) var(--space-lg);
  border: 1px solid var(--border-color-muted);
  border-radius: var(--radius-md);
  background: var(--bg-surface);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.webhooks__sent summary {
  color: var(--text-primary);
  font-weight: var(--weight-medium);
  cursor: pointer;
}

.webhooks__sent p,
.webhooks__sent ul {
  margin: var(--space-sm) 0 0;
}

.webhooks__sent ul {
  padding-left: var(--space-lg);
}

.webhook-name,
.webhook-url {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.webhook-status--failed {
  color: var(--accent-red);
}

.webhooks__actions {
  display: flex;
  align-items: center;
  gap: var(--space-sm);
}

.webhooks__fields {
  display: grid;
  gap: var(--space-md);
  width: 100%;
}

.field {
  display: grid;
  gap: var(--space-xs);
  min-width: 0;
  margin: 0;
  padding: 0;
  border: 0;
}

.field input:not([type='checkbox']),
.field textarea {
  min-width: 0;
  padding: 8px 10px;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-surface);
  color: var(--text-primary);
  font: inherit;
  font-size: var(--font-size-sm);
}

.webhooks__group {
  gap: var(--space-sm);
}

.webhooks__warn {
  margin: 0;
  color: var(--accent-amber);
}

.webhooks__unreadable {
  padding: var(--space-sm);
  border: 1px solid var(--accent-amber);
  border-radius: var(--radius-md);
}

.webhooks__unreadable p {
  margin: 0;
}

.webhooks__secret {
  display: flex;
  align-items: center;
  gap: var(--space-sm);
}

.webhooks__secret-value {
  flex: 1;
  min-width: 0;
  overflow-wrap: anywhere;
  padding: 6px 8px;
  border-radius: var(--radius-xs);
  background: var(--bg-inset);
  font-size: var(--font-size-xs);
}

.webhooks__secret-actions,
.webhooks__form-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-sm);
}

.webhooks__spacer {
  flex: 1;
}

.webhooks__history {
  display: grid;
  gap: var(--space-2xs);
  margin: 0;
  padding: 0;
  list-style: none;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.webhooks__history li {
  display: grid;
  grid-template-columns: minmax(0, 1.2fr) minmax(0, 1fr) minmax(0, 1.4fr);
  gap: var(--space-sm);
}

.webhooks__history--failed {
  color: var(--accent-red);
}

.setting-row.webhooks__form > :last-child {
  justify-self: stretch;
}
</style>

<style scoped src="./settingsRows.css"></style>
