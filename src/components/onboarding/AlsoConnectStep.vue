<script setup lang="ts">
/**
 * The optional part of an OAuth setup: tick what else to connect, one consent
 * for all of it. Skipping is always possible, also while the browser is open.
 */
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import AppButton from '@/components/ui/AppButton.vue';
import AppCheckbox from '@/components/ui/AppCheckbox.vue';
import { usePermissionGrant, type RecoveredConsent } from '@/composables/usePermissionGrant';
import { useAccountsStore } from '@/stores/accounts';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { missingOffers, offersFor, type PermissionOffer } from '@/utils/permissionOffers';

const props = defineProps<{
  accountId: string;
  /** A consent from before a restart: show its outcome instead of asking again. */
  recovered?: RecoveredConsent | null;
}>();
const emit = defineEmits<{
  /** The consent the step now stands for: the wizard acknowledges it if it is closed some other way. */
  flow: [state: string];
  done: [];
}>();
const { t } = useI18n();
const accounts = useAccountsStore();
const { offerTitle, dismiss, grant, resume, finish } = usePermissionGrant();

const account = accounts.accounts.find((entry) => entry.id === props.accountId);
// Fixed when the step opens: the list must not change under the checkboxes.
const offers = props.recovered
  ? offersFor(account?.provider ?? '', props.recovered.offered)
  : missingOffers(account?.provider ?? '', account?.oauthScopes);
const selected = props.recovered?.selected ?? [];
const ticked = ref<PermissionOffer['id'][]>(offers
  .filter((offer) => offer.purposes.some((purpose) => selected.includes(purpose)))
  .map((offer) => offer.id));
const chosen = computed(() => offers.filter((offer) => ticked.value.includes(offer.id)));
const busy = ref(false);
const error = ref('');
const skipping = ref(false);
/** The choice could not be saved; the hint will simply ask again. */
const skipFailed = ref(false);
/** Set after a consent that left something out. */
const declined = ref<PermissionOffer[] | null>(null);
let left = false;
onBeforeUnmount(() => { left = true; });

/** The newest consent started or recovered here; the one to acknowledge on the way out. */
let flowState = props.recovered?.state ?? '';
function track(state: string) {
  flowState = state;
  emit('flow', state);
}
const leaving = ref(false);
/** Acknowledging failed once; the next press goes on regardless, the step reappears next start. */
const leaveFailed = ref(false);

/** Acknowledge the recorded consent, and only then go on. */
async function leave() {
  if (leaving.value) return;
  if (flowState && !leaveFailed.value) {
    leaving.value = true;
    try {
      await finish(props.accountId, flowState);
    } catch (cause) {
      error.value = backendErrorLabel(cause);
      leaveFailed.value = true;
      return;
    } finally {
      leaving.value = false;
    }
  }
  if (!left) emit('done');
}

function tick(id: PermissionOffer['id'], value: boolean) {
  ticked.value = value ? [...ticked.value, id] : ticked.value.filter((entry) => entry !== id);
}

async function settle(consent: () => Promise<PermissionOffer[]>) {
  busy.value = true;
  error.value = '';
  try {
    const missing = await consent();
    if (left) return;
    if (missing.length === 0) await leave();
    else declined.value = missing;
  } catch (cause) {
    error.value = backendErrorLabel(cause);
  } finally {
    busy.value = false;
  }
}

function connect() {
  if (busy.value || chosen.value.length === 0) return;
  const asked = chosen.value;
  void settle(() => grant(props.accountId, asked, { offered: offers, onStarted: track }));
}

onMounted(() => {
  const pending = props.recovered;
  if (!pending) return;
  void settle(() => resume(pending));
});

async function skip() {
  if (skipFailed.value) {
    await leave();
    return;
  }
  if (skipping.value) return;
  skipping.value = true;
  try {
    await dismiss(props.accountId, offers);
    await leave();
  } catch (cause) {
    error.value = backendErrorLabel(cause);
    skipFailed.value = true;
  } finally {
    skipping.value = false;
  }
}

/** What the consent asked for, each with its outcome. */
const outcome = computed(() => chosen.value.map((offer) => {
  const missing = declined.value?.find((entry) => entry.id === offer.id);
  return { id: offer.id, title: offerTitle(missing ?? offer), granted: !missing };
}));
</script>

<template>
  <div class="also-connect">
    <p class="copy">{{ t('permissions.step.copy') }}</p>

    <template v-if="declined">
      <ul class="outcome" role="status">
        <li v-for="item in outcome" :key="item.id" :data-granted="item.granted">
          <strong>{{ item.title }}</strong>
          <span>{{ item.granted ? t('permissions.step.granted') : t('permissions.step.declined') }}</span>
        </li>
      </ul>
      <p class="copy">{{ t('permissions.step.later') }}</p>
      <p v-if="error" class="error" role="alert">{{ error }}</p>
      <div class="actions">
        <AppButton variant="primary" size="sm" :disabled="leaving" @click="void leave()">{{ t('permissions.step.continue') }}</AppButton>
      </div>
    </template>

    <template v-else>
      <AppCheckbox
        v-for="offer in offers"
        :key="offer.id"
        :model-value="ticked.includes(offer.id)"
        :disabled="busy"
        :data-offer="offer.id"
        @update:model-value="tick(offer.id, $event)"
      >
        {{ offerTitle(offer) }}
        <template #hint>{{ t(`permissions.offer.${offer.id}.hint`) }}</template>
      </AppCheckbox>
      <p v-if="busy" class="copy" role="status">{{ t('permissions.step.waiting') }}</p>
      <p v-if="error" class="error" role="alert">{{ error }}</p>
      <div class="actions">
        <AppButton variant="ghost" size="sm" :disabled="skipping || leaving" @click="void skip()">
          {{ skipFailed || leaveFailed ? t('permissions.step.continue') : t('permissions.step.skip') }}
        </AppButton>
        <AppButton variant="primary" size="sm" :disabled="busy || chosen.length === 0" @click="connect">
          {{ t('permissions.step.connect') }}
        </AppButton>
      </div>
    </template>
  </div>
</template>

<style scoped>
.also-connect { display: grid; gap: var(--space-md); }
.copy, .error { margin: 0; font-size: var(--font-size-sm); color: var(--text-secondary); }
.error { color: var(--accent-red-soft); }
.outcome { display: grid; gap: var(--space-sm); margin: 0; padding: 0; list-style: none; }
.outcome li { display: flex; justify-content: space-between; gap: var(--space-md); font-size: var(--font-size-sm); }
.outcome span { color: var(--text-secondary); }
.actions { display: flex; justify-content: space-between; flex-wrap: wrap; gap: var(--space-sm); }
.actions > :only-child { margin-left: auto; }
</style>
