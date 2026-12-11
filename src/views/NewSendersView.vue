<script setup lang="ts">
import { Ban, Check, ChevronLeft, Globe } from 'lucide';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import CardButton from '@/components/ui/CardButton.vue';
import CountBadge from '@/components/ui/CountBadge.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import IconButton from '@/components/ui/IconButton.vue';
import PaneHeader from '@/components/ui/PaneHeader.vue';
import { computed, nextTick, onBeforeUnmount, ref } from 'vue';
import { useRouter } from 'vue-router';
import { registerListKeyboardNavigation } from '@/composables/useListKeyboardNavigation';
import { useNewSenderActions } from '@/composables/useNewSenderActions';
import { useSettingsStore } from '@/stores/settings';
import { useThreadsStore, type NewSenderGroup } from '@/stores/threads';
import { isPersonalMailboxDomain, senderDomain } from '@/utils/senderDomains';
import { detectSenderSpoofing } from '@/utils/senderSpoofing';
import { senderReviewInScope } from '@/utils/threadList';
import { selectMailListView } from '@/router/mailViews';
import Avatar from '@/components/common/Avatar.vue';
import { useI18n } from 'vue-i18n';

const router = useRouter();
const { t } = useI18n();
const settings = useSettingsStore();
const threads = useThreadsStore();
const newSenderActions = useNewSenderActions();

// The review is the Inbox's. Reached with `g n` from Spam or a folder, it
// shows the Inbox's senders rather than an empty page.
if (!senderReviewInScope({
  workflow: threads.workflowFilter,
  mailbox: threads.mailboxFilter,
  contactEmail: threads.activeContactEmail,
})) selectMailListView('inbox');

function accept(sender: NewSenderGroup) {
  newSenderActions.acceptSender(sender);
}

/** Domain-wide allow is only offered for organisation domains, never freemail. */
function allowableDomain(sender: NewSenderGroup): string {
  const domain = senderDomain(sender.senderEmail);
  return domain && !isPersonalMailboxDomain(domain) ? domain : '';
}

function acceptDomain(domain: string) {
  settings.acceptDomain(domain);
}

function acceptAll() {
  const senders = threads.newSenderStack?.senders ?? [];
  settings.acceptSenders(senders.map((sender) => sender.senderEmail));
}

function acceptExisting() {
  const senders = threads.newSenderStack?.senders ?? [];
  settings.completeSenderReviewSetup(senders.map((sender) => sender.senderEmail));
}

function openSender(sender: NewSenderGroup) {
  threads.selectThread(sender.topThreadId);
  void router.push({ name: 'inbox' });
}

// ── Keyboard: j/k between senders; the mail keys act on that sender's mail ──
const senders = computed(() => threads.newSenderStack?.senders ?? []);
const spoofing = computed(() => new Map(senders.value
  .map((sender) => [sender.id, detectSenderSpoofing(sender.displayName, sender.senderEmail)?.text ?? null])));
const focusIndex = ref(-1);
const listRef = ref<HTMLElement | null>(null);

/** The sender the keys act on; a handled sender leaves the list and the next one moves up. */
function focusedSender(): NewSenderGroup | undefined {
  const list = senders.value;
  return list.length > 0 && focusIndex.value >= 0 ? list[Math.min(focusIndex.value, list.length - 1)] : undefined;
}

function moveFocus(delta: 1 | -1): boolean {
  const count = senders.value.length;
  if (count === 0) return false;
  focusIndex.value = focusIndex.value < 0 ? 0 : Math.min(count - 1, Math.max(0, focusIndex.value + delta));
  void nextTick(() => listRef.value?.querySelectorAll<HTMLElement>('.sender-copy')[focusIndex.value]?.focus());
  return true;
}

onBeforeUnmount(registerListKeyboardNavigation({
  move: moveFocus,
  open: () => {
    const sender = focusedSender();
    if (!sender) return false;
    openSender(sender);
    return true;
  },
  back: () => false,
  targets: () => focusedSender()?.threadIds ?? [],
}));

async function block(sender: NewSenderGroup) {
  await newSenderActions.blockSender(
    sender,
    t('newSenders.blockAndMoveConfirm', { email: sender.senderEmail }),
  );
}
</script>

<template>
  <section class="new-senders-view">
    <PaneHeader :title="$t('newSenders.title')" :count="threads.newSenderStack?.count ?? 0">
      <template #leading>
        <IconButton size="sm" :title="$t('newSenders.backToInbox')" @click="router.push({ name: 'inbox' })">
          <AppIcon size="sm" :icon="ChevronLeft" />
        </IconButton>
      </template>
    </PaneHeader>

    <div class="new-senders-view__body">
      <AppBanner
        v-if="threads.newSenderStack?.senders.length"
        variant="card"
        tone="info"
        :title="!settings.senderReviewStartedAt ? $t('newSenders.bulk.existingTitle') : $t('newSenders.bulk.manyTitle')"
        :detail="!settings.senderReviewStartedAt ? $t('newSenders.bulk.existingHint') : $t('newSenders.bulk.manyHint')"
      >
        <template #actions>
          <AppButton v-if="!settings.senderReviewStartedAt" @click="acceptExisting" variant="primary" size="sm">
            {{ $t('thread.newSenders.acceptExisting', threads.newSenderStack.count) }}
          </AppButton>
          <AppButton v-else @click="acceptAll" variant="primary" size="sm">{{ $t('newSenders.bulk.acceptAll') }}</AppButton>
        </template>
      </AppBanner>

      <div v-if="senders.length" ref="listRef" class="new-senders-view__list">
        <article v-for="(sender, index) in senders" :key="sender.id" class="sender-row">
          <Avatar :name="sender.senderName" :email="sender.senderEmail" :size="36" />
          <CardButton class="sender-copy" @focus="focusIndex = index" @click="openSender(sender)">
            <strong class="sender-copy__name">
              {{ sender.senderName }}
              <CountBadge v-if="sender.count > 1" :value="sender.count" />
            </strong>
            <span>{{ sender.senderEmail }}</span>
            <span v-if="spoofing.get(sender.id)" class="spoofing">{{ spoofing.get(sender.id) }}</span>
            <span v-else>{{ sender.subject || sender.previewText }}</span>
          </CardButton>
          <div class="sender-row__actions">
            <AppButton :title="$t('thread.newSenders.allowTitle')" @click="accept(sender)" variant="secondary" size="sm">
              <template #icon><AppIcon :icon="Check" size="sm" /></template>
              {{ $t('thread.newSenders.allow') }}
            </AppButton>
            <IconButton
              v-if="allowableDomain(sender)"
              :title="$t('thread.newSenders.allowDomainTitle', { domain: allowableDomain(sender) })"
              @click="acceptDomain(allowableDomain(sender))"
            >
              <AppIcon size="sm" :icon="Globe" />
            </IconButton>
            <AppButton :title="$t('thread.actions.blockSender')" @click="block(sender)" variant="secondary" size="sm">
              <template #icon><AppIcon :icon="Ban" size="sm" /></template>
              {{ $t('common.block') }}
            </AppButton>
          </div>
        </article>
      </div>
      <EmptyState v-else :title="$t('newSenders.empty')" />
    </div>
  </section>
</template>

<style scoped>
.new-senders-view { display: flex; height: 100%; flex-direction: column; overflow: hidden; color: var(--text-primary); }
.new-senders-view__body { flex: 1; min-height: 0; overflow: auto; padding: var(--space-xl); }
.new-senders-view__body > * { max-width: 760px; margin-inline: auto; }
.new-senders-view__list { display: grid; gap: var(--space-1-5); margin-top: var(--space-md); }
.sender-row { display: grid; grid-template-columns: 36px minmax(0, 1fr) auto; gap: var(--space-md); align-items: center; padding: var(--space-md) var(--space-3-5); border: 1px solid var(--border-color-muted); border-radius: var(--radius-md); background: var(--bg-surface); }
.sender-copy { min-width: 0; display: grid; gap: var(--space-2xs); text-align: left; }
.sender-copy__name { display: flex; align-items: center; gap: var(--space-1-5); min-width: 0; }
.sender-copy > strong, .sender-copy > span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sender-copy > span { color: var(--text-tertiary); font-size: var(--font-size-xs); }
.sender-copy > span.spoofing { color: var(--accent-red-soft); }
.sender-row__actions { display: flex; align-items: center; gap: var(--space-1-5); }
@media (max-width: 620px) {
  .sender-row { grid-template-columns: 36px minmax(0, 1fr); }
  .sender-row__actions { grid-column: 1 / -1; justify-content: flex-end; }
}
</style>
