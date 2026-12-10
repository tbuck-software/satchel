<script setup lang="ts">
/**
 * The standing half of the backend error channel.
 *
 * Every subsystem already reports into `connection.reportBackendError`, but
 * until this banner existed nothing read that store — a failed thread load
 * looked exactly like an empty mailbox. Anything that is over by the time it is
 * shown belongs in `useToast().error` instead; this one stays until the cause
 * is gone, because the problem does.
 *
 * A sync failure offers the fix that fits it: a rejected password leads to
 * the password, an expired OAuth grant signs in again, a host or TLS setup the
 * server refuses opens the account's settings; the server's own words stay
 * one click away. Everything else syncs again, and the button says that.
 *
 * A rejected server certificate is the server's fault, not the person's: it
 * gets the warning tone, names the account and the date, and can be hidden.
 * Hidden stays hidden for that certificate; the account keeps its marker in
 * the sidebar, and a different certificate is a new notice.
 *
 * Where it shows: as a card in the desktop sidebar footer, next to the sync
 * button, and in the phone's status sheet. It used to be a band across the
 * top of the window, above the page title; on the phone two of those stacked
 * and pushed the list down by a third of the screen. One instance is the
 * host: it keeps the drawer dot current and owns the certificate dialog,
 * whether or not it draws a notice itself.
 */
import { computed, onBeforeUnmount, ref, watchEffect } from 'vue';
import { useI18n } from 'vue-i18n';
import { useRouter } from 'vue-router';
import { useAccountsStore } from '@/stores/accounts';
import { useConnectionStore } from '@/stores/connection';
import { backendErrorLabel, backendErrorSourceLabel } from '@/utils/backendErrorLabels';
import { describeSyncFailure, isOutage } from '@/utils/syncFailures';
import { formatMoment } from '@/utils/listTime';
import { accountCertificateRejection } from '@/utils/certificateRejection';
import { certificateDetail, certificateShort, certificateTitle } from '@/utils/certificateLabels';
import { useCertificateTrustStore } from '@/stores/certificateTrust';
import { useUiStore } from '@/stores/ui';
import { useToast } from '@/composables/useToast';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import { X } from 'lucide';
import IconButton from '@/components/ui/IconButton.vue';
import { defineAsyncSurface } from '@/composables/useFocusReturn';

// Mounted here rather than in App: this banner already loads on demand and is
// always present, and the certificate code stays out of the startup bundle.
// The sidebar marker and the account settings open the same dialog.
const CertificateDialog = defineAsyncSurface(
  () => import('./CertificateDialog.vue'),
  { dismiss: () => certificates.closeDetails() },
);

const props = withDefaults(defineProps<{
  variant?: 'strip' | 'card';
  /** False: draw nothing, only host (the phone, whose notices live in a sheet). */
  notice?: boolean;
  /** False: a second, display-only instance; the host keeps dot and dialog. */
  host?: boolean;
}>(), { variant: 'strip', notice: true, host: true });

const connection = useConnectionStore();
const accounts = useAccountsStore();
const certificates = useCertificateTrustStore();
const ui = useUiStore();
const router = useRouter();
const toast = useToast();
const { t } = useI18n();

const isSync = computed(() => connection.backendErrorSource === 'sync');
// Certificate failures have their own banner below; everything else keeps this one.
const syncFailures = computed(() => (
  isSync.value
    ? connection.syncFailures
      .filter((failure) => !accountCertificateRejection(failure))
      .map((failure) => describeSyncFailure(failure, accounts.accounts))
    : []
));

/**
 * The button that fits each failure, once per account: a new password, a new
 * sign-in, or the server settings. Whatever has none of these is fixed, if at
 * all, by syncing again — the button every sync banner keeps.
 */
const remedies = computed(() => {
  const seen = new Set<string>();
  return syncFailures.value.flatMap((failure) => {
    if (failure.remedy === 'retry' || !failure.remedyAccountId) return [];
    const key = `${failure.remedy}:${failure.remedyAccountId}`;
    if (seen.has(key)) return [];
    seen.add(key);
    return [{ key, remedy: failure.remedy, accountId: failure.remedyAccountId, account: failure.account }];
  });
});
const signingIn = ref(new Set<string>());

/** OAuth accounts sign in again in place; the settings page has the same button. */
async function signIn(accountId: string) {
  if (signingIn.value.has(accountId)) return;
  signingIn.value = new Set(signingIn.value).add(accountId);
  try {
    await accounts.startReauth(accountId);
  } catch (err) {
    toast.error(t('settings.accounts.reauth.failed', {
      error: backendErrorLabel(err),
    }));
  } finally {
    const next = new Set(signingIn.value);
    next.delete(accountId);
    signingIn.value = next;
  }
}
const onlyCertificates = computed(() => isSync.value
  && connection.syncFailures.length > 0
  && syncFailures.value.length === 0);
const certificateProblem = computed(() => (onlyCertificates.value ? certificates.visibleProblems[0] ?? null : null));
const certificateAccount = computed(() => {
  const id = certificateProblem.value?.accountId;
  const account = accounts.accounts.find((entry) => entry.id === id);
  return account?.displayName || account?.email || '';
});
const rejected = computed(() => {
  const byAccount = new Map(
    syncFailures.value
      .filter((failure) => failure.passwordRejected && failure.accountId)
      .map((failure) => [failure.accountId!, failure]),
  );
  return [...byAccount.values()];
});

/**
 * One account that has not synced for an hour or more is an outage, not a
 * hiccup: the headline names it and says since when. The October outage ran
 * for two days and was noticed only because no mail arrived.
 */
// Sync reports arrive every few seconds while it polls, but not during a
// backoff; the clock makes the headline turn at the hour regardless.
const now = ref(Date.now());
const clock = setInterval(() => { now.value = Date.now(); }, 60_000);
onBeforeUnmount(() => clearInterval(clock));

/** Failures that belong to an account. A blocked folder also reports a bare entry of its own. */
const accountFailures = computed(() => syncFailures.value.filter((failure) => failure.accountId));

const outage = computed(() => {
  const accountIds = new Set(accountFailures.value.map((failure) => failure.accountId));
  const [first] = accountFailures.value;
  if (accountIds.size !== 1 || !first?.accountId || !isOutage(first, now.value)) return null;
  const account = accounts.accounts.find((entry) => entry.id === first.accountId);
  return {
    accountId: first.accountId,
    account: account?.displayName || account?.email || first.account,
    since: formatMoment(first.since) ?? '',
  };
});

const title = computed(() => (outage.value
  ? t('errors.banner.accountOutage', { account: outage.value.account, since: outage.value.since })
  : backendErrorSourceLabel(connection.backendErrorSource)));

// The drawer handle on a phone: a dot while a certificate is rejected or an
// account has been failing for an hour, so the marker behind the closed
// drawer is not the only sign. A failure a minute old gets no dot: the handle
// would flicker with every hiccup. Owned here because this banner is always
// mounted and already knows both kinds of failure.
watchEffect(() => {
  if (!props.host) return;
  // An expired sign-in or a locked credential store needs a look as much as an outage.
  ui.drawerAttention = certificates.needsAttention
    || Boolean(accounts.credentialLock)
    || accounts.accountsWithAuthError.length > 0
    || connection.syncFailures.some((raw) => {
    if (accountCertificateRejection(raw)) return false;
    const failure = describeSyncFailure(raw, accounts.accounts);
    return failure.accountId !== null && isOutage(failure, now.value);
  });
});
const compact = computed(() => props.variant === 'strip' && ui.isMobile);
const detail = computed(() => (
  syncFailures.value.length > 0
    ? syncFailures.value.map((failure) => failure.label).join(' · ')
    : backendErrorLabel(connection.backendError)
));

/** The account's settings: password, server, and the last error in full. */
function updatePassword(accountId: string) {
  void router.push({ name: 'settings', query: { section: 'accounts', account: accountId } });
}
</script>

<template>
  <template v-if="props.notice">
  <AppBanner
    v-if="certificateProblem"
    class="connection-banner connection-banner--certificate"
    :class="{ 'connection-banner--compact': compact }"
    tone="warning"
    :variant="props.variant"
    :title="compact
      ? t('certificates.sidebar.problem', { account: certificateAccount, problem: certificateShort(certificateProblem.rejection) })
      : certificateTitle(certificateProblem.rejection, certificateAccount)"
    :detail="compact ? undefined : certificateDetail(certificateProblem.rejection)"
  >
    <template #actions>
      <template v-if="compact">
        <AppButton size="sm" variant="soft" @click="certificates.openDetails(certificateProblem.accountId)">
          {{ t('certificates.banner.details') }}
        </AppButton>
        <IconButton size="sm" :title="t('certificates.banner.hide')" @click="certificates.dismiss(certificateProblem.accountId)">
          <AppIcon :icon="X" />
        </IconButton>
      </template>
      <template v-else>
        <AppButton size="sm" variant="ghost" @click="certificates.dismiss(certificateProblem.accountId)">
          {{ t('certificates.banner.hide') }}
        </AppButton>
        <AppButton size="sm" variant="soft" @click="certificates.openDetails(certificateProblem.accountId)">
          {{ t('certificates.banner.details') }}
        </AppButton>
        <AppButton size="sm" variant="primary" :disabled="connection.retrying" @click="connection.requestRetry()">
          {{ connection.retrying ? t('errors.banner.retrying') : t('common.retry') }}
        </AppButton>
      </template>
    </template>
  </AppBanner>
  <AppBanner
    v-else-if="connection.backendError && !onlyCertificates"
    class="connection-banner"
    tone="danger"
    :variant="props.variant"
    :title="title"
    :detail="detail"
  >
    <details v-if="rejected.length > 0" class="connection-banner__server">
      <summary>{{ t('errors.banner.serverResponse') }}</summary>
      <code v-for="failure in rejected" :key="failure.accountId!">{{ failure.serverText }}</code>
    </details>
    <template #actions>
      <template v-for="remedy in remedies" :key="remedy.key">
        <AppButton
          v-if="remedy.remedy === 'signIn'"
          size="sm"
          variant="primary"
          :title="remedy.account"
          :disabled="signingIn.has(remedy.accountId)"
          @click="void signIn(remedy.accountId)"
        >
          {{ signingIn.has(remedy.accountId) ? t('errors.banner.signingIn') : t('errors.banner.signInAgain') }}
        </AppButton>
        <AppButton
          v-else
          size="sm"
          variant="primary"
          :title="remedy.account"
          @click="updatePassword(remedy.accountId)"
        >
          {{ remedy.remedy === 'password' ? t('errors.banner.updatePassword') : t('errors.banner.openAccount') }}
        </AppButton>
      </template>
      <AppButton
        v-if="outage && remedies.length === 0"
        size="sm"
        variant="ghost"
        @click="updatePassword(outage.accountId)"
      >
        {{ t('errors.banner.openAccount') }}
      </AppButton>
      <!-- A failed sync is retried by syncing, and says so. -->
      <AppButton
        size="sm"
        :variant="remedies.length > 0 ? 'ghost' : 'primary'"
        :disabled="connection.retrying"
        @click="connection.requestRetry()"
      >
        {{ connection.retrying
          ? t('errors.banner.retrying')
          : syncFailures.length > 0 ? t('errors.banner.syncAgain') : t('common.retry') }}
      </AppButton>
    </template>
  </AppBanner>
  </template>
  <CertificateDialog v-if="props.host && certificates.detailsAccountId" />
</template>

<style scoped>
/* The shell is a flex column; without this the banner is squeezed to nothing. */
.connection-banner {
  flex-shrink: 0;
}

/* Orange rather than the amber warning: the same colour as the account's
   marker in the sidebar, so banner and marker read as one fact. */
.connection-banner--certificate {
  background: color-mix(in srgb, var(--accent-orange) 10%, var(--bg-surface));
  border-bottom-color: color-mix(in srgb, var(--accent-orange) 26%, transparent);
}

.connection-banner--certificate.banner--card {
  border-color: color-mix(in srgb, var(--accent-orange) 26%, transparent);
}

.connection-banner--certificate :deep(.banner__icon) {
  color: var(--accent-orange);
}

/* The sentence says who has to act and since when; it may take two lines
   rather than lose its end to an ellipsis, as the raw error did. */
.connection-banner--certificate :deep(.banner__detail) {
  white-space: normal;
}

/* The phone keeps one line: the title, Details and the cross. */
.connection-banner--compact :deep(.banner__title) {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.connection-banner--compact :deep(.banner__copy) {
  min-width: 0;
}

.connection-banner__server {
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}

.connection-banner__server[open] {
  flex-basis: 100%;
}

.connection-banner__server summary {
  cursor: pointer;
}

.connection-banner__server code {
  display: block;
  margin-top: var(--space-2xs);
  font-family: var(--font-mono);
  overflow-wrap: anywhere;
  white-space: pre-wrap;
}
</style>
