<script setup lang="ts">
/**
 * "New features need more permissions": a quiet, dismissible notice for
 * accounts signed in before a feature existed. Nothing here blocks mail.
 */
import { computed, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';
import { usePermissionGrant } from '@/composables/usePermissionGrant';
import { useToast } from '@/composables/useToast';
import { useAccountsStore } from '@/stores/accounts';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { offersToHint, type PermissionOffer } from '@/utils/permissionOffers';

const props = withDefaults(defineProps<{
  /** Only this account's hint. */
  accountId?: string;
  /** Every account that has one; otherwise one at a time. */
  all?: boolean;
  variant?: 'strip' | 'card';
}>(), { accountId: undefined, all: false, variant: 'card' });

const { t } = useI18n();
const accounts = useAccountsStore();
const toast = useToast();
const { offerTitle, dismiss, grant } = usePermissionGrant();
const busy = ref('');

const hints = computed(() => {
  if (accounts.credentialLock) return [];
  const found = accounts.accounts
    .filter((account) => !props.accountId || account.id === props.accountId)
    .map((account) => ({ account, offers: offersToHint(account) }))
    .filter((hint) => hint.offers.length > 0);
  return props.all ? found : found.slice(0, 1);
});

const titles = (offers: PermissionOffer[]) => offers.map(offerTitle).join(', ');

async function run(accountId: string, action: () => Promise<void>) {
  if (busy.value) return;
  busy.value = accountId;
  try {
    await action();
  } catch (error) {
    toast.error(backendErrorLabel(error));
  } finally {
    busy.value = '';
  }
}

function grantAll(accountId: string, offers: PermissionOffer[]) {
  return run(accountId, async () => {
    const declined = await grant(accountId, offers);
    if (declined.length) toast.info(t('permissions.hint.declined', { features: titles(declined) }));
  });
}
</script>

<template>
  <div v-if="hints.length" class="permission-hints" data-testid="permission-hint">
    <AppBanner
      v-for="{ account, offers } in hints"
      :key="account.id"
      tone="info"
      :variant="variant"
      :title="t('permissions.hint.title')"
      :detail="t('permissions.hint.detail', { email: account.email, features: titles(offers) })"
    >
      <template #actions>
        <AppButton size="sm" variant="primary" :disabled="Boolean(busy)" @click="void grantAll(account.id, offers)">
          {{ busy === account.id ? t('permissions.hint.waiting') : t('permissions.hint.grant') }}
        </AppButton>
        <AppButton size="sm" variant="ghost" :disabled="Boolean(busy)" @click="void run(account.id, () => dismiss(account.id, offers))">
          {{ t('permissions.hint.notNow') }}
        </AppButton>
      </template>
    </AppBanner>
  </div>
</template>

<style scoped>
.permission-hints {
  display: flex;
  flex-direction: column;
  flex-shrink: 0;
  gap: var(--space-xs);
}
</style>
