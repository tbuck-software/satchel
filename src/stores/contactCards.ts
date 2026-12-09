import { computed, ref, watch } from 'vue';
import { defineStore } from 'pinia';
import {
  backendChooseOpenFile,
  backendChooseSavePath,
  backendCommandsAvailable,
  backendSupportsNativeCommands,
} from '@/services/backend';
// The submodule, not the barrel: the card calls load with the lazy contacts code, not at startup.
import {
  backendCreateContactGroup,
  backendDeleteContactCard,
  backendDeleteContactGroup,
  backendExportContacts,
  backendGetContactCard,
  backendImportContactsVcard,
  backendListContactCards,
  backendListContactDestinations,
  backendListContactGroups,
  backendRenameContactGroup,
  backendResolveContactCardConflict,
  backendRetryContactCard,
  backendSaveContactCard,
  type BackendContactCard,
  type BackendContactDestination,
  type BackendContactGroup,
  type BackendContactImportResult,
  type CardFields,
  type ContactExportFormat,
} from '@/services/backend/contactCards';
import { useAccountsStore } from '@/stores/accounts';
import { useConnectionStore } from '@/stores/connection';
import { useContactsStore } from '@/stores/contacts';

export type { ContactExportFormat };

export function emptyCardFields(): CardFields {
  return {
    display_name: null, given_name: null, family_name: null, organization: null, job_title: null,
    birthday: null, notes: null, emails: [], phones: [], addresses: [], categories: [], groups: [],
  };
}

export const useContactCardsStore = defineStore('contactCards', () => {
  const cards = ref<BackendContactCard[]>([]);
  const destinations = ref<BackendContactDestination[]>([]);
  const groups = ref<BackendContactGroup[]>([]);
  const loaded = ref(false);
  const loading = ref(false);
  const error = ref<unknown>(null);
  /** How a card fetched by id is doing; a profile acts on a card only once it is `ok`. */
  const lookups = ref<Record<string, 'loading' | 'ok' | 'failed'>>({});
  /** Deletes the server has not answered: the card is hidden, so only this remembers it. */
  const deleting = ref<string[]>([]);

  const byId = computed(() => new Map(cards.value.map((card) => [card.id, card])));

  /** A failed read is kept and reported, so the view can offer a retry instead of looking empty. */
  async function load() {
    if (!backendCommandsAvailable()) {
      loaded.value = true;
      return;
    }
    loading.value = true;
    try {
      const [list, accounts, named] = await Promise.all([
        backendListContactCards(), backendListContactDestinations(), backendListContactGroups(),
      ]);
      cards.value = list;
      destinations.value = accounts;
      groups.value = named;
      loaded.value = true;
      error.value = null;
      useConnectionStore().clearBackendError('contactCards');
    } catch (cause) {
      error.value = cause;
      useConnectionStore().reportBackendError('contactCards', cause);
    } finally {
      loading.value = false;
    }
    await settleDeletes();
    scheduleSettle();
  }

  /**
   * One card by id, with its account's destination so the consent action is
   * right on a profile opened cold from a message. A failed lookup is kept and
   * reported with a retry through the connection banner, not hidden.
   */
  async function loadCard(id: string): Promise<BackendContactCard | null> {
    const known = byId.value.get(id);
    if (known && lookups.value[id] !== 'failed') return known;
    if (!backendCommandsAvailable()) return known ?? null;
    lookups.value = { ...lookups.value, [id]: 'loading' };
    try {
      const { card, destination } = await backendGetContactCard(id);
      cards.value = byId.value.has(id)
        ? cards.value.map((item) => (item.id === id ? card : item))
        : [...cards.value, card];
      if (destination) {
        destinations.value = [...destinations.value.filter((item) => item.account_id !== destination.account_id), destination];
      }
      lookups.value = { ...lookups.value, [id]: 'ok' };
      useConnectionStore().clearBackendError('contactCard');
      return card;
    } catch (cause) {
      lookups.value = { ...lookups.value, [id]: 'failed' };
      useConnectionStore().reportBackendError('contactCard', cause);
      return null;
    }
  }

  const connection = useConnectionStore();
  // The banner's Retry runs every failed lookup again.
  watch(() => connection.retryToken, () => {
    for (const [id, state] of Object.entries(lookups.value)) if (state === 'failed') void loadCard(id);
  });

  /** A delete leaves the list at once; ask the card itself until the server has answered. */
  async function settleDeletes() {
    if (!deleting.value.length) return;
    const open: string[] = [];
    for (const id of deleting.value) {
      try {
        const { card } = await backendGetContactCard(id);
        if (card.deleting && card.sync_state === 'pending') open.push(id);
      } catch {
        // Gone: the server deleted it.
      }
    }
    if (open.length !== deleting.value.length) {
      deleting.value = open;
      await reloadAddresses();
    }
  }
  const reloadAddresses = () => useContactsStore().load();

  // The queue settles a write after the fact. Events cover the desktop; a
  // pending card also polls, so a missed event never leaves it pending.
  let settleTimer: ReturnType<typeof setTimeout> | null = null;
  function scheduleSettle() {
    if (settleTimer) clearTimeout(settleTimer);
    settleTimer = null;
    if (!deleting.value.length && !cards.value.some((card) => card.sync_state === 'pending')) return;
    settleTimer = setTimeout(() => { settleTimer = null; void load(); }, 2000);
  }

  /** Group names, for a card opened without the whole list. */
  async function loadGroups() {
    if (!backendCommandsAvailable()) return;
    try {
      groups.value = await backendListContactGroups();
    } catch (cause) {
      useConnectionStore().reportBackendError('contactCards', cause);
    }
  }

  /** A refused change may have re-read the groups, so the list reloads either way. */
  async function changeGroups(change: () => Promise<unknown>) {
    try {
      await change();
    } finally {
      await load();
    }
  }
  const createGroup = (accountId: string, name: string) =>
    changeGroups(() => backendCreateContactGroup(accountId, name));
  /** `baseEtag` is the group as it was when the user began to rename it. */
  const renameGroup = (group: BackendContactGroup, name: string, baseEtag: string | null) =>
    changeGroups(() => backendRenameContactGroup(group.account_id, group.resource_name, name, baseEtag));
  const deleteGroup = (group: BackendContactGroup) =>
    changeGroups(() => backendDeleteContactGroup(group.account_id, group.resource_name));

  async function refreshDestinations() {
    if (backendCommandsAvailable()) destinations.value = await backendListContactDestinations();
  }

  /** The address table follows every card change, so both lists reload. */
  async function reload() {
    await Promise.all([load(), useContactsStore().load()]);
  }

  async function save(input: Parameters<typeof backendSaveContactCard>[0]) {
    const saved = await backendSaveContactCard(input);
    await reload();
    return saved;
  }

  async function remove(id: string) {
    await backendDeleteContactCard(id);
    if (cards.value.some((card) => card.id === id && card.account_id)) deleting.value = [...deleting.value, id];
    await reload();
  }

  /** `revision` is the card as the user saw it; a card that moved on is not settled blind. */
  async function resolveConflict(id: string, keepLocal: boolean, revision?: number) {
    const resolved = await backendResolveContactCardConflict(id, keepLocal, revision);
    await reload();
    return resolved;
  }

  async function retry(id: string) {
    const retried = await backendRetryContactCard(id);
    await reload();
    return retried;
  }

  /** Ask for the write grant of one account, then re-read what may be written. */
  async function allowWriting(accountId: string) {
    await useAccountsStore().startReauth(accountId, 'contacts_write');
    await refreshDestinations();
  }

  /** The backend opens the dialog and grants the read; null when cancelled. */
  async function importFile(
    accountId: string | null,
    filter: { filterName: string },
  ): Promise<BackendContactImportResult | null> {
    const path = await backendChooseOpenFile({ ...filter, extensions: ['vcf', 'vcard'] });
    if (!path) return null;
    const result = await backendImportContactsVcard(path, accountId);
    await reload();
    return result;
  }

  /** The backend opens the dialog and grants the write; null when cancelled. */
  async function exportFile(
    format: ContactExportFormat,
    filterName: string,
    includeCorrespondents = false,
  ): Promise<{ count: number } | null> {
    const csv = format === 'csv';
    const path = await backendChooseSavePath({
      suggestedName: csv ? 'contacts.csv' : 'contacts.vcf',
      filterName,
      extensions: csv ? ['csv'] : ['vcf'],
    });
    return path ? backendExportContacts(path, format, includeCorrespondents) : null;
  }

  // The queue settles a write after the fact, so a card's state can change
  // while the list is open.
  let unlisten: (() => void) | null = null;
  let generation = 0;
  async function start() {
    if (unlisten || !backendSupportsNativeCommands()) return;
    const session = ++generation;
    try {
      const mod = await import('@tauri-apps/api/event');
      const release = await mod.listen('contacts:changed', () => { void reload(); });
      if (session !== generation || unlisten) release();
      else unlisten = release;
    } catch (err) {
      console.warn('contact listener setup failed', err);
    }
  }
  function stop() {
    generation += 1;
    if (settleTimer) clearTimeout(settleTimer);
    settleTimer = null;
    unlisten?.();
    unlisten = null;
  }

  return {
    cards, destinations, groups, loaded, loading, error, byId, lookups, deleting,
    loadGroups, createGroup, renameGroup, deleteGroup,
    load, loadCard, reload, refreshDestinations, save, remove, resolveConflict, retry, allowWriting,
    importFile, exportFile, start, stop,
  };
});
