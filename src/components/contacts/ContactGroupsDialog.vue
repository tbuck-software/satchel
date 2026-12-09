<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { Pencil, Trash2 } from 'lucide';
import { useContactCardsStore } from '@/stores/contactCards';
import { useUiStore } from '@/stores/ui';
import { useConfirm } from '@/composables/useConfirm';
import { useToast } from '@/composables/useToast';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { cardInGroup, contactGroupKey, listedGroups } from '@/utils/contactGroups';
import type { BackendContactGroup } from '@/types/contacts';
import ModalShell from '@/components/ui/ModalShell.vue';
import PaneHeader from '@/components/ui/PaneHeader.vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import IconButton from '@/components/ui/IconButton.vue';
import ListRowButton from '@/components/ui/ListRowButton.vue';
import SectionHeading from '@/components/ui/SectionHeading.vue';

const emit = defineEmits<{ dismiss: []; show: [key: string] }>();
const { t } = useI18n();
const cards = useContactCardsStore();
const ui = useUiStore();
const toast = useToast();
const { ask } = useConfirm();

const busy = ref(false);
/** The new group's name, per account. */
const drafts = reactive<Record<string, string>>({});
const renaming = ref<{ key: string; name: string; etag: string | null } | null>(null);

const accounts = computed(() => cards.destinations
  .filter((item) => item.provider === 'google')
  .map((account) => ({
    ...account,
    groups: listedGroups(cards.groups, cards.cards)
      .filter((group) => group.account_id === account.account_id)
      .map((group) => ({
        ...group,
        key: contactGroupKey(group),
        members: cards.cards.filter((card) => cardInGroup(card, group)).length,
      })),
  })));

onMounted(() => void cards.loadGroups());

function dismiss() {
  if (!busy.value) emit('dismiss');
}
onBeforeUnmount(ui.registerOverlay({ isOpen: () => true, dismiss }));

async function run(action: () => Promise<unknown>): Promise<boolean> {
  if (busy.value) return false;
  busy.value = true;
  try {
    await action();
    return true;
  } catch (cause) {
    toast.error(t('contacts.groups.failed', { error: backendErrorLabel(cause) }));
    return false;
  } finally {
    busy.value = false;
  }
}

async function create(accountId: string) {
  const name = drafts[accountId]?.trim();
  if (!name) return;
  if (await run(() => cards.createGroup(accountId, name))) drafts[accountId] = '';
}

async function rename(group: BackendContactGroup) {
  const draft = renaming.value;
  const name = draft?.name.trim();
  if (!draft || !name) return;
  if (name === group.name || await run(() => cards.renameGroup(group, name, draft.etag))) {
    renaming.value = null;
    return;
  }
  // The group changed meanwhile: show what it is called now.
  const now = cards.groups.find((item) => contactGroupKey(item) === draft.key);
  if ((now?.etag ?? null) !== draft.etag) renaming.value = null;
}

async function remove(group: BackendContactGroup) {
  const confirmed = await ask({
    title: t('contacts.groups.deleteTitle'),
    body: t('contacts.groups.deleteConfirm', { name: group.name }),
    confirmLabel: t('common.delete'),
    tone: 'danger',
  });
  if (confirmed) await run(() => cards.deleteGroup(group));
}
</script>

<template>
  <ModalShell :label="t('contacts.groups.title')" width="460px" height="auto" @dismiss="dismiss">
    <PaneHeader :title="t('contacts.groups.title')" />
    <div class="groups">
      <p>{{ t('contacts.groups.hint') }}</p>
      <section v-for="account in accounts" :key="account.account_id" :data-testid="`groups-${account.account_id}`">
        <SectionHeading :label="account.email" />
        <AppBanner
          v-if="!account.can_write"
          tone="warning"
          variant="card"
          :title="t('contacts.editor.needsPermission', { email: account.email })"
        >
          <template #actions>
            <AppButton size="sm" variant="secondary" :disabled="busy" @click="run(() => cards.allowWriting(account.account_id))">
              {{ t('contacts.editor.allowEditing') }}
            </AppButton>
          </template>
        </AppBanner>
        <p v-if="!account.groups.length">{{ t('contacts.groups.none') }}</p>
        <div v-for="group in account.groups" :key="group.key" class="group">
          <form v-if="renaming?.key === group.key" class="line" @submit.prevent="rename(group)">
            <input v-model="renaming.name" :aria-label="t('contacts.groups.nameField')" :disabled="busy" />
            <AppButton size="sm" variant="primary" type="submit" :disabled="busy || !renaming.name.trim()">{{ t('common.save') }}</AppButton>
            <AppButton size="sm" variant="ghost" :disabled="busy" @click="renaming = null">{{ t('common.cancel') }}</AppButton>
          </form>
          <div v-else class="line">
            <ListRowButton class="name" @click="emit('show', group.key)">
              <span>{{ group.name }}</span>
              <small>{{ t('contacts.groups.members', { count: group.members }, group.members) }}</small>
            </ListRowButton>
            <small v-if="group.system">{{ t('contacts.groups.system') }}</small>
            <template v-else-if="account.can_write">
              <IconButton :title="t('contacts.groups.rename', { name: group.name })" :aria-label="t('contacts.groups.rename', { name: group.name })" :disabled="busy" @click="renaming = { key: group.key, name: group.name, etag: group.etag ?? null }">
                <AppIcon :icon="Pencil" />
              </IconButton>
              <IconButton :title="t('contacts.groups.delete', { name: group.name })" :aria-label="t('contacts.groups.delete', { name: group.name })" :disabled="busy" @click="remove(group)">
                <AppIcon :icon="Trash2" />
              </IconButton>
            </template>
          </div>
        </div>
        <form v-if="account.can_write" class="line" @submit.prevent="create(account.account_id)">
          <input v-model="drafts[account.account_id]" :aria-label="t('contacts.groups.newName')" :placeholder="t('contacts.groups.newName')" :disabled="busy" />
          <AppButton size="sm" variant="secondary" type="submit" :disabled="busy || !drafts[account.account_id]?.trim()">{{ t('contacts.groups.add') }}</AppButton>
        </form>
      </section>
      <div class="actions">
        <AppButton variant="ghost" :disabled="busy" @click="dismiss">{{ t('common.close') }}</AppButton>
      </div>
    </div>
  </ModalShell>
</template>

<style scoped>
.groups {
  min-height: 0;
  overflow-y: auto;
  display: grid;
  gap: var(--space-md);
  padding: var(--space-lg);
}
section {
  display: grid;
  gap: var(--space-sm);
}
p,
small {
  margin: 0;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}
.line {
  display: flex;
  align-items: center;
  gap: var(--space-sm);
}
.line .name {
  display: flex;
  flex: 1;
  min-width: 0;
  justify-content: space-between;
  gap: var(--space-sm);
}
.name span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
input {
  flex: 1;
  min-width: 0;
  padding: var(--space-2-5) var(--space-md);
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-raised);
  color: var(--text-primary);
  font: inherit;
}
.actions {
  display: flex;
  justify-content: flex-end;
}
</style>
