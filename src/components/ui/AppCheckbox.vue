<script setup lang="ts">
/**
 * A native checkbox with its label: real checkbox semantics (keyboard, forms,
 * assistive tech) in the app's tokens. The default slot is the label; the
 * `hint` slot sits under it.
 */
defineProps<{ modelValue: boolean; disabled?: boolean }>();
const emit = defineEmits<{ 'update:modelValue': [value: boolean] }>();

function onChange(event: Event) {
  emit('update:modelValue', (event.target as HTMLInputElement).checked);
}
</script>

<template>
  <label class="app-checkbox" :class="{ 'app-checkbox--disabled': disabled }">
    <input
      class="app-checkbox__input"
      type="checkbox"
      :checked="modelValue"
      :disabled="disabled"
      @change="onChange"
    />
    <span class="app-checkbox__text">
      <span class="app-checkbox__label"><slot /></span>
      <small v-if="$slots.hint" class="app-checkbox__hint"><slot name="hint" /></small>
    </span>
  </label>
</template>

<style scoped>
.app-checkbox {
  display: flex;
  align-items: flex-start;
  gap: var(--space-sm);
  color: var(--text-primary);
  font-size: var(--font-size-sm);
  cursor: pointer;
}

.app-checkbox--disabled {
  cursor: default;
  opacity: 0.6;
}

.app-checkbox__input {
  flex: none;
  margin-top: 0.15em;
  accent-color: var(--accent-primary);
}

.app-checkbox__input:focus-visible {
  outline: 2px solid var(--border-focus);
  outline-offset: var(--focus-outline-offset);
}

.app-checkbox__text {
  display: grid;
}

.app-checkbox__hint {
  color: var(--text-secondary);
}
</style>
