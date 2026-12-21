<script setup lang="ts">
/**
 * The reader's Copy flyout: the format on top, then what to copy — each
 * row says which messages it takes and how many pictures come along, so
 * "the conversation" is never a guess.
 */
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';
import MenuItem from '@/components/ui/MenuItem.vue';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';
import { useShortcutHints } from '@/composables/useShortcutHints';
import { formatListTime } from '@/utils/listTime';
import { COPY_FORMATS, type CopyFormat, type CopyScope, type CopyScopeSummary } from '@/utils/threadCopy';
import CopyScopeGlyph from './CopyScopeGlyph.vue';

const props = defineProps<{
  format: CopyFormat;
  conversation: CopyScopeSummary;
  latest: CopyScopeSummary;
  /** A text selection in the mail, when there is one. */
  selection: { excerpt: string; images: number } | null;
}>();

const emit = defineEmits<{
  format: [format: CopyFormat];
  copy: [scope: CopyScope];
  copyLink: [];
}>();

const { t, d } = useI18n();
const { hint } = useShortcutHints();

const FORMAT_LABELS: Record<CopyFormat, string> = {
  rich: 'thread.copy.format.rich',
  markdown: 'thread.copy.format.markdown',
  text: 'thread.copy.format.text',
};
const FORMAT_HINTS: Record<CopyFormat, string> = {
  rich: 'thread.copy.formatHint.rich',
  markdown: 'thread.copy.formatHint.markdown',
  text: 'thread.copy.formatHint.text',
};

const formatOptions = computed(() => COPY_FORMATS.map((value) => ({
  value,
  label: t(FORMAT_LABELS[value]),
  title: t(FORMAT_HINTS[value]),
})));

/** "· 3 images", while the format carries pictures and there are some. */
function withImages(detail: string, images: number): string {
  if (props.format === 'text' || images === 0) return detail;
  return `${detail} · ${t('thread.copy.count.images', { count: images })}`;
}

const conversationDetail = computed(() => {
  const { first, messages, images } = props.conversation;
  const mails = t('thread.copy.count.mails', { count: messages });
  const detail = first ? t('thread.copy.detail.since', { mails, date: d(new Date(first.timestamp), 'date') }) : mails;
  return withImages(detail, images);
});

const latestDetail = computed(() => {
  const { last, images } = props.latest;
  if (!last) return '';
  const sender = last.from.name?.trim() || last.from.email;
  return withImages(t('thread.copy.detail.latest', { sender, time: formatListTime(last.timestamp) }), images);
});

const selectionDetail = computed(() => (props.selection
  ? withImages(t('thread.copy.detail.quote', { text: props.selection.excerpt }), props.selection.images)
  : ''));

/** One message: the conversation and its latest are the same copy. */
const single = computed(() => props.conversation.messages <= 1);
</script>

<template>
  <div class="copy-menu__format">
    <SegmentedControl
      menu
      block
      :options="formatOptions"
      :model-value="props.format"
      :aria-label="$t('thread.copy.formatLabel')"
      @update:model-value="emit('format', $event as CopyFormat)"
    />
  </div>

  <MenuItem
    v-if="!single"
    size="lg"
    data-menu-initial
    :label="$t('thread.copy.scope.conversation')"
    :description="conversationDetail"
    @select="emit('copy', 'conversation')"
  >
    <template #icon><CopyScopeGlyph :total="props.conversation.messages" covered="all" /></template>
  </MenuItem>
  <MenuItem
    size="lg"
    :data-menu-initial="single ? '' : undefined"
    :disabled="!props.latest.last"
    :label="single ? $t('thread.copy.scope.message') : $t('thread.copy.scope.latest')"
    :description="latestDetail"
    :shortcut="hint('copyMessage')"
    @select="emit('copy', 'latest')"
  >
    <template #icon><CopyScopeGlyph :total="props.conversation.messages" covered="last" /></template>
  </MenuItem>
  <MenuItem
    v-if="props.selection"
    size="lg"
    :label="$t('thread.copy.scope.selection')"
    :description="selectionDetail"
    @select="emit('copy', 'selection')"
  >
    <template #icon><CopyScopeGlyph :total="props.conversation.messages" covered="part" /></template>
  </MenuItem>

  <div class="copy-menu__rule" role="separator" />

  <MenuItem
    size="lg"
    icon="link"
    :label="$t('thread.link.copy')"
    :shortcut="hint('copyLink')"
    @select="emit('copyLink')"
  />
</template>

<style scoped>
.copy-menu__format {
  padding: var(--space-2xs) var(--space-2xs) var(--space-1-5);
}

.copy-menu__rule {
  height: 1px;
  margin: var(--space-xs) var(--space-2-5);
  background: var(--border-color-muted);
}
</style>
