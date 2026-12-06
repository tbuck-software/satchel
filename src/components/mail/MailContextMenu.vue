<script setup lang="ts">
import { computed } from 'vue';
import { Copy, ExternalLink } from 'lucide';
import AppIcon from '@/components/ui/AppIcon.vue';
import ContextMenu from '@/components/ui/ContextMenu.vue';
import MenuItem from '@/components/ui/MenuItem.vue';
import { useToast } from '@/composables/useToast';
import { t } from '@/i18n/runtime';
import { writeClipboardText } from '@/services/clipboard';
import { assessExternalLink, parseMailtoLink, type LinkInteraction, type MailContextInteraction } from '@/utils/externalLinks';

/**
 * The menu on a mail link. Mail links are targets over the sandboxed frame,
 * not anchors the platform could offer its own link menu for, and opening one
 * has to pass the destination check. Text keeps the platform's menu.
 */
const props = defineProps<{ interaction: MailContextInteraction | null }>();
const emit = defineEmits<{ close: []; 'open-link': [link: LinkInteraction] }>();
const toast = useToast();
const anchor = computed(() => props.interaction ? {
  left: props.interaction.x, right: props.interaction.x,
  top: props.interaction.y, bottom: props.interaction.y,
} : null);
const link = computed(() => props.interaction?.link ?? null);
const canOpen = computed(() => link.value && (parseMailtoLink(link.value.href) || assessExternalLink(link.value.href, link.value.label).allowed));

async function copy(kind: 'link' | 'label') {
  const content = kind === 'link' ? link.value?.href : link.value?.label;
  emit('close');
  if (!content) return;
  try {
    await writeClipboardText(content);
    toast.success(t('mail.contextMenu.copied'));
  } catch {
    toast.error(t('mail.contextMenu.copyFailed'));
  }
}

function openLink() {
  const target = link.value;
  emit('close');
  if (target) emit('open-link', target);
}
</script>

<template>
  <ContextMenu
    :open="Boolean(link)"
    :anchor="anchor"
    :label="$t('mail.contextMenu.label')"
    :width="200"
    @close="emit('close')"
  >
    <div v-if="link" class="menu-group">
      <MenuItem v-if="canOpen && parseMailtoLink(link.href)" :label="$t('mail.link.newEmail')" icon="envelope" @select="openLink" />
      <MenuItem v-else-if="canOpen" :label="$t('mail.contextMenu.openLink')" @select="openLink">
        <template #icon><AppIcon :icon="ExternalLink" /></template>
      </MenuItem>
      <MenuItem :label="$t('mail.contextMenu.copyLink')" icon="link" @select="copy('link')" />
      <MenuItem v-if="link.label" :label="$t('mail.contextMenu.copyLinkText')" @select="copy('label')">
        <template #icon><AppIcon :icon="Copy" /></template>
      </MenuItem>
    </div>
  </ContextMenu>
</template>
