<script setup lang="ts">
import { computed, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { useContactCardsStore } from '@/stores/contactCards';
import { useToast } from '@/composables/useToast';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import type { BackendContactCard, CardFields } from '@/types/contacts';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';

const props = defineProps<{ card: BackendContactCard }>();
const emit = defineEmits<{ changed: [] }>();

const { t } = useI18n();
const cards = useContactCardsStore();
const toast = useToast();
const busy = ref(false);

const provider = computed(() => t(`contacts.providers.${props.card.provider}`));

const SCALARS = ['display_name', 'given_name', 'family_name', 'organization', 'job_title', 'birthday', 'notes'] as const;
/** Fields where the server's copy differs from the local one. */
const differing = computed(() => {
  const theirs = props.card.conflict;
  if (!theirs) return [];
  const mine = props.card.fields;
  const names: string[] = SCALARS.filter((key) => (mine[key] ?? null) !== (theirs[key] ?? null))
    .map((key) => t(`contacts.fields.${key}`));
  const lists: Array<[string, keyof CardFields]> = [
    [t('contacts.editor.sectionEmails'), 'emails'],
    [t('contacts.editor.sectionPhones'), 'phones'],
    [t('contacts.editor.sectionAddresses'), 'addresses'],
    [t('contacts.editor.groups'), 'categories'],
    [t('contacts.editor.groups'), 'groups'],
  ];
  for (const [label, key] of lists) {
    if (JSON.stringify(mine[key]) !== JSON.stringify(theirs[key])) names.push(label);
  }
  return names;
});

/** What the user is asked, by what changed on the server and what they did here. */
const copy = computed(() => {
  if (props.card.deleting) {
    return {
      title: t('contacts.sync.conflictDeleteTitle'),
      body: t('contacts.sync.conflictDeleteBody', { provider: provider.value }),
      keep: t('contacts.sync.deleteAnyway'),
      take: t('contacts.sync.keepContact'),
    };
  }
  if (props.card.conflict_kind === 'deleted') {
    return {
      title: t('contacts.sync.conflictDeletedTitle'),
      body: t('contacts.sync.conflictDeletedBody', { provider: provider.value }),
      keep: t('contacts.sync.restoreMine'),
      take: t('contacts.sync.acceptDeletion'),
    };
  }
  return {
    title: t('contacts.sync.conflictTitle'),
    body: t('contacts.sync.conflictBody', { fields: differing.value.join(', ') }),
    keep: t('contacts.sync.keepMine'),
    take: t('contacts.sync.useTheirs'),
  };
});

async function run(action: () => Promise<unknown>) {
  busy.value = true;
  try {
    await action();
    emit('changed');
  } catch (cause) {
    toast.error(t('contacts.sync.resolveFailed', { error: backendErrorLabel(cause) }));
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <AppBanner
    v-if="card.sync_state === 'conflict'"
    tone="warning"
    variant="card"
    :title="copy.title"
    :detail="copy.body"
  >
    <template #actions>
      <AppButton size="sm" variant="secondary" :disabled="busy" @click="run(() => cards.resolveConflict(card.id, true, card.revision))">
        {{ copy.keep }}
      </AppButton>
      <AppButton size="sm" variant="secondary" :disabled="busy" @click="run(() => cards.resolveConflict(card.id, false, card.revision))">
        {{ copy.take }}
      </AppButton>
    </template>
  </AppBanner>
  <AppBanner
    v-else-if="card.sync_state === 'failed'"
    tone="danger"
    variant="card"
    :title="t(card.deleting ? 'contacts.sync.failedDelete' : 'contacts.sync.failed', { provider, reason: card.sync_error ? backendErrorLabel(card.sync_error) : '' })"
  >
    <template #actions>
      <AppButton size="sm" variant="secondary" :disabled="busy" @click="run(() => cards.retry(card.id))">
        {{ t('contacts.sync.retry') }}
      </AppButton>
    </template>
  </AppBanner>
  <AppBanner v-else-if="card.sync_state === 'restore_held'" tone="warning" variant="card" :title="t('contacts.sync.heldAfterRestore', { provider })" />
  <AppBanner v-else-if="card.sync_state === 'pending'" tone="info" variant="card" :title="t('contacts.sync.pending', { provider })" />
</template>
