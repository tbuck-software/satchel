<script setup lang="ts">
import { computed, nextTick, ref } from 'vue';
import { ChevronDown, ChevronUp, X } from 'lucide';
import AppIcon from '@/components/ui/AppIcon.vue';
import AppButton from '@/components/ui/AppButton.vue';
import IconButton from '@/components/ui/IconButton.vue';
import SearchInput from '@/components/ui/SearchInput.vue';
import { useI18n } from 'vue-i18n';

const props = defineProps<{
  modelValue: string;
  /** Matches found. */
  count: number;
  /** The current match, 0-based. */
  index: number;
  /** The search stopped at its limit. */
  capped: boolean;
  /** The file holding the current match, when it is in an attachment. */
  attachmentName?: string | null;
  /** Large attachments whose text is searched only on request. */
  largerWaiting?: number;
  /** Requested ones still being searched. */
  largerPending?: number;
}>();
const emit = defineEmits<{
  'update:modelValue': [value: string];
  next: [];
  prev: [];
  close: [];
  searchLarger: [];
}>();

const { t } = useI18n();
const input = ref<InstanceType<typeof SearchInput> | null>(null);

const status = computed(() => {
  if (!props.modelValue.trim()) return '';
  if (props.count === 0) return t('thread.find.none');
  return t(props.capped ? 'thread.find.positionCapped' : 'thread.find.position', {
    current: props.index + 1,
    total: props.count,
  });
});

const where = computed(() =>
  props.attachmentName ? t('thread.find.inAttachment', { name: props.attachmentName }) : '');

/** Anywhere in the bar: handled here, before the global Escape would leave the thread. */
function onBarKeydown(event: KeyboardEvent) {
  if (event.key !== 'Escape') return;
  event.preventDefault();
  emit('close');
}

function onInputKeydown(event: KeyboardEvent) {
  if (event.key !== 'Enter') return;
  event.preventDefault();
  if (event.shiftKey) emit('prev');
  else emit('next');
}

/** Cmd/Ctrl+F again while the bar is open selects the query for retyping. */
function focus() {
  void nextTick(() => {
    input.value?.focus();
    input.value?.select();
  });
}

defineExpose({ focus });
</script>

<template>
  <div class="thread-find" role="search" :aria-label="t('thread.find.label')" @keydown="onBarKeydown">
    <div class="thread-find__field">
      <SearchInput
        ref="input"
        :model-value="props.modelValue"
        :label="t('thread.find.label')"
        :placeholder="t('thread.find.placeholder')"
        data-thread-find-input
        @update:model-value="emit('update:modelValue', $event)"
        @keydown="onInputKeydown"
      >
        <template #trailing>
          <span class="thread-find__status" role="status" aria-live="polite">{{ status }}</span>
        </template>
      </SearchInput>
    </div>
    <IconButton size="sm" :title="t('thread.find.previous')" :disabled="props.count === 0" @click="emit('prev')">
      <AppIcon :icon="ChevronUp" size="sm" />
    </IconButton>
    <IconButton size="sm" :title="t('thread.find.next')" :disabled="props.count === 0" @click="emit('next')">
      <AppIcon :icon="ChevronDown" size="sm" />
    </IconButton>
    <IconButton size="sm" :title="t('thread.find.close')" @click="emit('close')">
      <AppIcon :icon="X" size="sm" />
    </IconButton>
    <p class="thread-find__where" aria-live="polite" data-thread-find-where v-text="where" />
    <template v-if="props.modelValue.trim()">
      <p v-if="props.largerPending" class="thread-find__larger thread-find__larger--busy" aria-live="polite">
        {{ t('thread.find.searchingLarger', { count: props.largerPending }, props.largerPending) }}
      </p>
      <div v-else-if="props.largerWaiting" class="thread-find__larger">
        <AppButton variant="ghost" size="sm" @click="emit('searchLarger')">
          {{ t('thread.find.searchLarger', { count: props.largerWaiting }, props.largerWaiting) }}
        </AppButton>
      </div>
    </template>
  </div>
</template>

<style scoped>
.thread-find {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  column-gap: var(--space-xs);
  width: min(24rem, calc(100% - 2 * var(--space-lg)));
  padding: var(--space-xs);
  border: var(--border-default);
  border-radius: var(--radius-md);
  background: var(--bg-raised);
  box-shadow: var(--shadow-dropdown);
}

/* Zero basis: only the file line below may wrap, never the buttons. */
.thread-find__field {
  flex: 1 1 0;
  min-width: 0;
}

.thread-find__where {
  flex-basis: 100%;
  overflow: hidden;
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.thread-find__where:not(:empty) {
  padding: var(--space-2xs) var(--space-sm) 0;
}

.thread-find__larger {
  flex-basis: 100%;
  padding-top: var(--space-2xs);
}

.thread-find__larger--busy {
  padding-inline: var(--space-sm);
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}

.thread-find__status {
  padding-inline-end: var(--space-sm);
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
</style>
