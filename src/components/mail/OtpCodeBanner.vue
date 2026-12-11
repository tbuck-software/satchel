<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { Check, Copy, KeyRound } from 'lucide';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import { useOtpCopy } from '@/composables/useOtpCopy';
import { useToast } from '@/composables/useToast';
import { formatOtpDisplay } from '@/utils/otp';

const props = defineProps<{
  code: string;
  threadId: string;
}>();

const { t } = useI18n();
const toast = useToast();
const { copyOtp } = useOtpCopy();

const copied = ref(false);
let resetTimer: ReturnType<typeof setTimeout> | null = null;

const displayCode = computed(() => formatOtpDisplay(props.code));

async function copyCode() {
  const outcome = await copyOtp(props.code, props.threadId);
  if (outcome === 'failed') return;

  copied.value = true;
  if (resetTimer) clearTimeout(resetTimer);
  resetTimer = setTimeout(() => {
    copied.value = false;
    resetTimer = null;
  }, 2000);

  if (outcome === 'copied_and_archived') {
    toast.success(t('mail.message.otpCopiedArchivedToast', { code: displayCode.value }));
  } else {
    toast.success(t('mail.message.otpCopiedToast', { code: displayCode.value }));
  }
}

onBeforeUnmount(() => {
  if (resetTimer) clearTimeout(resetTimer);
});
</script>

<template>
  <aside class="otp-banner" :aria-label="$t('mail.message.otpLabel')">
    <AppIcon :icon="KeyRound" class="otp-banner__icon" />
    <span class="otp-banner__label">{{ $t('mail.message.otpLabel') }}</span>
    <code class="otp-banner__code">{{ displayCode }}</code>
    <div class="otp-banner__actions">
      <AppButton
        size="sm"
        :variant="copied ? 'soft' : 'primary'"
        @click="copyCode"
      >
        <AppIcon :icon="copied ? Check : Copy" size="sm" />
        {{ copied ? $t('mail.message.otpCopied') : $t('mail.message.otpCopy') }}
      </AppButton>
    </div>
  </aside>
</template>

<style scoped>
.otp-banner {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-xs) var(--space-sm);
  margin: var(--space-sm) 0;
  padding: var(--space-1-5) var(--space-1-5) var(--space-1-5) var(--space-md);
  border: 1px solid color-mix(in srgb, var(--accent-primary) 35%, var(--border-color-muted));
  border-radius: var(--radius-sm);
  background: color-mix(in srgb, var(--accent-primary) 8%, var(--bg-raised));
  color: var(--text-primary);
  font-size: var(--font-size-sm);
}

.otp-banner__icon {
  flex-shrink: 0;
  color: var(--text-accent);
}

.otp-banner__label {
  color: var(--text-secondary);
}

.otp-banner__code {
  font-family: var(--font-mono);
  font-size: var(--font-size-md);
  font-weight: 600;
  letter-spacing: 0.08em;
  color: var(--text-primary);
  user-select: all;
}

.otp-banner__actions {
  display: flex;
  gap: var(--space-xs);
  margin-left: auto;
}
</style>
