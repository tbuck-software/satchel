import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import {
  backendChooseOpenFile,
  backendChooseSavePath,
  backendCommandsAvailable,
  backendSupportsNativeCommands,
} from '@/services/backend';
// The submodule, not the barrel: the card calls load with the lazy contacts code, not at startup.
import {
  backendDeleteContactCard,
  backendExportContacts,
  backendGetContactCard,
  backendImportContactsVcard,
  backendListContactCards,
  backendListContactDestinations,
  backendResolveContactCardConflict,
  backendRetryContactCard,
  backendSaveContactCard,
  type BackendContactCard,
  type BackendContactDestination,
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
    birthday: null, notes: null, emails: [], phones: [], addresses: [], categories: [],
  };
}

export const useContactCardsStore = defineStore('contactCards', () => {
  const cards = ref<BackendContactCard[]>([]);
  const destinations = ref<BackendContactDestination[]>([]);
  const loaded = ref(false);
  const loading = ref(false);
  const error = ref<unknown>(null);

  const byId = computed(() => new Map(cards.value.map((card) => [card.id, card])));

  /** A failed read is kept and reported, so the view can offer a retry instead of looking empty. */
  async function load() {
    if (!backendCommandsAvailable()) {
      loaded.value = true;
      return;
    }
    loading.value = true;
    try {
      const [list, accounts] = await Promise.all([backendListContactCards(), backendListContactDestinations()]);
      cards.value = list;
      destinations.value = accounts;
      loaded.value = true;
      error.value = null;
      useConnectionStore().clearBackendError('contactCards');
    } catch (cause) {
      error.value = cause;
      useConnectionStore().reportBackendError('contactCards', cause);
    } finally {
      loading.value = false;
    }
    scheduleSettle();
  }

  /** One card by id; the list may not be loaded when a profile opens from a message. */
  async function loadCard(id: string): Promise<BackendContactCard | null> {
    const known = byId.value.get(id);
    if (known || !backendCommandsAvailable()) return known ?? null;
    try {
      const card = await backendGetContactCard(id);
      if (!byId.value.has(id)) cards.value = [...cards.value, card];
      return card;
    } catch (cause) {
      console.warn('contact card failed to load', cause);
      return null;
    }
  }

  // The queue settles a write after the fact. Events cover the desktop; a
  // pending card also polls, so a missed event never leaves it pending.
  let settleTimer: ReturnType<typeof setTimeout> | null = null;
  function scheduleSettle() {
    if (settleTimer) clearTimeout(settleTimer);
    settleTimer = null;
    if (!cards.value.some((card) => card.sync_state === 'pending')) return;
    settleTimer = setTimeout(() => { settleTimer = null; void load(); }, 2000);
  }

  async function refreshDestinations() {
    if (backendCommandsAvailable()) destinations.value = await backendListContactDestinations();
  }

  /** The address table follows every card change, so both lists reload. */
  async function reload() {
    await Promise.all([load(), useContactsStore().load()]);
  }

  async function save(input: { id?: string | null; accountId?: string | null; fields: CardFields }) {
    const saved = await backendSaveContactCard(input);
    await reload();
    return saved;
  }

  async function remove(id: string) {
    await backendDeleteContactCard(id);
    await reload();
  }

  async function resolveConflict(id: string, keepLocal: boolean) {
    const resolved = await backendResolveContactCardConflict(id, keepLocal);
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
  ): Promise<{ count: number } | null> {
    const csv = format === 'csv';
    const path = await backendChooseSavePath({
      suggestedName: csv ? 'contacts.csv' : 'contacts.vcf',
      filterName,
      extensions: csv ? ['csv'] : ['vcf'],
    });
    return path ? backendExportContacts(path, format) : null;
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
    cards, destinations, loaded, loading, error, byId,
    load, loadCard, reload, refreshDestinations, save, remove, resolveConflict, retry, allowWriting,
    importFile, exportFile, start, stop,
  };
});
