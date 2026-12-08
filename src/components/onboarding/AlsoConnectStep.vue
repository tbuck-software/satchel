<script setup lang="ts">
/**
 * The optional part of an OAuth setup: tick what else to connect, one consent
 * for all of it. Skipping is always possible, also while the browser is open.
 */
import { computed, onBeforeUnmount, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import AppButton from '@/components/ui/AppButton.vue';
import AppCheckbox from '@/components/ui/AppCheckbox.vue';
import { usePermissionGrant } from '@/composables/usePermissionGrant';
import { useAccountsStore } from '@/stores/accounts';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { missingOffers, type PermissionOffer } from '@/utils/permissionOffers';

const props = defineProps<{ accountId: string }>();
const emit = defineEmits<{ done: [] }>();
const { t } = useI18n();
const accounts = useAccountsStore();
const { offerTitle, dismiss, grant } = usePermissionGrant();

const account = accounts.accounts.find((entry) => entry.id === props.accountId);
// Fixed when the step opens: the list must not change under the checkboxes.
const offers = missingOffers(account?.provider ?? '', account?.oauthScopes);
const ticked = ref<PermissionOffer['id'][]>([]);
const chosen = computed(() => offers.filter((offer) => ticked.value.includes(offer.id)));
const busy = ref(false);
const error = ref('');
/** Set after a consent that left something out. */
const declined = ref<PermissionOffer[] | null>(null);
let left = false;
onBeforeUnmount(() => { left = true; });

function tick(id: PermissionOffer['id'], value: boolean) {
  ticked.value = value ? [...ticked.value, id] : ticked.value.filter((entry) => entry !== id);
}

async function connect() {
  if (busy.value || chosen.value.length === 0) return;
  busy.value = true;
  error.value = '';
  const asked = chosen.value;
  try {
    const missing = await grant(props.accountId, asked);
    await dismiss(props.accountId, offers.filter((offer) => !asked.includes(offer)));
    if (left) return;
    if (missing.length === 0) emit('done');
    else declined.value = missing;
  } catch (cause) {
    error.value = backendErrorLabel(cause);
  } finally {
    busy.value = false;
  }
}

function skip() {
  // A choice that cannot be saved only means the hint asks again.
  void dismiss(props.accountId, offers).catch(() => undefined);
  emit('done');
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
      <div class="actions">
        <AppButton variant="primary" size="sm" @click="emit('done')">{{ t('permissions.step.continue') }}</AppButton>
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
        <AppButton variant="ghost" size="sm" @click="skip">{{ t('permissions.step.skip') }}</AppButton>
        <AppButton variant="primary" size="sm" :disabled="busy || chosen.length === 0" @click="void connect()">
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
