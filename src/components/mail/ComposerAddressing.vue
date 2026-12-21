<script setup lang="ts">
import { computed, ref } from 'vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import ComposerSenderField, { type ComposerIdentityGroup } from '@/components/mail/ComposerSenderField.vue';
import RecipientChips from '@/components/mail/RecipientChips.vue';
import type { RecipientField } from '@/utils/appDrag';
import { ChevronDown } from 'lucide';

/**
 * The composer's addressing rows: To, Cc/Bcc (and From on the phone) and the
 * subject. A reply folds them into one line until opened.
 */
const props = defineProps<{
  folded: boolean;
  isPhone: boolean;
  /** Phone: Cc, Bcc and From wait behind one row until it is tapped. */
  phoneFoldClosed: boolean;
  /** Phone: From sits in the navigation bar, so the fold holds Cc and Bcc alone. */
  senderInChrome: boolean;
  fromAddress: string;
  /** Names for the folded line. */
  summarize: (tokens: readonly string[]) => string;
  ids: { to: string; cc: string; bcc: string; sender: string; subject: string };
  composerDragId: string;
  dropReady: boolean;
  dropFallback: boolean;
  identityChoices: ComposerIdentityGroup[];
  currentIdentityKey: string;
  needsSenderSelection: boolean;
  sending: boolean;
  to: string[];
  cc: string[];
  bcc: string[];
  showCcBcc: boolean;
  subject: string;
}>();

const emit = defineEmits<{
  'update:to': [value: string[]];
  'update:cc': [value: string[]];
  'update:bcc': [value: string[]];
  'update:showCcBcc': [value: boolean];
  'update:subject': [value: string];
  send: [];
  openAddressing: [];
  openPhoneFold: [];
  removeRecipients: [field: RecipientField, addresses: string[]];
  identitySelected: [key: string];
}>();

/*
 * Plain props and events rather than `defineModel`: its `useModel` helper would
 * land in the shared Vue chunk every window loads at start.
 */
const subjectModel = computed({
  get: () => props.subject,
  set: (value: string) => emit('update:subject', value),
});

const toFieldRef = ref<InstanceType<typeof RecipientChips> | null>(null);
const ccFieldRef = ref<InstanceType<typeof RecipientChips> | null>(null);
const phoneFoldRef = ref<HTMLElement | null>(null);

/*
 * The fold's fields stay in the DOM while folded (inert, zero height): iOS only
 * raises the keyboard for a focus() inside the tap itself, and a field that
 * mounts a tick later misses it.
 */
function openPhoneFold() {
  phoneFoldRef.value?.removeAttribute('inert');
  ccFieldRef.value?.focus();
  emit('openPhoneFold');
}

defineExpose({ focusTo: () => toFieldRef.value?.focus() });
</script>

<template>
  <AppButton
    v-if="folded"
    variant="ghost"
    class="compose-addressing"
    :title="$t('compose.recipients.editAddressing')"
    data-testid="compose-addressing"
    @click="emit('openAddressing')"
  >
    <span class="compose-addressing__label">{{ $t('common.to') }}:</span>
    <span class="compose-addressing__names">{{ summarize(to) }}</span>
    <template v-if="cc.length > 0">
      <span class="compose-addressing__label">{{ $t('common.cc') }}:</span>
      <span class="compose-addressing__names">{{ summarize(cc) }}</span>
    </template>
  </AppButton>

  <div v-if="!folded" class="row recipient-row">
    <label class="label" :for="ids.to">{{ $t('common.to') }}</label>
    <RecipientChips
      ref="toFieldRef"
      :model-value="to"
      @update:model-value="emit('update:to', $event)"
      :input-id="ids.to"
      :label="$t('common.to')"
      :placeholder="$t('compose.recipients.toPlaceholder')"
      field="to"
      :composer-id="composerDragId"
      :drop-ready="dropReady"
      :drop-fallback="dropFallback"
      class="field"
      @submit="emit('send')"
      @move-from="(field: RecipientField, addresses: string[]) => emit('removeRecipients', field, addresses)"
    />
    <AppButton v-if="!isPhone" size="sm" variant="ghost" class="cc-link"
      :aria-expanded="showCcBcc"
      :title="showCcBcc ? $t('compose.recipients.collapseCcBcc') : $t('compose.recipients.showCcBcc')"
      @click="emit('update:showCcBcc', !showCcBcc)"
    >
      {{ $t('compose.recipients.ccBcc') }}
      <AppIcon :icon="ChevronDown" :class="{ 'cc-link-icon--open': showCcBcc }" />
    </AppButton>
  </div>

  <AppButton
    v-if="phoneFoldClosed"
    variant="ghost"
    class="compose-fold-summary"
    :aria-expanded="false"
    data-testid="compose-fold-summary"
    @click="openPhoneFold"
  >
    <!-- One line, so the name reads "Cc/Bcc, From: address". -->
    <span v-if="senderInChrome" class="label">{{ $t('compose.recipients.ccBcc') }}</span>
    <template v-else><span class="label">{{ $t('compose.recipients.ccBccFrom') }}</span> <span class="compose-fold-from">{{ fromAddress }}</span></template>
    <!-- Says the row opens; as bare text it read like a caption. -->
    <AppIcon :icon="ChevronDown" class="compose-fold-chevron" />
  </AppButton>

  <div
    v-if="isPhone || (showCcBcc && !folded)"
    ref="phoneFoldRef"
    :class="['compose-fold', { 'compose-fold--closed': phoneFoldClosed }]"
    :inert="phoneFoldClosed || undefined"
    data-testid="compose-fold"
  >
    <div class="row">
      <label class="label" :for="ids.cc">{{ $t('common.cc') }}</label>
      <RecipientChips
        ref="ccFieldRef"
        :model-value="cc"
        @update:model-value="emit('update:cc', $event)"
        :input-id="ids.cc"
        :label="$t('common.cc')"
        :placeholder="$t('compose.recipients.ccPlaceholder')"
        field="cc"
        :composer-id="composerDragId"
        :drop-ready="dropReady"
        class="field"
        @submit="emit('send')"
        @move-from="(field: RecipientField, addresses: string[]) => emit('removeRecipients', field, addresses)"
      />
    </div>
    <div class="row">
      <label class="label" :for="ids.bcc">{{ $t('common.bcc') }}</label>
      <RecipientChips
        :model-value="bcc"
        @update:model-value="emit('update:bcc', $event)"
        :input-id="ids.bcc"
        :label="$t('common.bcc')"
        :placeholder="$t('compose.recipients.bccPlaceholder')"
        field="bcc"
        :composer-id="composerDragId"
        :drop-ready="dropReady"
        class="field"
        @submit="emit('send')"
        @move-from="(field: RecipientField, addresses: string[]) => emit('removeRecipients', field, addresses)"
      />
    </div>
    <div v-if="isPhone && !senderInChrome" class="row sender-row">
      <label class="label" :for="ids.sender">{{ $t('common.from') }}</label>
      <ComposerSenderField
        :id="ids.sender"
        :choices="identityChoices"
        :value="currentIdentityKey"
        :needs-selection="needsSenderSelection"
        :disabled="sending"
        @change="emit('identitySelected', $event)"
      />
    </div>
  </div>

  <div v-if="!folded" class="row subject-row">
    <label class="label" :for="ids.subject">{{ $t('common.subject') }}</label>
    <input
      :id="ids.subject"
      v-model="subjectModel"
      class="compose-subject"
      :aria-label="$t('common.subject')"
      :placeholder="$t('compose.subject.placeholder')"
      @keydown.meta.enter.prevent="emit('send')"
      @keydown.ctrl.enter.prevent="emit('send')"
    />
  </div>
</template>

<style scoped>
input {
  width: 100%;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-surface);
  padding: 9px 12px;
  font-size: var(--font-size-md);
  color: var(--text-primary);
  font-family: inherit;
}

input:focus {
  border-color: var(--accent-primary);
}

.row {
  display: grid;
  grid-template-columns: 80px 1fr;
  gap: 12px;
  align-items: center;
}

.label {
  font-size: var(--font-size-xs);
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--text-secondary);
}

.field {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
  flex: 1;
}

.compose-subject {
  width: 100%;
  min-width: 0;
  min-height: 36px;
  padding: var(--space-sm) 0;
  border: 0;
  border-radius: 0;
  background: transparent;
  color: var(--text-primary);
  font-size: var(--font-size-lg);
  font-weight: var(--weight-semibold);
}

.compose-subject::placeholder { color: var(--text-tertiary); font-weight: var(--weight-regular); }
.compose-subject:focus { border-color: var(--border-color-muted); box-shadow: none; }
/* A long inherited subject ends in an ellipsis instead of being cut at the edge. */
.compose-subject:not(:focus) { text-overflow: ellipsis; }

.compose .row {
  flex: none;
  grid-template-columns: var(--compose-label-w) minmax(0, 1fr);
  min-height: 44px;
  gap: var(--space-sm);
  padding: var(--space-xs) 0;
  border-bottom: 1px solid var(--border-color);
}

/* The folded addressing of a reply: one line, the names in the accent, the
   whole line the way into the fields. */
.compose .compose-addressing {
  flex: none;
  justify-content: flex-start;
  gap: var(--space-xs);
  min-width: 0;
  max-width: 100%;
  margin-inline: calc(-1 * var(--space-xs));
  padding-inline: var(--space-xs);
  font-size: var(--font-size-sm);
  font-weight: var(--weight-regular);
}

.compose-addressing__label {
  flex: none;
  color: var(--text-secondary);
}

.compose-addressing__names {
  min-width: 0;
  overflow: hidden;
  color: var(--text-accent);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.compose-addressing__names + .compose-addressing__label {
  margin-inline-start: var(--space-sm);
}

/* Where typing goes: the focused field's rule and label take the accent. */
.compose .row:focus-within {
  border-bottom-color: var(--accent-primary);
}

.compose .row:focus-within .label {
  color: var(--text-accent);
}

.compose .recipient-row {
  grid-template-columns: var(--compose-label-w) minmax(0, 1fr) auto;
}

.compose .label {
  align-self: center;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
  font-weight: var(--weight-medium);
  letter-spacing: 0;
  text-transform: none;
}

.compose .cc-link {
  align-self: center;
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 5px 3px;
  color: var(--text-secondary);
}

.compose .cc-link:hover { color: var(--text-primary); }

.compose .cc-link svg { transition: transform var(--duration-normal) var(--ease-out); }
.compose .cc-link .cc-link-icon--open { transform: rotate(180deg); }

.compose-fold {
  display: contents;
}

.compose--phone .compose-fold {
  display: flex;
  flex: none;
  flex-direction: column;
}

/* Folded, not hidden: the Cc field has to take focus inside the tap. */
.compose--phone .compose-fold--closed {
  height: 0;
  overflow: hidden;
}

.compose--phone .recipient-row {
  grid-template-columns: var(--compose-label-w) minmax(0, 1fr);
}

.compose .compose-fold-summary {
  flex: none;
  display: grid;
  grid-template-columns: auto minmax(0, 1fr) auto;
  justify-content: start;
  align-items: center;
  gap: var(--space-xs);
  width: 100%;
  min-height: 44px;
  padding: var(--space-xs) 0;
  border-bottom: 1px solid var(--border-color);
  border-radius: 0;
  color: var(--text-secondary);
  font-weight: var(--weight-regular);
  text-align: left;
}

.compose .compose-fold-summary:hover {
  background: transparent;
}

.compose-fold-chevron {
  color: var(--text-tertiary);
}

.compose-fold-from {
  min-width: 0;
  overflow: hidden;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
  text-overflow: ellipsis;
  white-space: nowrap;
}

@media (max-width: 620px) {
  /* The recipient suggestions span the whole row, label column included, so
     the row below is covered whole instead of cut off mid-word. */
  .compose .row:has(:deep(.chips-wrap)) { position: relative; }
  .compose .row :deep(.chips-wrap) { position: static; }
  /* As in iOS Mail, the suggestions own the column below the To row: the
     fields under them are covered whole, not left peeking out beneath. */
  .compose .row :deep(.suggestions) {
    box-shadow: 0 0 0 100vmax var(--bg-surface);
    clip-path: inset(0 -100vmax -100vmax -100vmax);
    /* A list in the column, not a card on it: with the column covered, its
       frame and the chosen row's outline drew two boxes around one name. */
    padding-inline: 0;
    border-color: transparent;
  }
  .compose .row :deep(.suggestions button.active) { box-shadow: none; }
}
</style>
