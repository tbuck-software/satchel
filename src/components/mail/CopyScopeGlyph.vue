<script setup lang="ts">
/**
 * How much of a conversation a copy takes, drawn as its messages: one bar
 * each, oldest on top, the covered ones in the accent. A selection fills
 * part of the last bar. Four bars at most; a longer thread still reads as
 * "all of it" or "the last one".
 */
import { computed } from 'vue';

const props = defineProps<{
  /** Messages in the conversation. */
  total: number;
  covered: 'all' | 'last' | 'part';
}>();

const bars = computed(() => {
  const count = Math.min(4, Math.max(1, props.total));
  return Array.from({ length: count }, (_, index) => {
    const last = index === count - 1;
    if (props.covered === 'all') return 'full';
    if (!last) return 'empty';
    return props.covered === 'last' ? 'full' : 'part';
  });
});
</script>

<template>
  <span class="scope-glyph" aria-hidden="true">
    <span
      v-for="(state, index) in bars"
      :key="index"
      class="scope-glyph__bar"
      :class="`scope-glyph__bar--${state}`"
    />
  </span>
</template>

<style scoped>
.scope-glyph {
  display: inline-grid;
  align-content: center;
  gap: 3px;
  width: 22px;
  height: 22px;
  padding: 0 var(--space-2xs);
}

.scope-glyph__bar {
  position: relative;
  height: 3px;
  overflow: hidden;
  border-radius: var(--radius-full);
  background: var(--border-color);
}

.scope-glyph__bar--full {
  background: var(--accent-primary);
}

.scope-glyph__bar--part::after {
  content: '';
  position: absolute;
  inset: 0 45% 0 20%;
  border-radius: var(--radius-full);
  background: var(--accent-primary);
}
</style>
