<script setup lang="ts">
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { useAccountsStore } from '@/stores/accounts';
import { useUiStore } from '@/stores/ui';
import type { Account } from '@/types/mail';
import { useToast } from '@/composables/useToast';
import { authErrorLabel } from '@/utils/oauthErrors';
import { useConfirm } from '@/composables/useConfirm';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';

const props = withDefaults(defineProps<{ variant?: 'strip' | 'card' }>(), { variant: 'strip' });
const accounts = useAccountsStore();
const ui = useUiStore();
const toast = useToast();
const busy = ref(new Set<string>());
const { t } = useI18n();
const { ask } = useConfirm();
const resetting = ref(false);
const unlocking = ref(false);

/** The banner has said why; now let the system ask. */
async function unlockKey() {
  if (unlocking.value) return;
  unlocking.value = true;
  try {
    await accounts.unlockCredentialKey();
  } catch (err) {
    toast.error(backendErrorLabel(err));
  } finally {
    unlocking.value = false;
  }
}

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
      error: backendErrorLabel(err),
    }));
  } finally {
    resetting.value = false;
  }
}

/**
 * What can bring an account back: an OAuth account signs in again; a password
 * mailbox is set up again (it reattaches its mail); feeds, scripts and webhooks
 * have no recovery action here.
 */
function recovery(account: Account): 'oauth' | 'setup' | null {
  if (account.kind !== 'email') return null;
  if (account.provider === 'gmail' || account.provider === 'outlook') return 'oauth';
  if (account.provider === 'imap' || account.provider === 'pop3') return 'setup';
  return null;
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
      error: backendErrorLabel(err),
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
      v-if="accounts.credentialLock?.keychain"
      :tone="accounts.credentialLock.keychain === 'denied' ? 'danger' : 'info'"
      :variant="props.variant"
      full-detail
      :title="t(accounts.credentialLock.keychain === 'denied' ? 'settings.accounts.credentialLock.deniedTitle' : 'settings.accounts.credentialLock.promptTitle')"
      :detail="t(accounts.credentialLock.keychain === 'denied' ? 'settings.accounts.credentialLock.deniedDetail' : 'settings.accounts.credentialLock.promptDetail')"
    >
      <template #actions>
        <AppButton size="sm" variant="primary" :disabled="unlocking" @click="unlockKey">
          {{ t(accounts.credentialLock.keychain === 'denied' ? 'settings.accounts.credentialLock.retry' : 'settings.accounts.credentialLock.promptAction') }}
        </AppButton>
      </template>
    </AppBanner>
    <AppBanner
      v-else-if="accounts.credentialLock?.keyUnavailable"
      tone="danger"
      :variant="props.variant"
      :title="t(accounts.credentialLock.keyLost ? 'settings.accounts.credentialLock.lostTitle' : 'settings.accounts.credentialLock.keyTitle')"
      :detail="t(accounts.credentialLock.keyLost ? 'settings.accounts.credentialLock.lostDetail' : 'settings.accounts.credentialLock.keyDetail')"
    >
      <template #actions>
        <AppButton v-if="accounts.credentialLock.keyLost" size="sm" variant="danger" :disabled="resetting" @click="resetCredentials">
          {{ t('settings.accounts.credentialLock.reset') }}
        </AppButton>
        <AppButton v-else size="sm" variant="primary" :disabled="unlocking" @click="unlockKey">
          {{ t('settings.accounts.credentialLock.retry') }}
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
      <template v-if="recovery(account)" #actions>
        <AppButton
          v-if="recovery(account) === 'oauth'"
          size="sm"
          variant="primary"
          :disabled="busy.has(account.id)"
          @click="reauth(account.id)"
        >
          {{ busy.has(account.id) ? t('settings.accounts.reauth.running') : t('settings.accounts.reauth.action') }}
        </AppButton>
        <AppButton v-else size="sm" variant="primary" @click="ui.openAccountSetup()">
          {{ t('settings.accounts.reauth.setupAgain') }}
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
