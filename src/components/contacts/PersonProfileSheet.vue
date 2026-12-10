<script setup lang="ts">
import AppIcon from '@/components/ui/AppIcon.vue';
import CardButton from '@/components/ui/CardButton.vue';
import { computed, ref, watch } from 'vue';
import { ChevronLeft } from 'lucide';
import { useRouter } from 'vue-router';
import type { Participant, Thread } from '@/types/mail';
import { backendBlockSender } from '@/services/backend';
import { useAccountsStore } from '@/stores/accounts';
import { useContactsStore } from '@/stores/contacts';
import { openDraftTarget } from '@/composables/openDraftTarget';
import { contactRecipient } from '@/utils/contactDrag';
import { useListSearchStore } from '@/stores/listSearch';
import { useSettingsStore } from '@/stores/settings';
import { useThreadsStore } from '@/stores/threads';
import { useToast } from '@/composables/useToast';
import { writeClipboardText } from '@/services/clipboard';
import { transportErrorLabel } from '@/utils/transportLabels';
import { formatListTime } from '@/utils/listTime';
import Avatar from '@/components/common/Avatar.vue';
import AppButton from '@/components/ui/AppButton.vue';
import IconButton from '@/components/ui/IconButton.vue';
import BottomSheet from '@/components/ui/BottomSheet.vue';
import ContactSyncNotice from '@/components/contacts/ContactSyncNotice.vue';
import { useContactCardsStore } from '@/stores/contactCards';
import { useContactCardDelete } from '@/composables/useContactCardDelete';
import { cardTitle } from '@/utils/contactCardTitle';
import { cardInGroup } from '@/utils/contactGroups';
import { defineAsyncSurface } from '@/composables/useFocusReturn';

const ContactEditorDialog = defineAsyncSurface(() => import('@/components/contacts/ContactEditorDialog.vue'));
import { useI18n } from 'vue-i18n';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { useConfirm } from '@/composables/useConfirm';
import { useVipSender } from '@/composables/useVipSender';

const props = defineProps<{
  open: boolean;
  person: Participant;
  /** The person's card when the caller knows it; otherwise it is found by address. */
  cardId?: string | null;
}>();

const emit = defineEmits<{
  dismiss: [];
  navigate: [];
}>();

const router = useRouter();
const { t } = useI18n();
const { ask } = useConfirm();
const accounts = useAccountsStore();
const contacts = useContactsStore();
const cards = useContactCardsStore();
const listSearch = useListSearchStore();
const settings = useSettingsStore();
const threads = useThreadsStore();
const toast = useToast();
const { confirmAndDelete } = useContactCardDelete();

/** What dragging the contact onto the open draft does, from the keyboard. */
function addToDraft() {
  openDraftTarget.value?.addRecipients([contactRecipient({ email: props.person.email, name: displayName.value })]);
  emit('dismiss');
}
const notes = ref('');
const editing = ref(false);
const saving = ref(false);
const saveError = ref('');

const normalizedEmail = computed(() => props.person.email.trim().toLowerCase());
const contact = computed(() => contacts.findByEmail(normalizedEmail.value));
const cardId = computed(() => props.cardId ?? contact.value?.card_id ?? null);
const card = computed(() => (cardId.value ? cards.byId.get(cardId.value) ?? null : null));
// Opened from a message the card list may not be read yet: fetch this one by id.
watch(cardId, (id) => { if (id && !cards.byId.has(id)) void cards.loadCard(id); }, { immediate: true });
// A card that is known but not here yet (loading, or failed) must not be answered with the
// plain-contact delete: that would leave the card, and its server copy, behind.
const cardUnavailable = computed(() => !!cardId.value && !card.value);
const displayName = computed(() =>
  (card.value && cardTitle(card.value.fields)) || contact.value?.display_name?.trim() || props.person.name.trim() || props.person.email,
);

function includesPerson(thread: Thread): boolean {
  return [...thread.participants, ...(thread.sentParticipants ?? [])].some(
    (participant) => participant.email.trim().toLowerCase() === normalizedEmail.value,
  );
}

const matchingThreads = computed(() => threads.threads
  .filter(includesPerson)
  .sort((left, right) =>
    new Date(right.lastMessageAt).getTime() - new Date(left.lastMessageAt).getTime(),
  ));
const recentThreads = computed(() => matchingThreads.value.slice(0, 5));

const messageCount = computed(() => matchingThreads.value.reduce(
  (sum, thread) => sum + thread.messageCount,
  0,
));
const accountNames = computed(() => {
  const ids = new Set(recentThreads.value.map((thread) => thread.accountId));
  return accounts.accounts
    .filter((account) => ids.has(account.id))
    .map((account) => account.displayName || account.email);
});
// The original address: the composable applies the same ASCII rule as the backend.
const vip = useVipSender(computed(() => props.person.email));
async function toggleVip() {
  try {
    await vip.toggle();
  } catch (err) {
    toast.error(backendErrorLabel(err));
  }
}
// A profile opened from a message has not read the group names.
watch(() => !!card.value?.fields.groups.length, (grouped) => { if (grouped) void cards.loadGroups(); }, { immediate: true });
const details = computed(() => {
  const fields = card.value?.fields;
  if (!fields) return [];
  const rows: Array<{ key: string; label: string; value: string }> = [];
  const work = [fields.job_title, fields.organization].filter(Boolean).join(', ');
  if (work) rows.push({ key: 'work', label: t('contacts.editor.sectionWork'), value: work });
  for (const email of fields.emails.filter((item) => item.value.trim().toLowerCase() !== normalizedEmail.value)) {
    rows.push({ key: `e-${email.value}`, label: t('contacts.add.email'), value: email.value });
  }
  for (const phone of fields.phones) rows.push({ key: `p-${phone.value}`, label: t('contacts.editor.phone'), value: phone.value });
  if (fields.birthday) rows.push({ key: 'bday', label: t('contacts.fields.birthday'), value: fields.birthday });
  const groups = cards.groups.filter((group) => card.value && cardInGroup(card.value, group)).map((group) => group.name);
  const named = [...groups, ...fields.categories].join(', ');
  if (named) rows.push({ key: 'groups', label: t('contacts.editor.groups'), value: named });
  return rows;
});
const pinned = computed(() => settings.pinnedContacts.includes(normalizedEmail.value));

watch(
  () => [props.open, normalizedEmail.value, contact.value?.notes] as const,
  ([open]) => {
    if (!open) return;
    notes.value = contact.value?.notes ?? '';
    saveError.value = '';
  },
  { immediate: true },
);

async function saveNotes() {
  if (saving.value) return;
  saving.value = true;
  saveError.value = '';
  try {
    await contacts.saveProfile({
      email: props.person.email,
      displayName: displayName.value,
      notes: notes.value,
    });
  } catch {
    saveError.value = t('contacts.profile.noteSaveFailed');
  } finally {
    saving.value = false;
  }
}

/** Their mail in every mailbox, as the list search — like a sidebar contact. */
function showAllMail() {
  emit('navigate');
  listSearch.open(`from:${normalizedEmail.value}`, 'all');
  void router.push({ name: 'inbox' });
}

function openThread(threadId: string) {
  emit('navigate');
  void router.push({ name: 'thread', params: { id: threadId } });
}

async function deletePerson() {
  if (cardUnavailable.value) return;
  // A card goes whole, from its provider too; its confirmation says so.
  if (card.value) {
    if (await confirmAndDelete(card.value)) emit('dismiss');
    return;
  }
  if (!contact.value) return;
  const confirmed = await ask({
    title: t('contacts.profile.deleteTitle'),
    body: t('contacts.profile.deleteConfirm', { email: props.person.email }),
    confirmLabel: t('common.delete'),
    tone: 'danger',
  });
  if (!confirmed) return;
  try {
    await contacts.remove(props.person.email);
    emit('dismiss');
  } catch (error) {
    toast.error(t('contacts.profile.deleteFailed', { error: transportErrorLabel(error) }));
  }
}

async function copyAddress() {
  try {
    await writeClipboardText(props.person.email);
    toast.success(t('common.copied'));
  } catch {
    toast.error(t('mail.contextMenu.copyFailed'));
  }
}

async function blockPerson() {
  const confirmed = await ask({
    title: t('contacts.profile.blockConfirm', { email: props.person.email }),
    confirmLabel: t('common.block'),
    tone: 'danger',
  });
  if (!confirmed) return;
  await backendBlockSender({ pattern: props.person.email });
  emit('dismiss');
}
</script>

<template>
  <Teleport to="body">
    <BottomSheet :label="$t('contacts.profile.label')" :open="props.open" @dismiss="emit('dismiss')">
      <article class="person-profile">
        <header class="person-profile__header">
          <IconButton :title="$t('common.back')" size="lg" @click="emit('dismiss')">
            <AppIcon size="lg" :icon="ChevronLeft" />
          </IconButton>
          <Avatar :name="displayName" :email="props.person.email" :size="58" />
          <div class="person-profile__identity">
            <h2>{{ displayName }}</h2>
            <p v-if="props.person.email">{{ props.person.email }}</p>
          </div>
        </header>

        <div class="person-profile__facts">
          <span>{{ $t('contacts.meta.conversations', matchingThreads.length) }}</span>
          <span>{{ $t('contacts.profile.messages', messageCount) }}</span>
          <span v-if="accountNames.length">{{ accountNames.join(', ') }}</span>
        </div>

        <ContactSyncNotice v-if="card" :card="card" />

        <div class="person-profile__actions">
          <AppButton v-if="openDraftTarget?.canAddRecipients()" variant="primary" @click="addToDraft">{{ $t('composeDrop.add') }}</AppButton>
          <template v-if="props.person.email">
            <AppButton variant="soft" @click="showAllMail">{{ $t('contacts.profile.allMail') }}</AppButton>
            <AppButton variant="ghost" @click="void copyAddress()">{{ $t('contacts.profile.copyAddress') }}</AppButton>
            <AppButton variant="ghost" @click="settings.togglePinnedContact(props.person.email)">
              {{ pinned ? $t('contacts.profile.unpin') : $t('contacts.profile.pin') }}
            </AppButton>
            <AppButton variant="ghost" :disabled="!vip.known.value" @click="void toggleVip()">
              {{ vip.isVip.value ? $t('contacts.profile.unvip') : $t('contacts.profile.vip') }}
            </AppButton>
            <AppButton variant="danger" @click="void blockPerson()">{{ $t('common.block') }}</AppButton>
          </template>
          <AppButton variant="soft" @click="editing = true">{{ $t('contacts.profile.edit') }}</AppButton>
          <AppButton v-if="contact || card || cardId" variant="danger" :disabled="cardUnavailable" @click="void deletePerson()">
            {{ $t('contacts.profile.delete') }}
          </AppButton>
        </div>

        <dl v-if="details.length" class="person-profile__details">
          <div v-for="row in details" :key="row.key">
            <dt>{{ row.label }}</dt>
            <dd>{{ row.value }}</dd>
          </div>
        </dl>

        <section v-if="props.person.email" class="person-profile__notes">
          <div>
            <h3>{{ $t('contacts.profile.notesHeading') }}</h3>
            <span>{{ $t('contacts.profile.notesHint') }}</span>
          </div>
          <textarea
            v-model="notes"
            rows="4"
            :placeholder="$t('contacts.profile.notesPlaceholder')"
          />
          <div class="person-profile__save-row">
            <span v-if="saveError" role="alert">{{ saveError }}</span>
            <AppButton variant="primary" size="sm" :disabled="saving" @click="void saveNotes()">
              {{ saving ? $t('contacts.profile.savingNote') : $t('contacts.profile.saveNote') }}
            </AppButton>
          </div>
        </section>

        <section v-if="recentThreads.length" class="person-profile__recent">
          <h3>{{ $t('contacts.profile.recentMail') }}</h3>
          <CardButton
            v-for="thread in recentThreads"
            :key="thread.id"
            @click="openThread(thread.id)"
          >
            <span>
              <strong>{{ (thread.normalizedSubject ?? thread.subject) || $t('contacts.profile.noSubject') }}</strong>
              <small>{{ thread.snippet }}</small>
            </span>
            <time :datetime="thread.lastMessageAt">{{ formatListTime(thread.lastMessageAt) }}</time>
          </CardButton>
        </section>
      </article>
    </BottomSheet>
    <ContactEditorDialog
      v-if="editing"
      :card-id="cardId"
      :seed="{ display_name: displayName, emails: props.person.email ? [{ value: props.person.email, kind: null, primary: true }] : [] }"
      @dismiss="editing = false"
    />
  </Teleport>
</template>

<style scoped>
.person-profile {
  width: min(460px, 100vw);
  padding: 8px 18px 30px;
}

.person-profile__header {
  display: grid;
  grid-template-columns: 38px 58px minmax(0, 1fr);
  align-items: center;
  gap: 12px;
  padding: 8px 0 18px;
  border-bottom: 1px solid var(--border-color-muted);
}

.person-profile__identity { min-width: 0; }
.person-profile__identity h2 { margin: 0; color: var(--text-primary); font-size: var(--font-size-xl); }
.person-profile__identity p { margin: 3px 0 0; overflow: hidden; color: var(--text-tertiary); font-size: var(--font-size-sm); text-overflow: ellipsis; white-space: nowrap; }

.person-profile__facts {
  display: flex;
  flex-wrap: wrap;
  gap: 7px;
  padding: 14px 0;
}

.person-profile__facts span {
  padding: 5px 9px;
  border-radius: var(--radius-full);
  background: var(--bg-raised);
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}

.person-profile__actions { display: flex; flex-wrap: wrap; gap: 7px; }

.person-profile__details { margin: var(--space-xs) 0 0; }
.person-profile__details > div { display: grid; grid-template-columns: 110px minmax(0, 1fr); gap: var(--space-md); padding: var(--space-xs) 0; font-size: var(--font-size-sm); }
.person-profile__details dt { color: var(--text-tertiary); }
.person-profile__details dd { margin: 0; overflow-wrap: anywhere; color: var(--text-primary); }

.person-profile__notes,
.person-profile__recent {
  margin-top: 24px;
}

.person-profile__notes > div:first-child {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
}

.person-profile h3 { margin: 0 0 9px; color: var(--text-primary); font-size: var(--font-size-md); }
.person-profile__notes > div:first-child span { color: var(--text-tertiary); font-size: var(--font-size-xs); }

.person-profile textarea {
  box-sizing: border-box;
  width: 100%;
  resize: vertical;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-md);
  padding: 11px 12px;
  background: var(--bg-base);
  color: var(--text-primary);
  font: inherit;
  font-size: var(--font-size-sm);
  line-height: 1.5;
}

.person-profile textarea:focus {
  border-color: var(--accent-primary);
}

.person-profile__save-row { display: flex; align-items: center; justify-content: flex-end; gap: 10px; margin-top: 8px; }
.person-profile__save-row span { margin-right: auto; color: var(--accent-red); font-size: var(--font-size-xs); }

.person-profile__recent { display: grid; gap: 0; }
.person-profile__recent > button {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: 12px;
  width: 100%;
  padding: 12px 0;
  border: 0;
  border-bottom: 1px solid var(--border-color-muted);
  background: transparent;
  color: inherit;
  text-align: left;
}
.person-profile__recent > button > span { min-width: 0; }
.person-profile__recent strong,
.person-profile__recent small { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.person-profile__recent strong { color: var(--text-primary); font-size: var(--font-size-sm); }
.person-profile__recent small,
.person-profile__recent time { margin-top: 3px; color: var(--text-tertiary); font-size: var(--font-size-xs); }

@media (max-width: 767px) {
  .person-profile { width: 100%; }
}
</style>
