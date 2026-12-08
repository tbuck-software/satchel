<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import {
  backendCommandsAvailable,
  backendGetAccountConnectionSecurity,
  backendUpdateAccountConnectionSecurity,
  translateBackendError,
  type StoredPlaintext,
} from '@/services/backend';
import { useToast } from '@/composables/useToast';
import { useConnectionStore } from '@/stores/connection';
import { transportErrorText } from '@/utils/transportLabels';
import AppButton from '@/components/ui/AppButton.vue';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';

/**
 * How an IMAP or POP3 account secures its connections. Only a choice the
 * servers accept is kept: saving tests the incoming and outgoing server first.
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

async function load() {
  loaded.value = false;
  if (!commandsAvailable) return;
  try {
    const current = await backendGetAccountConnectionSecurity(props.accountId);
    saved.value = { incoming: current.incoming ?? '', smtp: current.smtp ?? '' };
    incoming.value = saved.value.incoming;
    outgoing.value = saved.value.smtp;
    incomingPlaintext.value = current.incoming_plaintext ?? null;
    outgoingPlaintext.value = current.smtp_plaintext ?? null;
    loaded.value = true;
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
    const raw = transportErrorText(error);
    toast.error(t('settings.accounts.security.failed', { error: translateBackendError(raw) }));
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
