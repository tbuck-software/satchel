<script setup lang="ts">
import { ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { useAccountsStore } from '@/stores/accounts';
import { useToast } from '@/composables/useToast';
import { authErrorLabel } from '@/utils/oauthErrors';
import { translateBackendError } from '@/utils/backendErrors';
import { useConfirm } from '@/composables/useConfirm';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';

const props = withDefaults(defineProps<{ variant?: 'strip' | 'card' }>(), { variant: 'strip' });
const accounts = useAccountsStore();
const toast = useToast();
const busy = ref(new Set<string>());
const { t } = useI18n();
const { ask } = useConfirm();
const resetting = ref(false);

/** What a reset clears, as the dialog lists it. */
async function resetCredentials() {
  if (resetting.value) return;
  const confirmed = await ask({
    title: t('settings.accounts.credentialLock.resetConfirmTitle'),
    body: t('settings.accounts.credentialLock.resetConfirmBody'),
    detail: t('settings.accounts.credentialLock.resetLostRecovery'),
    fields: [
      { label: t('settings.accounts.credentialLock.resetLostAccounts'), value: t('settings.accounts.credentialLock.resetLostAccountsWhat') },
      { label: t('settings.accounts.credentialLock.resetLostKeys'), value: t('settings.accounts.credentialLock.resetLostKeysWhat') },
      { label: t('settings.accounts.credentialLock.resetLostOther'), value: t('settings.accounts.credentialLock.resetLostOtherWhat') },
    ],
    confirmLabel: t('settings.accounts.credentialLock.resetConfirm'),
    tone: 'danger',
  });
  if (!confirmed) return;
  resetting.value = true;
  try {
    await accounts.resetStoredCredentials();
    toast.success(t('settings.accounts.credentialLock.resetDone'));
  } catch (err) {
    toast.error(t('settings.accounts.credentialLock.resetFailed', {
      error: translateBackendError(err) ?? (err instanceof Error ? err.message : String(err)),
    }));
  } finally {
    resetting.value = false;
  }
}

/** A key stored as a message key reads as its sentence; a provider's wording stays verbatim. */
function errorDetail(error?: string | null): string {
  if (error?.startsWith('backend.errors.')) return t(error);
  return authErrorLabel(error);
}

async function reauth(accountId: string) {
  if (busy.value.has(accountId)) return;
  busy.value = new Set(busy.value).add(accountId);
  try {
    await accounts.startReauth(accountId);
    toast.success(t('settings.accounts.reauth.success'));
  } catch (err) {
    toast.error(t('settings.accounts.reauth.failed', {
      error: err instanceof Error ? err.message : String(err),
    }));
  } finally {
    const next = new Set(busy.value);
    next.delete(accountId);
    busy.value = next;
  }
}
</script>

<template>
  <div
    v-if="accounts.credentialLock || accounts.accountsWithAuthError.length > 0"
    class="reauth"
    :class="`reauth--${props.variant}`"
  >
    <AppBanner
      v-if="accounts.credentialLock?.keyUnavailable"
      tone="danger"
      :variant="props.variant"
      :title="t(accounts.credentialLock.keyLost ? 'settings.accounts.credentialLock.lostTitle' : 'settings.accounts.credentialLock.keyTitle')"
      :detail="t(accounts.credentialLock.keyLost ? 'settings.accounts.credentialLock.lostDetail' : 'settings.accounts.credentialLock.keyDetail')"
    >
      <template v-if="accounts.credentialLock.keyLost" #actions>
        <AppButton size="sm" variant="danger" :disabled="resetting" @click="resetCredentials">
          {{ t('settings.accounts.credentialLock.reset') }}
        </AppButton>
      </template>
    </AppBanner>
    <AppBanner
      v-else-if="accounts.credentialLock"
      tone="danger"
      :variant="props.variant"
      :title="t('settings.accounts.credentialLock.unreadableTitle', { count: accounts.credentialLock.unreadableAccounts }, accounts.credentialLock.unreadableAccounts)"
      :detail="t('settings.accounts.credentialLock.unreadableDetail')"
    />
    <AppBanner
      v-for="account in accounts.accountsWithAuthError"
      :key="account.id"
      tone="danger"
      :variant="props.variant"
      :title="t('settings.accounts.reauth.bannerTitle', { email: account.email })"
      :detail="errorDetail(account.lastOauthError) || t('settings.accounts.reauth.expired')"
    >
      <template #actions>
        <AppButton
          size="sm"
          variant="primary"
          :disabled="busy.has(account.id)"
          @click="reauth(account.id)"
        >
          {{ busy.has(account.id) ? t('settings.accounts.reauth.running') : t('settings.accounts.reauth.action') }}
        </AppButton>
      </template>
    </AppBanner>
  </div>
</template>

<style scoped>
.reauth {
  display: flex;
  flex-direction: column;
  flex-shrink: 0;
}

.reauth--card {
  gap: var(--space-xs);
}
</style>
