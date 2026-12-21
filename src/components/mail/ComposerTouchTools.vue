<script setup lang="ts">
import AppIcon from '@/components/ui/AppIcon.vue';
import IconButton from '@/components/ui/IconButton.vue';
import { Ellipsis, FileText, Paperclip } from 'lucide';

/**
 * The composer footer's tools, for the bar on the keyboard: while that bar is
 * up the footer steps aside, and attaching a file should not first take
 * closing the keyboard.
 */
defineProps<{ attachTitle: string; attachCount: number; templates: boolean }>();
const emit = defineEmits<{ attach: []; template: []; more: [] }>();
</script>

<template>
  <IconButton class="touch-tool" :title="attachTitle" @click="emit('attach')">
    <AppIcon :icon="Paperclip" size="lg" />
    <span v-if="attachCount > 0" class="touch-tool__count" aria-hidden="true">{{ attachCount }}</span>
  </IconButton>
  <IconButton v-if="templates" :title="$t('compose.toolbar.template')" @click="emit('template')">
    <AppIcon :icon="FileText" size="lg" />
  </IconButton>
  <IconButton :title="$t('compose.toolbar.more')" @click="emit('more')">
    <AppIcon :icon="Ellipsis" size="lg" />
  </IconButton>
</template>

<style scoped>
.touch-tool {
  position: relative;
}

.touch-tool__count {
  position: absolute;
  top: var(--space-2xs);
  right: var(--space-2xs);
  min-width: 16px;
  height: 16px;
  padding-inline: var(--space-2xs);
  border-radius: var(--radius-full);
  background: var(--bg-raised);
  box-shadow: 0 0 0 1px var(--border-color-muted);
  color: var(--text-primary);
  font-size: var(--font-size-3xs);
  line-height: 16px;
  text-align: center;
}
</style>
