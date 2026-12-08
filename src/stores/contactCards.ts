import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import {
  backendChooseOpenFile,
  backendChooseSavePath,
  backendCommandsAvailable,
  backendDeleteContactCard,
  backendExportContacts,
  backendImportContactsVcard,
  backendListContactCards,
  backendListContactDestinations,
  backendResolveContactCardConflict,
  backendRetryContactCard,
  backendSaveContactCard,
  backendSupportsNativeCommands,
  type BackendContactCard,
  type BackendContactDestination,
  type BackendContactImportResult,
  type CardFields,
  type ContactExportFormat,
} from '@/services/backend';
import { useAccountsStore } from '@/stores/accounts';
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

  const byId = computed(() => new Map(cards.value.map((card) => [card.id, card])));

  async function load() {
    if (!backendCommandsAvailable()) {
      loaded.value = true;
      return;
    }
    const [list, accounts] = await Promise.all([backendListContactCards(), backendListContactDestinations()]);
    cards.value = list;
    destinations.value = accounts;
    loaded.value = true;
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
    unlisten?.();
    unlisten = null;
  }

  return {
    cards, destinations, loaded, byId,
    load, reload, refreshDestinations, save, remove, resolveConflict, retry, allowWriting,
    importFile, exportFile, start, stop,
  };
});
