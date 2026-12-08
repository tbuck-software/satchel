<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import {
  backendCommandsAvailable,
  backendGetAccountConnectionSecurity,
  backendUpdateAccountConnectionSecurity,
  type StoredPlaintext,
} from '@/services/backend';
import {
  backendListCertificatePins,
  backendRemoveCertificatePin,
  type BackendCertificatePin,
} from '@/services/backend/certificatePins';
import { useToast } from '@/composables/useToast';
import { trustRejectedCertificate } from '@/composables/useCertificatePin';
import { useConnectionStore } from '@/stores/connection';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import type { CertificateRejection } from '@/utils/certificateRejection';
import { commandCertificateRejection } from '@/utils/commandCertificate';
import LocalCertificateOffer from '@/components/common/LocalCertificateOffer.vue';
import AppButton from '@/components/ui/AppButton.vue';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';

/**
 * How an IMAP or POP3 account secures its connections. Only a choice the
 * servers accept is kept: saving tests the incoming and outgoing server first.
 * Certificates pinned for a server on this computer are listed and removed here.
 */
const props = defineProps<{ accountId: string }>();
const { t } = useI18n();
const toast = useToast();
const connection = useConnectionStore();
const commandsAvailable = backendCommandsAvailable();

type Choice = '' | 'implicit' | 'starttls';
const incoming = ref<Choice>('');
const outgoing = ref<Choice>('');
const saved = ref({ incoming: '' as Choice, smtp: '' as Choice });
/** Set while a server is still stored without encryption (`tls: false`). */
const incomingPlaintext = ref<StoredPlaintext | null>(null);
const outgoingPlaintext = ref<StoredPlaintext | null>(null);
const loaded = ref(false);
const busy = ref(false);
const pins = ref<BackendCertificatePin[]>([]);
/** The local server's certificate the last save ran into. */
const offer = ref<CertificateRejection | null>(null);
watch([incoming, outgoing], () => { offer.value = null; });

// The choices are locked while a save runs: what was tested is what is kept.
// An unencrypted server offers no "Automatic": that would keep it as it is,
// and nothing is selected until a security is chosen.
function optionsFor(plaintext: StoredPlaintext | null) {
  const automatic = { value: '', label: t('settings.accounts.security.auto'), disabled: busy.value };
  return [
    ...(plaintext ? [] : [automatic]),
    { value: 'implicit', label: t('settings.accounts.security.implicit'), disabled: busy.value },
    { value: 'starttls', label: t('settings.accounts.security.starttls'), disabled: busy.value },
  ];
}
const incomingOptions = computed(() => optionsFor(incomingPlaintext.value));
const outgoingOptions = computed(() => optionsFor(outgoingPlaintext.value));

function plaintextNote(plaintext: StoredPlaintext): string {
  return plaintext === 'localOnly'
    ? t('settings.accounts.security.plaintextLocal')
    : t('settings.accounts.security.plaintextRefused');
}

const dirty = computed(() => incoming.value !== saved.value.incoming || outgoing.value !== saved.value.smtp);

async function loadPins() {
  const accountId = props.accountId;
  try {
    const all = await backendListCertificatePins();
    if (accountId === props.accountId) pins.value = all.filter((pin) => pin.account_id === accountId);
  } catch {
    pins.value = [];
  }
}

async function load() {
  loaded.value = false;
  offer.value = null;
  pins.value = [];
  if (!commandsAvailable) return;
  try {
    const current = await backendGetAccountConnectionSecurity(props.accountId);
    saved.value = { incoming: current.incoming ?? '', smtp: current.smtp ?? '' };
    incoming.value = saved.value.incoming;
    outgoing.value = saved.value.smtp;
    incomingPlaintext.value = current.incoming_plaintext ?? null;
    outgoingPlaintext.value = current.smtp_plaintext ?? null;
    loaded.value = true;
    await loadPins();
  } catch {
    // Without the current values there is nothing to edit.
  }
}
watch(() => props.accountId, load, { immediate: true });

function reset() {
  incoming.value = saved.value.incoming;
  outgoing.value = saved.value.smtp;
}

async function save() {
  if (!dirty.value || busy.value) return;
  busy.value = true;
  offer.value = null;
  const submitted = { incoming: incoming.value, smtp: outgoing.value };
  try {
    await backendUpdateAccountConnectionSecurity(
      props.accountId,
      submitted.incoming || null,
      submitted.smtp || null,
    );
    saved.value = submitted;
    // A chosen security replaces the stored `tls: false`.
    if (submitted.incoming) incomingPlaintext.value = null;
    if (submitted.smtp) outgoingPlaintext.value = null;
    toast.success(t('settings.accounts.security.saved'));
    connection.requestRetry();
  } catch (error) {
    const rejection = commandCertificateRejection(error);
    if (rejection?.pinAllowed) offer.value = rejection;
    else toast.error(t('settings.accounts.security.failed', { error: backendErrorLabel(error) }));
  } finally {
    busy.value = false;
  }
}

/** Pins the offered certificate, then repeats the save that ran into it. */
async function trustCertificate() {
  const rejection = offer.value;
  if (!rejection || busy.value) return;
  busy.value = true;
  try {
    await trustRejectedCertificate(rejection, props.accountId);
  } catch (error) {
    toast.error(t('certificates.local.trustFailed', { error: backendErrorLabel(error) }));
    return;
  } finally {
    busy.value = false;
  }
  offer.value = null;
  await loadPins();
  if (dirty.value) await save();
  else connection.requestRetry();
}

async function removePin(pin: BackendCertificatePin) {
  if (busy.value) return;
  busy.value = true;
  try {
    await backendRemoveCertificatePin(props.accountId, pin.host, pin.port);
    await loadPins();
    connection.requestRetry();
  } catch (error) {
    toast.error(t('certificates.local.removeFailed', { error: backendErrorLabel(error) }));
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <form v-if="loaded" class="account-security" @submit.prevent="save">
    <div class="setting-row setting-row--stack-phone">
      <div class="setting-info">
        <span class="setting-label">{{ t('settings.accounts.security.incoming') }}</span>
        <span>{{ t('settings.accounts.security.incomingHint') }}</span>
        <span v-if="incomingPlaintext" class="account-security__warning" data-testid="account-security-incoming-plaintext">
          {{ plaintextNote(incomingPlaintext) }}
        </span>
      </div>
      <SegmentedControl v-model="incoming" :options="incomingOptions" :aria-label="t('settings.accounts.security.incoming')" />
    </div>
    <div class="setting-row setting-row--stack-phone">
      <div class="setting-info">
        <span class="setting-label">{{ t('settings.accounts.security.outgoing') }}</span>
        <span>{{ t('settings.accounts.security.outgoingHint') }}</span>
        <span v-if="outgoingPlaintext" class="account-security__warning" data-testid="account-security-outgoing-plaintext">
          {{ plaintextNote(outgoingPlaintext) }}
        </span>
      </div>
      <SegmentedControl v-model="outgoing" :options="outgoingOptions" :aria-label="t('settings.accounts.security.outgoing')" />
    </div>
    <div v-for="pin in pins" :key="`${pin.host}:${pin.port}`" class="setting-row setting-row--stack-phone" data-testid="account-security-pin">
      <div class="setting-info">
        <span class="setting-label">{{ t('certificates.local.pinnedLabel', { host: pin.host, port: pin.port }) }}</span>
        <code class="account-security__fingerprint">{{ pin.fingerprint }}</code>
      </div>
      <AppButton size="sm" :disabled="busy" @click="removePin(pin)">{{ t('certificates.local.remove') }}</AppButton>
    </div>
    <LocalCertificateOffer v-if="offer" class="account-security__offer" :rejection="offer" :busy="busy" @trust="trustCertificate" />
    <div v-if="dirty" class="setting-row setting-row--single account-security__actions">
      <p class="account-security__note">{{ t('settings.accounts.security.checkNote') }}</p>
      <div class="account-security__buttons">
        <AppButton size="sm" :disabled="busy" @click="reset">{{ t('common.cancel') }}</AppButton>
        <AppButton type="submit" size="sm" variant="primary" :disabled="busy" data-testid="account-security-save">
          {{ busy ? t('settings.accounts.security.checking') : t('common.save') }}
        </AppButton>
      </div>
    </div>
  </form>
</template>

<style scoped src="./settingsRows.css"></style>
<style scoped>
.account-security {
  display: grid;
}

.account-security__warning {
  color: var(--accent-amber-soft);
}

.account-security__offer {
  margin: var(--space-sm) var(--space-md);
}

.account-security__fingerprint {
  color: var(--text-secondary);
  font-family: var(--font-mono);
  font-size: var(--font-size-xs);
  overflow-wrap: anywhere;
  user-select: text;
}

.account-security__note {
  margin: 0;
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}

.account-security__buttons {
  display: flex;
  justify-content: flex-end;
  gap: var(--space-sm);
}

.account-security__actions {
  grid-template-columns: minmax(0, 1fr) auto;
}
</style>
