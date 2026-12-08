<script setup lang="ts">
import ContactEditorDialog from '@/components/contacts/ContactEditorDialog.vue';
import ContactTransferDialog from '@/components/contacts/ContactTransferDialog.vue';
import ListRowButton from '@/components/ui/ListRowButton.vue';
import SectionHeading from '@/components/ui/SectionHeading.vue';
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue';
import { ArrowDownUp, Pin, Settings, UserPlus, Users } from 'lucide';
import { useRoute, useRouter } from 'vue-router';
import Avatar from '@/components/common/Avatar.vue';
import ErrorState from '@/components/ui/ErrorState.vue';
import PaneHeader from '@/components/ui/PaneHeader.vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import IconButton from '@/components/ui/IconButton.vue';
import SearchInput from '@/components/ui/SearchInput.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import { useUiStore } from '@/stores/ui';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import {
  resolveContactsSection,
  type ContactsSection,
} from '@/components/contacts/contactNavigation';
import { useContactsStore } from '@/stores/contacts';
import { useContactCardsStore } from '@/stores/contactCards';
import { useSettingsStore } from '@/stores/settings';
import { useThreadsStore } from '@/stores/threads';
import { useI18n } from 'vue-i18n';
import { useConfirm } from '@/composables/useConfirm';
import { useToast } from '@/composables/useToast';
import PersonProfileSheet from '@/components/contacts/PersonProfileSheet.vue';
import type { Participant } from '@/types/mail';
import { usePageListKeys } from '@/composables/usePageListKeys';
import { transportErrorLabel } from '@/utils/transportLabels';
import { startContactDrag } from '@/utils/contactDrag';
import { contactFallbackName, contactLabel, isContactEmail } from '@/utils/contactIdentity';

interface ContactRow {
  email: string;
  name: string;
  context: string;
  meta: string;
  pinned: boolean;
  /** Other addresses, phones and the company, so search finds the person by them. */
  searchText: string;
  syncState: string | null;
}

const route = useRoute();
const router = useRouter();
const { locale, t } = useI18n();
const threads = useThreadsStore();
const addressBook = useContactsStore();
const cards = useContactCardsStore();
const settings = useSettingsStore();
const ui = useUiStore();
const toast = useToast();
const { ask } = useConfirm();
const addingContact = ref(false);
const transferring = ref(false);
const search = ref('');

onMounted(() => {
  if (!addressBook.loaded) void addressBook.load();
  void cards.load().catch((error) => console.warn('contact cards failed to load', error));
  void cards.start();
});
onBeforeUnmount(() => cards.stop());

/** Every address of a card points at its primary one, so a person is one row. */
const canonicalEmail = computed(() => {
  const map = new Map<string, string>();
  for (const card of cards.cards) {
    const primary = (card.fields.emails.find((item) => item.primary) ?? card.fields.emails[0])?.value.trim().toLowerCase();
    if (!primary) continue;
    for (const item of card.fields.emails) map.set(item.value.trim().toLowerCase(), primary);
  }
  return map;
});
const canonical = (email: string) => canonicalEmail.value.get(email) ?? email;
const cardByEmail = computed(() => {
  const map = new Map<string, (typeof cards.cards)[number]>();
  for (const card of cards.cards) {
    for (const item of card.fields.emails) map.set(item.value.trim().toLowerCase(), card);
  }
  return map;
});
function cardSearchText(email: string): string {
  const fields = cardByEmail.value.get(email)?.fields;
  if (!fields) return '';
  return [
    ...fields.emails.map((item) => item.value),
    ...fields.phones.map((item) => item.value),
    fields.organization, fields.job_title,
  ].filter(Boolean).join(' ');
}

const activeSection = computed(() => resolveContactsSection(route.query.section));
const frequentContacts = computed(() => threads.allContactSummaries);

const rowsByEmail = computed(() => {
  const rows = new Map<string, ContactRow>();

  for (const contact of addressBook.contacts) {
    const email = contact.email.trim().toLowerCase();
    if (!isContactEmail(email) || canonical(email) !== email) continue;
    const card = cardByEmail.value.get(email);
    rows.set(email, {
      email,
      name: contactLabel(card?.fields.display_name ?? contact.display_name, email),
      context: contact.notes?.trim() || '',
      meta: t('contacts.meta.addressBook'),
      pinned: settings.pinnedContacts.includes(email),
      searchText: cardSearchText(email),
      syncState: card && card.sync_state !== 'synced' && card.sync_state !== 'local' ? card.sync_state : null,
    });
  }

  for (const contact of frequentContacts.value) {
    const email = canonical(contact.email.trim().toLowerCase());
    if (!isContactEmail(email)) continue;
    const previous = rows.get(email);
    rows.set(email, {
      searchText: previous?.searchText ?? '',
      syncState: previous?.syncState ?? null,
      email,
      name: previous?.name && previous.name !== contactFallbackName(email)
        ? previous.name
        : contactLabel(contact.name, email),
      context: previous?.context || contact.previewText,
      meta: t('contacts.meta.conversations', contact.threadCount),
      pinned: settings.pinnedContacts.includes(email),
    });
  }

  for (const pinnedEmail of settings.pinnedContacts) {
    const email = pinnedEmail.trim().toLowerCase();
    if (!isContactEmail(email) || rows.has(email)) continue;
    rows.set(email, {
      email,
      name: contactFallbackName(email),
      context: '',
      meta: t('contacts.meta.pinned'),
      pinned: true,
      searchText: '',
      syncState: null,
    });
  }

  return rows;
});

function rowsInOrder(emails: string[]): ContactRow[] {
  const seen = new Set<string>();
  return emails.flatMap((email) => {
    const normalized = canonical(email.trim().toLowerCase());
    if (!normalized || seen.has(normalized)) return [];
    seen.add(normalized);
    const row = rowsByEmail.value.get(normalized);
    return row ? [row] : [];
  });
}

const visibleContacts = computed(() => {
  if (activeSection.value === 'address-book') {
    return rowsInOrder(addressBook.contacts.map((contact) => contact.email));
  }
  if (activeSection.value === 'frequent') {
    return rowsInOrder(frequentContacts.value.map((contact) => contact.email));
  }
  if (activeSection.value === 'pinned') {
    return rowsInOrder(settings.pinnedContacts);
  }
  return [...rowsByEmail.value.values()].sort((left, right) =>
    left.name.localeCompare(right.name, locale.value, { sensitivity: 'base' }),
  );
});

// "All" mixes the address book and correspondents; the source only says
// something when the list holds more than one kind. Thirty identical
// "Address book" tags were a column of noise.
const showSource = computed(() =>
  activeSection.value === 'all' && new Set(visibleContacts.value.map((contact) => contact.meta)).size > 1);

const contactGroups = computed(() => {
  const query = search.value.trim().toLocaleLowerCase(locale.value);
  const contacts = visibleContacts.value
    .filter((contact) => [contact.name, contact.email, contact.context, contact.searchText]
      .some((value) => value.toLocaleLowerCase(locale.value).includes(query)))
    .sort((left, right) => left.name.localeCompare(right.name, locale.value, { sensitivity: 'base' }));
  const groups = new Map<string, ContactRow[]>();
  for (const contact of contacts) {
    const initial = [...contact.name.normalize('NFD').replace(/\p{M}/gu, '')][0]?.toLocaleUpperCase(locale.value) ?? '';
    const label = /\p{L}/u.test(initial) ? initial : t('contacts.otherInitial');
    const group = groups.get(label) ?? [];
    group.push(contact);
    groups.set(label, group);
  }
  return [...groups].map(([label, contacts]) => ({ label, contacts }));
});
const filteredCount = computed(() => contactGroups.value.reduce((total, group) => total + group.contacts.length, 0));

const sectionCopy = computed<Record<ContactsSection, { title: string; subtitle: string; empty: string }>>(() => ({
  all: {
    title: t('contacts.sections.all.title'),
    subtitle: t('contacts.sections.all.subtitle'),
    empty: t('contacts.sections.all.empty'),
  },
  'address-book': {
    title: t('contacts.sections.addressBook.title'),
    subtitle: t('contacts.sections.addressBook.subtitle'),
    empty: t('contacts.sections.addressBook.empty'),
  },
  frequent: {
    title: t('contacts.sections.frequent.title'),
    subtitle: t('contacts.sections.frequent.subtitle'),
    empty: t('contacts.sections.frequent.empty'),
  },
  pinned: {
    title: t('contacts.sections.pinned.title'),
    subtitle: t('contacts.sections.pinned.subtitle'),
    empty: t('contacts.sections.pinned.empty'),
  },
}));

const currentCopy = computed(() => sectionCopy.value[activeSection.value]);

function openContact(email: string) {
  threads.openContact(email);
  void router.push({ name: 'inbox' });
}

/** Same confirmation and wording as the profile sheet; only a stored contact can go. */
async function deleteContact(email: string) {
  if (!addressBook.byEmail.has(email.trim().toLowerCase())) return;
  const confirmed = await ask({
    title: t('contacts.profile.deleteTitle'),
    body: t('contacts.profile.deleteConfirm', { email }),
    confirmLabel: t('common.delete'),
    tone: 'danger',
  });
  if (!confirmed) return;
  try {
    await addressBook.remove(email);
  } catch (error) {
    toast.error(t('contacts.profile.deleteFailed', { error: transportErrorLabel(error) }));
  }
}

function syncTag(state: string): string {
  if (state === 'conflict') return t('contacts.sync.tagConflict');
  if (state === 'failed') return t('contacts.sync.tagFailed');
  return t('contacts.sync.tagPending');
}

const scrollRef = ref<HTMLElement | null>(null);
const profilePerson = ref<Participant | null>(null);
/** Enter opens the person's profile, whose actions include the inbox filter a click goes to. */
let profileOpener: HTMLElement | null = null;
function openProfile(email: string) {
  const contact = contactGroups.value.flatMap((group) => group.contacts).find((item) => item.email === email);
  profileOpener = document.activeElement as HTMLElement | null;
  profilePerson.value = { name: contact?.name ?? '', email };
  // The sheet does not trap focus; without this the next key still lands on the row behind it.
  void nextTick(() => document.querySelector<HTMLElement>('.person-profile button')?.focus());
}
function closeProfile() {
  profilePerson.value = null;
  const opener = profileOpener;
  profileOpener = null;
  if (opener?.isConnected) opener.focus({ preventScroll: true });
}
usePageListKeys({ container: scrollRef, open: openProfile, remove: (email) => void deleteContact(email) });
</script>

<template>
  <section class="contacts-view">
    <PaneHeader
      class="contact-header"
      :title="currentCopy.title"
      :subtitle="ui.isMobile ? undefined : currentCopy.subtitle"
      :count="filteredCount"
    >
      <template #actions>
        <!-- On the phone both header actions are bare icons of the same size;
             an outlined pill beside a bare + read as two kinds of control. -->
        <IconButton
          v-if="ui.isMobile"
          :title="t('contacts.addressBookSettings')"
          :aria-label="t('contacts.addressBookSettings')"
          @click="ui.openSettings('contacts')"
        >
          <AppIcon :icon="Settings" />
        </IconButton>
        <AppButton v-else variant="secondary" size="sm" :aria-label="t('contacts.addressBookSettings')" @click="ui.openSettings('contacts')">
          <template #icon><AppIcon :icon="Settings" /></template>
          <span class="contact-settings-label">{{ t('contacts.addressBookSettings') }}</span>
        </AppButton>
        <AppButton variant="secondary" size="sm" @click="transferring = true">
          <template #icon><AppIcon :icon="ArrowDownUp" /></template>
          <span class="contact-settings-label">{{ t('contacts.transfer.open') }}</span>
        </AppButton>
        <!-- On the phone a + in the app bar, as in iOS Contacts; the pill
             crowded the title row. -->
        <IconButton
          v-if="ui.isMobile"
          tone="accent"
          :title="t('contacts.add.title')"
          :aria-label="t('contacts.add.title')"
          @click="addingContact = true"
        >
          <AppIcon :icon="UserPlus" />
        </IconButton>
        <AppButton v-else variant="primary" size="sm" @click="addingContact = true">
          <template #icon><AppIcon :icon="UserPlus" /></template>
          {{ t('contacts.add.title') }}
        </AppButton>
      </template>
    </PaneHeader>

    <div class="contact-search">
      <SearchInput id="contact-search" v-model="search" :label="t('contacts.search')" :placeholder="t('contacts.search')" />
    </div>
    <div ref="scrollRef" class="contacts-view__scroll">
      <div v-if="filteredCount" class="contact-list">
        <section v-for="group in contactGroups" :key="group.label" class="contact-group" :aria-label="group.label">
          <SectionHeading :label="group.label" />
          <ListRowButton
            v-for="contact in group.contacts"
            class="contact-row"
            :key="contact.email"
            :data-page-row="contact.email"
            :title="[contact.name, contact.email, contact.context].filter(Boolean).join('\n')"
            :draggable="!ui.isMobile"
            @dragstart="startContactDrag($event, [{ email: contact.email, name: contact.name }])"
            @click="openContact(contact.email)"
          >
            <Avatar :name="contact.name" :email="contact.email" :size="36" />
            <span class="copy">
              <strong>{{ contact.name }}</strong>
              <span class="contact-email">{{ contact.email }}</span>
            </span>
            <span v-if="contact.pinned || showSource || contact.syncState" class="row-meta">
              <span v-if="contact.syncState" class="source-tag source-tag--state">{{ syncTag(contact.syncState) }}</span>
              <span v-if="contact.pinned" :aria-label="t('nav.contactPinned')">
                <AppIcon size="sm" :icon="Pin" />
              </span>
              <span v-if="showSource" class="source-tag">{{ contact.meta }}</span>
            </span>
          </ListRowButton>
        </section>
      </div>
      <!-- A failed query leaves the list empty. Without this branch the empty
           state claims the address book was never imported. -->
      <ErrorState
        v-else-if="addressBook.error"
        :title="$t('contacts.loadFailed')"
        :detail="backendErrorLabel(addressBook.error)"
        :busy="addressBook.loading"
        @retry="addressBook.load()"
      />
      <EmptyState
        v-else-if="search.trim() && !addressBook.loading"
        :title="t('contacts.noMatches')"
        :description="t('contacts.noMatchesDescription')"
      />
      <EmptyState
        v-else-if="!addressBook.loading"
        :title="currentCopy.empty"
        :description="activeSection === 'pinned' ? t('contacts.emptyPinnedDescription') : t('contacts.emptyDescription')"
        :action-label="['pinned', 'frequent'].includes(activeSection) ? undefined : t('contacts.connectAddressBook')"
        @action="ui.openSettings('contacts')"
      >
        <template #icon>
          <AppIcon size="lg" :icon="Users" />
        </template>
      </EmptyState>
    </div>
    <ContactEditorDialog v-if="addingContact" @dismiss="addingContact = false" />
    <ContactTransferDialog v-if="transferring" @dismiss="transferring = false" />
    <PersonProfileSheet
      v-if="profilePerson"
      open
      :person="profilePerson"
      @dismiss="closeProfile"
      @navigate="profilePerson = null"
    />
  </section>
</template>

<style scoped>
.contacts-view {
  display: grid;
  grid-template-rows: auto auto minmax(0, 1fr);
  grid-template-columns: minmax(0, 1fr);
  height: 100%;
  min-width: 0;
  min-height: 0;
  color: var(--text-primary);
  background: var(--bg-list);
}

.contact-header {
  max-width: calc(var(--directory-content-max) + 2 * var(--space-lg));
}

.contact-search {
  max-width: var(--directory-content-max);
  margin: 0 var(--space-lg) var(--space-md);
}

.contacts-view__scroll {
  min-height: 0;
  overflow-y: auto;
  border-top: 1px solid var(--border-color-muted);
  padding: var(--space-sm) var(--space-lg) var(--space-2xl);
}

.contact-list {
  max-width: var(--directory-content-max);
}

.contact-group + .contact-group {
  margin-top: var(--space-md);
}

.contact-group > :deep(.section-heading) {
  padding-inline: var(--space-md);
}

.contact-group .contact-row {
  display: grid;
  grid-template-columns: var(--list-avatar-size) minmax(0, 1fr) auto;
  align-items: center;
  gap: var(--space-md);
  padding: var(--space-2-5) var(--space-md);
  border-bottom: 1px solid var(--border-color-muted);
  border-radius: 0;
}

.copy {
  display: grid;
  min-width: 0;
  gap: var(--space-2xs);
}

.copy strong,
.copy span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.copy > span {
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
  font-weight: var(--weight-regular);
}

.copy strong {
  font-size: var(--font-size-md);
  font-weight: var(--weight-medium);
}

.row-meta {
  display: inline-flex;
  align-items: center;
  justify-content: flex-end;
  gap: var(--space-1-5);
  max-width: var(--directory-provenance-max);
  margin-left: var(--space-xs);
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
  font-weight: var(--weight-regular);
  text-align: right;
}

.source-tag {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.row-meta :deep(svg) {
  color: var(--accent-amber);
}
</style>
