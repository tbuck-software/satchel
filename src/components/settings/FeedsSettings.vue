<script setup lang="ts">
import { computed, nextTick, onMounted, ref } from 'vue';
import { Plus, Rss } from 'lucide';
import { useI18n } from 'vue-i18n';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import ColorSwatchPicker from '@/components/ui/ColorSwatchPicker.vue';
import CollectionLoadState from '@/components/ui/CollectionLoadState.vue';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';
import ToggleSwitch from '@/components/ui/ToggleSwitch.vue';
import { ACCOUNT_COLORS } from '@/config/accountColors';
import { useConfirm } from '@/composables/useConfirm';
import { useToast } from '@/composables/useToast';
import { backendChooseSavePath, type BackendFeedPreview, type BackendSource } from '@/services/backend';
import { useAccountsStore } from '@/stores/accounts';
import { useFeedsStore } from '@/stores/feeds';
import { useFeedsManagement } from '@/stores/feedsManagement';
import { useThreadsStore } from '@/stores/threads';
import { backendErrorKey, translateBackendError } from '@/utils/backendErrors';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { feedOrigin } from '@/utils/feedAddress';
import { formatMoment } from '@/utils/listTime';

/**
 * Feeds: what Satchel subscribes to. Each feed is an account of its own; its
 * items are triaged like mail in the Feeds list. New feeds stay out of the
 * Inbox until a feed is switched to deliver there, and notify only when asked.
 */
const { t } = useI18n();
const { ask } = useConfirm();
const toast = useToast();
const feeds = useFeedsStore();
const manage = useFeedsManagement();
const accounts = useAccountsStore();
const threads = useThreadsStore();

const INTERVALS = [5, 15, 30, 60, 360, 1440] as const;
const intervalOptions = computed(() => INTERVALS.map((minutes) => ({
  value: minutes,
  label: minutes < 60
    ? t('feeds.intervalMinutes', { count: minutes }, minutes)
    : t('feeds.intervalHours', { count: minutes / 60 }, minutes / 60),
})));
const swatches = computed(() => ACCOUNT_COLORS.map((color) => ({
  value: color.value,
  label: t(`accountAppearance.colors.${color.id}`),
})));
const deliveryOptions = computed(() => [
  { value: 'feed', label: t('feeds.delivery.feedOnly') },
  { value: 'inbox', label: t('feeds.delivery.feedAndInbox') },
]);

// ── Local network ──
/** A local address is read only after a yes, given per feed and for one origin. */
function confirmLocalNetwork(origin: string): Promise<boolean> {
  return ask({
    title: t('feeds.local.title'),
    body: t('feeds.local.body', { origin }),
    confirmLabel: t('feeds.local.confirm'),
  });
}

function needsLocalNetwork(error: unknown): boolean {
  return backendErrorKey(error) === 'backend.errors.feedLocalNetworkRequired';
}

async function previewAsking(address: string): Promise<BackendFeedPreview> {
  try {
    return await manage.preview(address);
  } catch (error) {
    const origin = needsLocalNetwork(error) ? feedOrigin(address) : null;
    if (!origin || !(await confirmLocalNetwork(origin))) throw error;
    return manage.preview(address, origin);
  }
}

// ── Add ──
const adding = ref(false);
const url = ref('');
const lookupBusy = ref(false);
const lookupError = ref('');
const found = ref<BackendFeedPreview | null>(null);
const name = ref('');
const color = ref<string>(ACCOUNT_COLORS[1].value);
const pollMinutes = ref(30);
const deliver = ref('feed');
const notify = ref(false);
const subscribing = ref(false);
const urlInput = ref<HTMLInputElement | null>(null);

function startAdding() {
  adding.value = true;
  void nextTick(() => urlInput.value?.focus());
}

function cancelAdding() {
  adding.value = false;
  url.value = '';
  found.value = null;
  lookupError.value = '';
  name.value = '';
  pollMinutes.value = 30;
  deliver.value = 'feed';
  notify.value = false;
}

async function lookUp() {
  const address = url.value.trim();
  if (!address || lookupBusy.value) return;
  lookupBusy.value = true;
  lookupError.value = '';
  found.value = null;
  try {
    const preview = await previewAsking(address);
    found.value = preview;
    name.value = preview.title || new URL(preview.feed_url).hostname;
  } catch (error) {
    lookupError.value = translateBackendError(error) ?? t('feeds.lookupFailed');
  } finally {
    lookupBusy.value = false;
  }
}

async function subscribe() {
  if (!found.value || !name.value.trim() || subscribing.value) return;
  subscribing.value = true;
  try {
    const feed = await manage.create({
      name: name.value.trim(),
      url: found.value.feed_url,
      color: color.value,
      pollMinutes: pollMinutes.value,
      notify: notify.value,
      deliverToInbox: deliver.value === 'inbox',
      localNetworkOrigin: found.value.local_network_origin ?? undefined,
    });
    await Promise.all([accounts.load(), threads.load()]);
    toast.success(t('feeds.subscribed', { name: feed.display_name }));
    cancelAdding();
  } catch (error) {
    toast.error(t('feeds.subscribeFailed', { error: backendErrorLabel(error) }));
  } finally {
    subscribing.value = false;
  }
}

// ── Rows ──
const editing = ref<string | null>(null);
const busyIds = ref(new Set<string>());

function toggleEditing(id: string) {
  editing.value = editing.value === id ? null : id;
}

async function guarded(id: string, work: () => Promise<void>) {
  busyIds.value.add(id);
  try {
    await work();
  } catch (error) {
    toast.error(backendErrorLabel(error));
  } finally {
    busyIds.value.delete(id);
  }
}

async function change(feed: BackendSource, patch: Parameters<typeof manage.update>[1]) {
  await guarded(feed.id, async () => {
    await manage.update(feed.id, patch);
    // A feed that moves in or out of the Inbox changes what the lists hold.
    await Promise.all([accounts.load(), threads.load()]);
  });
}

async function rename(feed: BackendSource, event: Event) {
  const next = (event.target as HTMLInputElement).value.trim();
  if (!next || next === feed.display_name) {
    (event.target as HTMLInputElement).value = feed.display_name;
    return;
  }
  await change(feed, { name: next });
}

async function fetchNow(feed: BackendSource) {
  await guarded(feed.id, async () => {
    const imported = await manage.poll(feed.id);
    await Promise.all([accounts.load(), threads.load()]);
    toast.info(imported > 0
      ? t('feeds.fetched', { count: imported }, imported)
      : t('feeds.fetchedNothing'));
  });
}

async function setLocalNetwork(feed: BackendSource, allow: boolean) {
  if (!allow) return change(feed, { allowLocalNetwork: false });
  // Taken before the dialog: what it shows is what gets allowed.
  const origin = feedOrigin(feed.identity);
  if (!origin || !(await confirmLocalNetwork(origin))) return;
  let allowed = false;
  await guarded(feed.id, async () => {
    try {
      await manage.update(feed.id, { allowLocalNetwork: true, localNetworkOrigin: origin });
      allowed = true;
    } catch (error) {
      if (!needsLocalNetwork(error)) throw error;
      // The feed moved while the dialog was open.
      await feeds.load();
      toast.warning(t('feeds.local.changed'));
    }
  });
  // Clears the recorded refusal right away.
  if (allowed) await fetchNow(feed);
}

async function remove(feed: BackendSource) {
  const confirmed = await ask({
    title: t('feeds.removeTitle', { name: feed.display_name }),
    body: t('feeds.removeBody'),
    confirmLabel: t('feeds.removeConfirm'),
    tone: 'danger',
  });
  if (!confirmed) return;
  await guarded(feed.id, async () => {
    await manage.remove(feed.id);
    await Promise.all([accounts.load(), threads.load()]);
    toast.success(t('feeds.removed', { name: feed.display_name }));
  });
}

function hostOf(address: string): string {
  try {
    return new URL(address).hostname;
  } catch {
    return address;
  }
}

function errorText(feed: BackendSource): string | null {
  if (!feed.last_sync_error) return null;
  return translateBackendError(feed.last_sync_error) ?? t('feeds.lookupFailed');
}

function intervalLabel(minutes: number): string {
  return intervalOptions.value.find((option) => option.value === minutes)?.label
    ?? t('feeds.intervalMinutes', { count: minutes }, minutes);
}

function summary(feed: BackendSource): string {
  const parts = [hostOf(feed.identity)];
  if (feed.paused) parts.push(t('feeds.paused'));
  else parts.push(t('feeds.every', { interval: intervalLabel(feed.poll_minutes) }));
  if (feed.deliver_to_inbox) parts.push(t('feeds.delivery.inboxTag'));
  if (feed.notify) parts.push(t('feeds.notifyTag'));
  if (feed.allow_local_network) parts.push(t('feeds.local.tag'));
  return parts.join(' · ');
}

function fetchedText(feed: BackendSource): string {
  const moment = formatMoment(feed.last_sync_at);
  return moment ? t('feeds.lastFetched', { when: moment }) : t('feeds.neverFetched');
}

// ── OPML ──
const opmlInput = ref<HTMLInputElement | null>(null);
const opmlBusy = ref(false);

async function importOpml(event: Event) {
  const input = event.target as HTMLInputElement;
  const file = input.files?.[0];
  input.value = '';
  if (!file) return;
  opmlBusy.value = true;
  try {
    const result = await manage.importOpml(await file.text(), {
      pollMinutes: 30,
      notify: false,
      deliverToInbox: false,
    });
    await Promise.all([accounts.load(), threads.load()]);
    const message = t('feeds.opml.imported', { created: result.created, skipped: result.skipped, errors: result.errors.length });
    if (result.errors.length) toast.warning(message);
    else toast.success(message);
  } catch (error) {
    toast.error(t('feeds.opml.importFailed', { error: backendErrorLabel(error) }));
  } finally {
    opmlBusy.value = false;
  }
}

async function exportOpml() {
  opmlBusy.value = true;
  try {
    const path = await backendChooseSavePath({
      suggestedName: 'satchel-feeds.opml',
      filterName: t('feeds.opml.fileType'),
      extensions: ['opml'],
    });
    if (!path) return;
    const count = await manage.exportOpml(path);
    toast.success(t('feeds.opml.exported', { count }, count));
  } catch (error) {
    toast.error(t('feeds.opml.exportFailed', { error: backendErrorLabel(error) }));
  } finally {
    opmlBusy.value = false;
  }
}

// ── Sources from before feeds (scripts, incoming webhooks) ──
const otherSources = ref<BackendSource[]>([]);

async function loadOtherSources() {
  try {
    otherSources.value = await manage.listOtherSources();
  } catch {
    // The feeds list reports its own load failure; this section just stays hidden.
    otherSources.value = [];
  }
}

async function removeOther(source: BackendSource) {
  const confirmed = await ask({
    title: t('feeds.others.removeTitle', { name: source.display_name }),
    body: t('feeds.others.removeBody'),
    confirmLabel: t('feeds.others.removeConfirm'),
    tone: 'danger',
  });
  if (!confirmed) return;
  await guarded(source.id, async () => {
    await manage.removeOtherSource(source.id);
    otherSources.value = otherSources.value.filter((entry) => entry.id !== source.id);
    await Promise.all([accounts.load(), threads.load()]);
    toast.success(t('feeds.others.removed', { name: source.display_name }));
  });
}

onMounted(() => {
  void feeds.load();
  void loadOtherSources();
});
</script>

<template>
  <section class="feeds-settings" :aria-label="$t('settings.sections.feeds.label')">
    <header class="feeds-settings__head">
      <h3 class="settings-page-title">{{ $t('settings.sections.feeds.label') }}</h3>
      <p>{{ $t('feeds.description') }}</p>
    </header>

    <CollectionLoadState
      :loading="feeds.loading"
      :failed="feeds.loadFailed"
      :has-content="feeds.items.length > 0"
      :error-label="$t('feeds.loadFailed')"
      @retry="feeds.load()"
    />

    <div class="setting-group">
      <template v-for="feed in feeds.items" :key="feed.id">
        <div class="setting-row feed-row" :class="{ 'feed-row--paused': feed.paused }">
          <div class="setting-info">
            <span class="setting-label feed-row__name">
              <span class="feed-row__orb" :style="{ background: feed.color ?? undefined }" aria-hidden="true" />
              {{ feed.display_name }}
            </span>
            <span class="setting-hint feed-row__summary" :title="feed.identity">{{ summary(feed) }}</span>
            <span v-if="errorText(feed)" class="feed-row__error" role="status">
              {{ $t('feeds.error', { reason: errorText(feed) }) }}
            </span>
            <span v-else class="setting-hint">{{ fetchedText(feed) }}</span>
          </div>
          <div class="feeds-settings__actions">
            <AppButton
              variant="ghost"
              size="sm"
              :aria-expanded="editing === feed.id"
              @click="toggleEditing(feed.id)"
            >
              {{ editing === feed.id ? $t('common.done') : $t('common.edit') }}
            </AppButton>
          </div>
        </div>
        <div v-if="editing === feed.id" class="feed-editor" role="group" :aria-label="$t('feeds.settingsFor', { name: feed.display_name })">
          <label class="field">
            <span class="setting-label">{{ $t('common.name') }}</span>
            <input :value="feed.display_name" maxlength="160" @change="rename(feed, $event)" />
          </label>
          <div class="field">
            <span class="setting-label">{{ $t('feeds.color') }}</span>
            <ColorSwatchPicker
              :model-value="feed.color ?? ''"
              :options="swatches"
              :label="$t('feeds.colorFor', { name: feed.display_name })"
              @update:model-value="change(feed, { color: $event })"
            />
          </div>
          <label class="field">
            <span class="setting-label">{{ $t('feeds.interval') }}</span>
            <select :value="feed.poll_minutes" @change="change(feed, { pollMinutes: Number(($event.target as HTMLSelectElement).value) })">
              <option v-for="option in intervalOptions" :key="option.value" :value="option.value">{{ option.label }}</option>
            </select>
          </label>
          <div class="field">
            <span class="setting-label">{{ $t('feeds.delivery.label') }}</span>
            <SegmentedControl
              :options="deliveryOptions"
              :model-value="feed.deliver_to_inbox ? 'inbox' : 'feed'"
              :aria-label="$t('feeds.delivery.label')"
              @update:model-value="change(feed, { deliverToInbox: $event === 'inbox' })"
            />
            <span class="setting-hint">{{ $t('feeds.delivery.hint') }}</span>
          </div>
          <div class="feed-editor__switches">
            <ToggleSwitch
              :model-value="feed.notify"
              @update:model-value="change(feed, { notify: $event })"
            >{{ $t('feeds.notify') }}</ToggleSwitch>
            <ToggleSwitch
              :model-value="feed.paused"
              @update:model-value="change(feed, { paused: $event })"
            >{{ $t('feeds.pause') }}</ToggleSwitch>
          </div>
          <div v-if="feed.allow_local_network || needsLocalNetwork(feed.last_sync_error)" class="field">
            <ToggleSwitch
              :model-value="feed.allow_local_network"
              :disabled="busyIds.has(feed.id)"
              @update:model-value="setLocalNetwork(feed, $event)"
            >{{ $t('feeds.local.toggle') }}</ToggleSwitch>
            <span class="setting-hint">{{ $t('feeds.local.hint') }}</span>
          </div>
          <div class="feed-editor__actions">
            <AppButton variant="secondary" size="sm" :disabled="busyIds.has(feed.id)" @click="fetchNow(feed)">
              {{ $t('feeds.fetchNow') }}
            </AppButton>
            <AppButton variant="ghost" size="sm" :disabled="busyIds.has(feed.id)" @click="remove(feed)">
              {{ $t('common.remove') }}
            </AppButton>
          </div>
        </div>
      </template>

      <div v-if="!feeds.items.length && feeds.loaded && !adding" class="setting-row setting-row--single">
        <span class="setting-hint">{{ $t('feeds.emptyList') }}</span>
      </div>

      <form v-if="adding" class="setting-row setting-row--single feed-add" @submit.prevent="lookUp">
        <div class="feed-add__fields">
          <label class="field">
            <span class="setting-label">{{ $t('feeds.address') }}</span>
            <span class="feed-add__lookup">
              <input
                ref="urlInput"
                v-model="url"
                type="url"
                inputmode="url"
                autocomplete="off"
                :placeholder="$t('feeds.addressPlaceholder')"
                @input="found = null"
              />
              <AppButton type="submit" variant="secondary" size="sm" :disabled="!url.trim() || lookupBusy">
                {{ lookupBusy ? $t('feeds.lookingUp') : $t('feeds.lookUp') }}
              </AppButton>
            </span>
            <span class="setting-hint">{{ $t('feeds.addressHint') }}</span>
          </label>
          <p v-if="lookupError" class="feed-row__error" role="alert">{{ lookupError }}</p>

          <template v-if="found">
            <div class="feed-preview" role="status">
              <strong class="feed-preview__title">
                <AppIcon :icon="Rss" size="sm" />
                {{ found.title || found.feed_url }}
              </strong>
              <span v-if="found.feed_url !== url.trim()" class="setting-hint">
                {{ $t('feeds.foundAt', { url: found.feed_url }) }}
              </span>
              <ul v-if="found.items.length" class="feed-preview__items" :aria-label="$t('feeds.latest')">
                <li v-for="item in found.items" :key="item.url ?? item.title">{{ item.title }}</li>
              </ul>
              <span v-else class="setting-hint">{{ $t('feeds.noArticlesYet') }}</span>
              <span v-if="found.local_network_origin" class="setting-hint">{{ $t('feeds.local.preview') }}</span>
            </div>
            <label class="field">
              <span class="setting-label">{{ $t('common.name') }}</span>
              <input v-model="name" maxlength="160" required />
            </label>
            <div class="field">
              <span class="setting-label">{{ $t('feeds.color') }}</span>
              <ColorSwatchPicker v-model="color" :options="swatches" :label="$t('feeds.colorNew')" />
            </div>
            <label class="field">
              <span class="setting-label">{{ $t('feeds.interval') }}</span>
              <select v-model.number="pollMinutes">
                <option v-for="option in intervalOptions" :key="option.value" :value="option.value">{{ option.label }}</option>
              </select>
            </label>
            <div class="field">
              <span class="setting-label">{{ $t('feeds.delivery.label') }}</span>
              <SegmentedControl v-model="deliver" :options="deliveryOptions" :aria-label="$t('feeds.delivery.label')" />
              <span class="setting-hint">{{ $t('feeds.delivery.hint') }}</span>
            </div>
            <ToggleSwitch v-model="notify">{{ $t('feeds.notify') }}</ToggleSwitch>
          </template>

          <div class="feed-add__actions">
            <AppButton variant="ghost" size="sm" @click="cancelAdding">{{ $t('common.cancel') }}</AppButton>
            <AppButton
              v-if="found"
              variant="primary"
              size="sm"
              :disabled="!name.trim() || subscribing"
              @click="subscribe"
            >
              {{ $t('feeds.subscribe') }}
            </AppButton>
          </div>
        </div>
      </form>

      <div v-else class="setting-row setting-row--single">
        <div class="feeds-settings__actions">
          <AppButton variant="secondary" size="sm" @click="startAdding">
            <template #icon><AppIcon :icon="Plus" /></template>
            {{ $t('feeds.add') }}
          </AppButton>
          <AppButton variant="ghost" size="sm" :disabled="opmlBusy" @click="opmlInput?.click()">
            {{ $t('feeds.opml.import') }}
          </AppButton>
          <AppButton variant="ghost" size="sm" :disabled="opmlBusy || !feeds.items.length" @click="exportOpml">
            {{ $t('feeds.opml.export') }}
          </AppButton>
          <input
            ref="opmlInput"
            class="feeds-settings__file"
            type="file"
            accept=".opml,.xml,text/xml,application/xml"
            tabindex="-1"
            :aria-label="$t('feeds.opml.import')"
            @change="importOpml"
          />
        </div>
      </div>
    </div>

    <template v-if="otherSources.length">
      <header class="feeds-settings__head">
        <h4 class="setting-label">{{ $t('feeds.others.title') }}</h4>
        <p>{{ $t('feeds.others.description') }}</p>
      </header>
      <div class="setting-group">
        <div v-for="source in otherSources" :key="source.id" class="setting-row">
          <div class="setting-info">
            <span class="setting-label">{{ source.display_name }}</span>
            <span class="setting-hint">{{ $t(source.kind === 'script' ? 'feeds.others.kindScript' : 'feeds.others.kindWebhook') }}</span>
          </div>
          <div class="feeds-settings__actions">
            <AppButton variant="ghost" size="sm" :disabled="busyIds.has(source.id)" @click="removeOther(source)">
              {{ $t('common.remove') }}
            </AppButton>
          </div>
        </div>
      </div>
    </template>
  </section>
</template>

<style scoped>
.feeds-settings {
  display: grid;
  gap: var(--space-md);
}

.feeds-settings__head h3,
.feeds-settings__head p {
  margin: 0;
}

.feeds-settings__head p {
  margin-top: var(--space-xs);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.feeds-settings__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-sm);
}

.feeds-settings__file {
  display: none;
}

.feed-row__name {
  display: flex;
  align-items: center;
  gap: var(--space-sm);
  min-width: 0;
}

.feed-row__orb {
  flex: none;
  width: 10px;
  height: 10px;
  border-radius: var(--radius-full);
}

.feed-row--paused .feed-row__name {
  color: var(--text-secondary);
}

.feed-row__summary {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.feed-row__error {
  margin: 0;
  color: var(--accent-red);
  font-size: var(--font-size-sm);
}

.feed-editor {
  display: grid;
  gap: var(--space-md);
  padding: var(--space-md) var(--space-lg) var(--space-lg);
  border-top: 1px solid var(--border-color-muted);
  background: var(--bg-raised);
}

.feed-editor__switches {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-lg);
}

.feed-editor__actions,
.feed-add__actions {
  display: flex;
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: var(--space-sm);
}

.feed-add__fields {
  display: grid;
  gap: var(--space-md);
  width: 100%;
}

.feed-add__lookup {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: var(--space-sm);
}

.feed-preview {
  display: grid;
  gap: var(--space-xs);
  padding: var(--space-md);
  border: 1px solid var(--border-color-muted);
  border-radius: var(--radius-sm);
  background: var(--bg-raised);
}

.feed-preview__title {
  display: flex;
  align-items: center;
  gap: var(--space-xs);
  color: var(--text-primary);
}

.feed-preview__items {
  margin: 0;
  padding-left: var(--space-lg);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.field {
  display: grid;
  gap: var(--space-xs);
}

.field input,
.field select {
  min-width: 0;
  padding: 8px 10px;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-surface);
  color: var(--text-primary);
  font: inherit;
  font-size: var(--font-size-sm);
}

.setting-row.feed-add > :last-child {
  justify-self: stretch;
}
</style>

<style scoped src="./settingsRows.css"></style>
