<script setup lang="ts">
import { computed, ref } from 'vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';
import type { ComposerCryptoMethod } from '@/composables/useComposerCrypto';
import { CalendarCheck, ChevronDown, Ellipsis, Trash2 } from 'lucide';

/** The ⋯ menu in the composer's footer: priority, format, follow-up and security. */
const props = defineProps<{
  /** Marks the ⋯ button when anything in the panel deviates from its default. */
  active: boolean;
  isPhone: boolean;
  supportsBackend: boolean;
  hasSignatures: boolean;
  signatureName: string;
  sending: boolean;
  discarding: boolean;
  /** Only a saved draft can be discarded from here. */
  hasDraft: boolean;
  priorityOptions: Array<{ value: string; label: string }>;
  cryptoOptions: Array<{ value: string; label: string; disabled?: boolean; title?: string }>;
  canSignSelected: boolean;
  canEncryptSelected: boolean;
  cryptoHint: string;
  priority: 'high' | 'normal' | 'low';
  plainText: boolean;
  /** Local `datetime-local` value; empty when no follow-up is set. */
  followUp: string;
  cryptoMethod: ComposerCryptoMethod;
  cryptoSign: boolean;
  cryptoEncrypt: boolean;
}>();

const emit = defineEmits<{
  'update:priority': [value: 'high' | 'normal' | 'low'];
  'update:plainText': [value: boolean];
  'update:followUp': [value: string];
  'update:cryptoMethod': [value: ComposerCryptoMethod];
  'update:cryptoSign': [value: boolean];
  'update:cryptoEncrypt': [value: boolean];
  toggle: [];
  openSignatureMenu: [];
  openAvailability: [];
  discard: [];
}>();

/*
 * Plain props and events rather than `defineModel`: its `useModel` helper would
 * land in the shared Vue chunk every window loads at start.
 */
const plainTextModel = computed({
  get: () => props.plainText,
  set: (value: boolean) => emit('update:plainText', value),
});
const followUpModel = computed({
  get: () => props.followUp,
  set: (value: string) => emit('update:followUp', value),
});
const cryptoSignModel = computed({
  get: () => props.cryptoSign,
  set: (value: boolean) => emit('update:cryptoSign', value),
});
const cryptoEncryptModel = computed({
  get: () => props.cryptoEncrypt,
  set: (value: boolean) => emit('update:cryptoEncrypt', value),
});

const detailsRef = ref<HTMLDetailsElement | null>(null);

defineExpose({
  close() {
    if (detailsRef.value) detailsRef.value.open = false;
  },
  open() {
    if (detailsRef.value) detailsRef.value.open = true;
  },
  /** Where the panel hangs from, for the space it may take above the footer. */
  getBoundingClientRect: () => detailsRef.value?.getBoundingClientRect() ?? null,
});
</script>

<template>
  <details ref="detailsRef" class="more-settings" @toggle="emit('toggle')">
    <summary class="more-summary" :title="$t('compose.toolbar.more')" :aria-label="$t('compose.toolbar.more')">
      <AppIcon :icon="Ellipsis" size="lg" /><span v-if="active" class="tool-dot" aria-hidden="true" />
    </summary>
    <div class="advanced-panel">
      <div v-if="isPhone && supportsBackend && hasSignatures" class="panel-row">
        <span class="panel-label">{{ $t('compose.signature.title') }}</span>
        <AppButton
          variant="ghost"
          class="panel-signature"
          aria-haspopup="menu"
          :disabled="sending"
          :title="$t('compose.signature.switch')"
          data-testid="compose-signature-choice"
          @click="emit('openSignatureMenu')"
        >
          <span class="panel-signature-name">{{ signatureName }}</span>
          <AppIcon :icon="ChevronDown" size="sm" />
        </AppButton>
      </div>
      <!-- A phone gets the words, not just an icon in the dock. -->
      <div v-if="isPhone && supportsBackend" class="panel-row">
        <AppButton
          variant="ghost"
          class="panel-signature"
          :disabled="sending"
          data-testid="compose-insert-availability-panel"
          @click="emit('openAvailability')"
        >
          <template #icon><AppIcon :icon="CalendarCheck" /></template>
          {{ $t('availability.insert.button') }}
        </AppButton>
      </div>
      <div class="panel-row">
        <span class="panel-label">{{ $t('compose.options.priority') }}</span>
        <SegmentedControl
          :options="priorityOptions"
          :model-value="priority"
          :aria-label="$t('compose.options.priorityAriaLabel')"
          @update:model-value="emit('update:priority', $event as 'high' | 'normal' | 'low')"
        />
      </div>
      <div class="panel-row">
        <span class="panel-label">{{ $t('compose.options.format') }}</span>
        <label class="panel-check">
          <input v-model="plainTextModel" type="checkbox" />
          {{ $t('compose.options.plainText') }}
        </label>
      </div>
      <div class="panel-row">
        <span class="panel-label">{{ $t('compose.options.followUp') }}</span>
        <div class="panel-field">
          <input
            v-model.lazy="followUpModel"
            class="follow-input"
            type="datetime-local" step="60"
            :aria-label="$t('compose.options.followUpAriaLabel')"
          />
          <small class="panel-note">{{ $t('compose.options.followUpNote') }}</small>
        </div>
      </div>
      <div class="panel-sep" role="separator" />
      <div class="panel-row">
        <span class="panel-label">{{ $t('compose.options.security') }}</span>
        <SegmentedControl
          :options="cryptoOptions"
          :model-value="cryptoMethod"
          :aria-label="$t('compose.options.securityAriaLabel')"
          @update:model-value="emit('update:cryptoMethod', $event as ComposerCryptoMethod)"
        />
      </div>
      <div v-if="cryptoMethod !== 'none'" class="panel-row">
        <span class="panel-label" aria-hidden="true" />
        <div class="panel-field">
          <label class="panel-check">
            <input v-model="cryptoSignModel" type="checkbox" :disabled="!canSignSelected && !cryptoSign" />
            {{ $t('compose.crypto.sign') }}
          </label>
          <label class="panel-check">
            <input v-model="cryptoEncryptModel" type="checkbox" :disabled="!canEncryptSelected" />
            {{ $t('compose.crypto.encrypt') }}
          </label>
          <small v-if="cryptoHint" class="panel-note">{{ cryptoHint }}</small>
        </div>
      </div>
      <template v-if="hasDraft">
        <div class="panel-sep" role="separator" />
        <AppButton size="sm" variant="danger"
          :disabled="sending || discarding"
          @click="emit('discard')"
        >
          <template #icon><AppIcon :icon="Trash2" /></template>
          {{ $t('compose.discardDraft') }}
        </AppButton>
      </template>
    </div>
  </details>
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

.more-summary {
  position: relative;
  width: 38px;
  height: 38px;
  display: grid;
  flex: none;
  place-items: center;
  padding: 0;
  border: 0;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
}

.more-summary:hover { background: var(--bg-hover); color: var(--text-primary); }

/* A fingertip, not a cursor. */
@media (pointer: coarse) {
  .compose .more-summary { width: var(--touch-target); height: var(--touch-target); }
}

.more-settings {
  position: relative;
  flex: none;
}

.more-settings > summary { list-style: none; letter-spacing: 1px; }
.more-settings > summary::-webkit-details-marker { display: none; }

.advanced-panel {
  position: absolute;
  left: 0;
  bottom: calc(100% + 10px);
  z-index: 40;
  width: min(380px, var(--compose-options-width, calc(100vw - 60px)));
  max-block-size: max(0px, calc(var(--compose-options-height, 50dvh) - 2 * var(--space-sm)));
  overflow-y: auto;
  overscroll-behavior: contain;
  display: grid;
  gap: 10px;
  padding: 14px;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-md);
  background: var(--bg-overlay);
  box-shadow: var(--shadow-lg);
}

.panel-row {
  display: grid;
  grid-template-columns: 84px minmax(0, 1fr);
  gap: 12px;
  align-items: center;
  min-height: 30px;
}

.panel-label {
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
  font-weight: var(--weight-semibold);
}

.panel-field {
  display: grid;
  gap: 7px;
  justify-items: start;
}

.panel-check {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  color: var(--text-primary);
  cursor: pointer;
  font-size: var(--font-size-sm);
}

.panel-check:has(input:disabled) {
  color: var(--text-tertiary);
  cursor: not-allowed;
}

.panel-check input {
  width: 14px;
  height: 14px;
  margin: 0;
  padding: 0;
  accent-color: var(--accent-primary);
}

.panel-note {
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
  line-height: 1.45;
}

.panel-signature {
  justify-self: start;
  max-width: 100%;
  min-height: 44px;
  padding-inline: 0;
}

.panel-signature-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
}

.panel-sep {
  height: 1px;
  margin: 2px 0;
  background: var(--border-color-muted);
}

.follow-input {
  width: 200px;
  padding: 7px 9px;
  font-size: var(--font-size-sm);
}

.tool-dot {
  position: absolute;
  top: 5px;
  right: 5px;
  width: 6px;
  height: 6px;
  border-radius: var(--radius-full, 999px);
  background: var(--accent-primary);
}

/* The ⋯ panel hangs from the toolbar's left edge, not from the ⋯ button,
   which would push it off the right edge of the screen. */
.compose--phone .more-settings {
  position: static;
}

.compose--phone .advanced-panel {
  bottom: calc(100% + var(--space-sm));
  width: min(380px, 100%);
}

.compose--phone .panel-field {
  min-width: 0;
}

.compose--phone .follow-input {
  width: min(200px, 100%);
  min-width: 0;
}
</style>
