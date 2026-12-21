<script setup lang="ts">
import AppIcon from '@/components/ui/AppIcon.vue';
import IconButton from '@/components/ui/IconButton.vue';
import { Bold, CaseSensitive, Italic, Link as LinkIcon, List, ListOrdered, Strikethrough, TextQuote } from 'lucide';
import type { Editor } from '@tiptap/vue-3';
import { onBeforeUnmount, onMounted, ref, useSlots } from 'vue';

/**
 * The editor's format bar on a touch device, docked on top of the keyboard as
 * in Notes, Gmail or Slack. The desktop formats from the bubble over a
 * selection instead; on a phone that bubble fights the system's own selection
 * menu, and nothing showed the formats before text was selected.
 *
 * Teleported to <body>, so no `overflow` of the composer clips it, and fixed
 * to the keyboard's top edge: `--satchel-keyboard-inset` where the keyboard
 * lies over the page (iOS), 0 where the page shrank for it (Android). Its own
 * height goes out as `--satchel-format-bar-inset`, for scrollers that have to
 * end above it.
 *
 * A host whose own bottom bar steps aside while the bar is up hands its tools
 * over in the `tools` slot (the composer: attach, template, more). They take
 * the bar then and the formats wait behind "Aa", as in Apple Mail's keyboard
 * bar; without tools the formats are the bar.
 */
const props = defineProps<{ editor: Editor }>();
const emit = defineEmits<{ link: [] }>();
const slots = useSlots();
const hasTools = Boolean(slots.tools);
/** The formats in place of the tools; reset each time the bar comes up. */
const formatting = ref(!hasTools);

const INSET_PROPERTY = '--satchel-format-bar-inset';
const barRef = ref<HTMLElement | null>(null);
let resizes: ResizeObserver | null = null;

function publishHeight() {
  const height = barRef.value?.offsetHeight ?? 0;
  document.documentElement.style.setProperty(INSET_PROPERTY, `${height}px`);
}

onMounted(() => {
  publishHeight();
  if (typeof ResizeObserver !== 'undefined' && barRef.value) {
    resizes = new ResizeObserver(publishHeight);
    resizes.observe(barRef.value);
  }
});

onBeforeUnmount(() => {
  resizes?.disconnect();
  document.documentElement.style.removeProperty(INSET_PROPERTY);
});

type Format = 'bold' | 'italic' | 'strike' | 'bulletList' | 'orderedList' | 'blockquote';

function toggle(format: Format) {
  const chain = props.editor.chain().focus();
  if (format === 'bold') chain.toggleBold();
  else if (format === 'italic') chain.toggleItalic();
  else if (format === 'strike') chain.toggleStrike();
  else if (format === 'bulletList') chain.toggleBulletList();
  else if (format === 'orderedList') chain.toggleOrderedList();
  else chain.toggleBlockquote();
  chain.run();
}
</script>

<template>
  <!-- pointerdown and mousedown are refused so a tap never takes the focus
       from the editor: the keyboard stays up and the caret where it was. -->
  <div
    ref="barRef"
    class="touch-format-bar"
    role="toolbar"
    :aria-label="hasTools ? $t('compose.editor.keyboardBar') : $t('compose.editor.formatBar')"
    data-testid="touch-format-bar"
    @pointerdown.prevent
    @mousedown.prevent
  >
    <template v-if="hasTools">
      <IconButton :active="formatting" :aria-pressed="formatting" :title="$t('compose.editor.formatToggle')" @click="formatting = !formatting">
        <AppIcon :icon="CaseSensitive" size="lg" />
      </IconButton>
      <span class="touch-format-bar__sep" aria-hidden="true" />
    </template>
    <slot v-if="!formatting" name="tools" />
    <template v-else>
      <IconButton :active="editor.isActive('bold')" :aria-pressed="editor.isActive('bold')" :title="$t('compose.editor.bold')" @click="toggle('bold')">
        <AppIcon :icon="Bold" size="lg" />
      </IconButton>
      <IconButton :active="editor.isActive('italic')" :aria-pressed="editor.isActive('italic')" :title="$t('compose.editor.italic')" @click="toggle('italic')">
        <AppIcon :icon="Italic" size="lg" />
      </IconButton>
      <IconButton :active="editor.isActive('strike')" :aria-pressed="editor.isActive('strike')" :title="$t('compose.editor.strike')" @click="toggle('strike')">
        <AppIcon :icon="Strikethrough" size="lg" />
      </IconButton>
      <span class="touch-format-bar__sep" aria-hidden="true" />
      <IconButton :active="editor.isActive('bulletList')" :aria-pressed="editor.isActive('bulletList')" :title="$t('compose.editor.bulletList')" @click="toggle('bulletList')">
        <AppIcon :icon="List" size="lg" />
      </IconButton>
      <IconButton :active="editor.isActive('orderedList')" :aria-pressed="editor.isActive('orderedList')" :title="$t('compose.editor.orderedList')" @click="toggle('orderedList')">
        <AppIcon :icon="ListOrdered" size="lg" />
      </IconButton>
      <IconButton :active="editor.isActive('blockquote')" :aria-pressed="editor.isActive('blockquote')" :title="$t('compose.editor.blockquote')" @click="toggle('blockquote')">
        <AppIcon :icon="TextQuote" size="lg" />
      </IconButton>
      <span class="touch-format-bar__sep" aria-hidden="true" />
      <IconButton :active="editor.isActive('link')" :title="$t('compose.editor.link')" @click="emit('link')">
        <AppIcon :icon="LinkIcon" size="lg" />
      </IconButton>
    </template>
  </div>
</template>

<style scoped>
.touch-format-bar {
  position: fixed;
  left: 0;
  right: 0;
  bottom: var(--satchel-keyboard-inset, 0px);
  z-index: 420;
  display: flex;
  align-items: center;
  gap: var(--space-2xs);
  padding:
    var(--space-2xs)
    calc(var(--space-sm) + var(--satchel-safe-area-right))
    var(--space-2xs)
    calc(var(--space-sm) + var(--satchel-safe-area-left));
  overflow-x: auto;
  overscroll-behavior-x: contain;
  scrollbar-width: none;
  border-top: 1px solid var(--border-color);
  background: var(--bg-surface);
  -webkit-user-select: none;
  user-select: none;
}

.touch-format-bar::-webkit-scrollbar {
  display: none;
}

.touch-format-bar__sep {
  flex: none;
  width: 1px;
  height: var(--space-lg);
  margin-inline: var(--space-2xs);
  background: var(--border-color);
}
</style>
