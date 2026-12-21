<script setup lang="ts">
/**
 * A few mutually exclusive choices in one track.
 *
 * `menu` puts it inside a `ContextMenu`: the options become menu radio items,
 * so the menu's arrow keys reach them, and ← / → step between them (← on the
 * first one is left to the menu, which closes a flyout with it). `block`
 * stretches the track to its container.
 */
const props = defineProps<{
  options: Array<{ value: string; label: string; disabled?: boolean; title?: string }>;
  modelValue: string;
  ariaLabel?: string;
  menu?: boolean;
  block?: boolean;
}>();

const emit = defineEmits<{
  'update:modelValue': [value: string];
}>();

function onKeydown(event: KeyboardEvent) {
  if (!props.menu || (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight')) return;
  const buttons = Array.from((event.currentTarget as HTMLElement).querySelectorAll<HTMLButtonElement>('button:not(:disabled)'));
  const index = buttons.indexOf(event.target as HTMLButtonElement);
  const next = buttons[index + (event.key === 'ArrowRight' ? 1 : -1)];
  if (index < 0 || !next) return;
  event.preventDefault();
  event.stopPropagation();
  next.focus();
}
</script>

<template>
  <div
    class="segmented"
    :class="{ 'segmented--block': props.block, 'segmented--menu': props.menu }"
    role="group"
    :aria-label="ariaLabel"
    @keydown="onKeydown"
  >
    <button
      v-for="option in options"
      :key="option.value"
      type="button"
      class="segmented__option"
      :class="{ 'segmented__option--active': option.value === modelValue }"
      :role="props.menu ? 'menuitemradio' : undefined"
      :aria-checked="props.menu ? option.value === modelValue : undefined"
      :aria-pressed="props.menu ? undefined : option.value === modelValue"
      :disabled="option.disabled"
      :title="option.title"
      @click="emit('update:modelValue', option.value)"
    >
      <span class="segmented__label">{{ option.label }}</span>
    </button>
  </div>
</template>

<style scoped>
.segmented {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2xs);
  padding: var(--space-2xs);
  border-radius: var(--radius-full);
  /* A well below whatever it sits on: the settings card is --bg-raised
     itself, so the track needs a recessed fill and a hairline to show. */
  background: var(--bg-inset);
  box-shadow: inset 0 0 0 1px var(--border-color-muted);
}

.segmented--block {
  display: flex;
  width: 100%;
}

.segmented--block .segmented__option {
  flex: 1;
  min-width: 0;
}

/* In a menu the rows are rounded rectangles; a pill track would be the one
   round thing among them. */
.segmented--menu {
  border-radius: var(--radius-sm);
}

.segmented--menu .segmented__option {
  border-radius: var(--radius-xs);
}

.segmented__option {
  height: 26px;
  padding: 0 var(--space-2-5);
  border: 0;
  border-radius: var(--radius-full);
  background: transparent;
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
  font-weight: var(--weight-semibold);
  cursor: pointer;
  transition:
    background var(--duration-fast) var(--ease-out),
    color var(--duration-fast) var(--ease-out);
}

.segmented__label {
  display: block;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.segmented__option:not(.segmented__option--active):hover:not(:disabled) {
  color: var(--text-primary);
}

.segmented__option:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

/* The chosen segment is a raised neutral sheet, like an active nav item —
   the petrol fill stays for primary actions. */
.segmented__option--active {
  background: var(--bg-overlay);
  color: var(--text-primary);
  box-shadow: var(--shadow-sm);
}

/* Touch: the option draws 36px and its target reaches 44px, over the track's
   rim and a little past it, so the control keeps its size in a settings row
   and a tap on the rim still picks the segment under it. */
@media (pointer: coarse) {
  .segmented__option {
    position: relative;
    height: 36px;
    padding-inline: var(--space-md);
  }

  .segmented__option::before {
    content: '';
    position: absolute;
    inset: calc((36px - var(--touch-target)) / 2) calc(-0.5 * var(--space-2xs));
  }
}
</style>
