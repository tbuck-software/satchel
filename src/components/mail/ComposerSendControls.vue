<script setup lang="ts">
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import SplitButton from '@/components/ui/SplitButton.vue';
import ComposerSenderField, { type ComposerIdentityGroup } from '@/components/mail/ComposerSenderField.vue';
import type { ShortcutHint } from '@/types/shortcuts';
import { CalendarClock, Save, Send } from 'lucide';

/** The footer's right-hand side: From, Save and Send with its schedule menu. */
defineProps<{
  isPhone: boolean;
  embedded: boolean;
  supportsBackend: boolean;
  sending: boolean;
  discarding: boolean;
  senderFieldId: string;
  identityChoices: ComposerIdentityGroup[];
  currentIdentityKey: string;
  needsSenderSelection: boolean;
  canSend: boolean;
  /** Disables the schedule menu while sending is blocked, unless the schedule itself is the blocker. */
  secondaryDisabled: boolean;
  sendBlockedHint: string | null;
  sendHintId: string;
  shortcut: ShortcutHint;
  sendLaterOpen: boolean;
  scheduledFor: string | null;
}>();

const emit = defineEmits<{
  identitySelected: [key: string];
  save: [];
  send: [];
  openSendLater: [event: MouseEvent | KeyboardEvent];
}>();
</script>

<template>
  <span class="footer-spacer" />
  <!-- From sits with Send: it is the last thing checked before sending,
       and a row of its own above To cost the answer a line. -->
  <ComposerSenderField
    v-if="!isPhone"
    :id="senderFieldId"
    class="footer-sender"
    :choices="identityChoices"
    :value="currentIdentityKey"
    :needs-selection="needsSenderSelection"
    :disabled="sending"
    @change="emit('identitySelected', $event)"
  />
  <AppButton
    v-if="!embedded && supportsBackend"
    variant="ghost"
    :disabled="sending || discarding"
    @click="emit('save')"
  >
    <template #icon><AppIcon :icon="Save" /></template>
    {{ $t('common.save') }}
  </AppButton>
  <!-- A disabled button gets no hover of its own; the wrapper carries the tooltip. -->
  <span class="send-wrap" :title="sendBlockedHint ?? undefined" data-testid="compose-send-wrap">
    <SplitButton
      :secondary-label="$t('compose.sendLater.title')"
      :expanded="sendLaterOpen"
      popup="menu"
      :title="sendBlockedHint ?? (sending ? $t('compose.sending') : scheduledFor ? $t('compose.schedule.submit') : $t('compose.send'))"
      :shortcut="canSend ? shortcut : null"
      :disabled="!canSend"
      :secondary-disabled="secondaryDisabled"
      :description-id="sendBlockedHint ? sendHintId : undefined"
      @click="emit('send')"
      @open="emit('openSendLater', $event)"
    >
      <template #icon>
        <AppIcon v-if="scheduledFor" :icon="CalendarClock" />
        <AppIcon v-else :icon="Send" />
      </template>
      {{
        sending
          ? $t('compose.sending')
          : scheduledFor
          ? $t('compose.schedule.submit')
          : $t('compose.send')
      }}
    </SplitButton>
    <span v-if="sendBlockedHint" :id="sendHintId" class="sr-only">{{ sendBlockedHint }}</span>
  </span>
</template>

<style scoped>
/* From beside Send: quiet, and giving way before the tools do. */
.compose .footer-sender {
  flex: 0 1 auto;
  min-width: 0;
  max-width: 15rem;
  margin-inline-end: var(--space-xs);
}

.compose .footer-sender :deep(.sender-select) {
  min-height: 32px;
  padding-block: 0;
  color: var(--text-secondary);
  text-align: right;
  text-align-last: right;
}

.footer-spacer { flex: 1; }

.send-wrap { display: inline-flex; }

.send-wrap :deep(.split-button button:disabled) {
  opacity: 1;
  background: color-mix(in srgb, var(--accent-primary) 75%, var(--bg-raised));
  color: var(--text-on-accent);
}
</style>
