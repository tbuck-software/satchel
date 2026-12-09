// @vitest-environment jsdom
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const backend = vi.hoisted(() => ({
  backendChooseOpenFile: vi.fn(),
  backendChooseSavePath: vi.fn(),
  backendCreateContactGroup: vi.fn(),
  backendDeleteContactGroup: vi.fn(),
  backendListContactGroups: vi.fn(),
  backendRenameContactGroup: vi.fn(),
  backendCommandsAvailable: vi.fn(() => true),
  backendSupportsNativeCommands: vi.fn(() => false),
  backendDeleteContactCard: vi.fn(),
  backendExportContacts: vi.fn(),
  backendGetContactCard: vi.fn(),
  backendImportContactsVcard: vi.fn(),
  backendListContactCards: vi.fn(),
  backendListContactDestinations: vi.fn(),
  backendResolveContactCardConflict: vi.fn(),
  backendRetryContactCard: vi.fn(),
  backendSaveContactCard: vi.fn(),
}));
vi.mock('@/services/backend', () => backend);
vi.mock('@/services/backend/contactCards', () => backend);
const contactsLoad = vi.hoisted(() => vi.fn());
vi.mock('@/stores/contacts', () => ({ useContactsStore: () => ({ load: contactsLoad }) }));
const connection = vi.hoisted(() => ({
  reportBackendError: vi.fn(),
  clearBackendError: vi.fn(),
  live: null as null | { retryToken: number },
}));
// Reactive, so the banner's Retry (a bumped token) reaches the store's watcher.
vi.mock('@/stores/connection', async () => {
  const { reactive } = await import('vue');
  return {
    useConnectionStore: () => (connection.live ??= reactive({
      retryToken: 0,
      reportBackendError: connection.reportBackendError,
      clearBackendError: connection.clearBackendError,
    })),
  };
});
vi.mock('@/stores/accounts', () => ({ useAccountsStore: () => ({ startReauth: vi.fn() }) }));
import { emptyCardFields, useContactCardsStore } from './contactCards';

beforeEach(() => {
  setActivePinia(createPinia());
  vi.clearAllMocks();
  backend.backendListContactCards.mockResolvedValue([]);
  backend.backendListContactDestinations.mockResolvedValue([]);
  backend.backendListContactGroups.mockResolvedValue([]);
});

describe('contact cards store', () => {
  it('keeps a failed read, reports it through the connection store and clears it on success', async () => {
    backend.backendListContactCards.mockRejectedValueOnce(new Error('backend.errors.contactPersistenceFailed'));
    const store = useContactCardsStore();
    await store.load();
    expect(store.error).toBeInstanceOf(Error);
    expect(store.loaded).toBe(false);
    expect(connection.reportBackendError).toHaveBeenCalledWith('contactCards', expect.any(Error));
    await store.load();
    expect(store.error).toBeNull();
    expect(connection.clearBackendError).toHaveBeenCalledWith('contactCards');
  });

  it('loads one card by id, with its destination, when the list has not been read', async () => {
    const destination = { account_id: 'g1', email: 'me@example.test', provider: 'google', can_write: false };
    backend.backendGetContactCard.mockResolvedValue({ card: { id: 'card-5', provider: 'google' }, destination });
    const store = useContactCardsStore();
    expect((await store.loadCard('card-5'))?.id).toBe('card-5');
    expect(store.byId.get('card-5')).toBeDefined();
    expect(store.destinations).toEqual([destination]);
    expect(store.lookups['card-5']).toBe('ok');
    await store.loadCard('card-5');
    expect(backend.backendGetContactCard).toHaveBeenCalledOnce();
  });

  it('reports a failed lookup through the connection store and runs it again on retry', async () => {
    backend.backendGetContactCard.mockRejectedValueOnce(new Error('backend.errors.contactPersistenceFailed'));
    const store = useContactCardsStore();
    expect(await store.loadCard('gone')).toBeNull();
    expect(store.lookups.gone).toBe('failed');
    expect(connection.reportBackendError).toHaveBeenCalledWith('contactCard', expect.any(Error));
    backend.backendGetContactCard.mockResolvedValue({ card: { id: 'gone', provider: 'local' }, destination: null });
    connection.live!.retryToken += 1;
    await vi.waitFor(() => expect(store.lookups.gone).toBe('ok'));
    expect(connection.clearBackendError).toHaveBeenCalledWith('contactCard');
  });

  it('keeps polling for a hidden delete until the server has answered, then reloads the addresses', async () => {
    vi.useFakeTimers();
    try {
      const store = useContactCardsStore();
      store.cards = [{ id: 'c1', account_id: 'g1', sync_state: 'synced' } as never];
      backend.backendDeleteContactCard.mockResolvedValue(undefined);
      backend.backendListContactCards.mockResolvedValue([]);
      backend.backendGetContactCard
        .mockResolvedValueOnce({ card: { id: 'c1', deleting: true, sync_state: 'pending' }, destination: null })
        .mockRejectedValue(new Error('backend.errors.contactNotFound'));
      await store.remove('c1');
      expect(store.deleting).toEqual(['c1']);
      await vi.advanceTimersByTimeAsync(2100);
      expect(store.deleting).toEqual([]);
      expect(contactsLoad).toHaveBeenCalled();
      const reads = backend.backendListContactCards.mock.calls.length;
      await vi.advanceTimersByTimeAsync(10_000);
      expect(backend.backendListContactCards.mock.calls.length).toBe(reads);
    } finally {
      vi.useRealTimers();
    }
  });

  it('sends the groups the user changed and the revision the editor opened on', async () => {
    backend.backendSaveContactCard.mockResolvedValue({ id: 'c1' });
    await useContactCardsStore().save({ id: 'c1', fields: emptyCardFields(), changed: ['notes'], baseRevision: 4 });
    expect(backend.backendSaveContactCard).toHaveBeenCalledWith(
      expect.objectContaining({ changed: ['notes'], baseRevision: 4 }),
    );
  });

  it('settles a conflict against the revision that was shown', async () => {
    backend.backendResolveContactCardConflict.mockResolvedValue({ id: 'c1' });
    await useContactCardsStore().resolveConflict('c1', true, 7);
    expect(backend.backendResolveContactCardConflict).toHaveBeenCalledWith('c1', true, 7);
  });

  it('reads again by itself while a card is pending, so a missed event does not strand it', async () => {
    vi.useFakeTimers();
    try {
      backend.backendListContactCards
        .mockResolvedValueOnce([{ id: 'c1', sync_state: 'pending' }])
        .mockResolvedValue([{ id: 'c1', sync_state: 'synced' }]);
      const store = useContactCardsStore();
      await store.load();
      expect(store.cards[0]!.sync_state).toBe('pending');
      await vi.advanceTimersByTimeAsync(2100);
      expect(store.cards[0]!.sync_state).toBe('synced');
      await vi.advanceTimersByTimeAsync(10_000);
      expect(backend.backendListContactCards).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('reloads cards and the address table after a save', async () => {
    backend.backendSaveContactCard.mockResolvedValue({ id: 'c1' });
    const store = useContactCardsStore();
    await store.save({ fields: emptyCardFields() });
    expect(backend.backendListContactCards).toHaveBeenCalled();
    expect(contactsLoad).toHaveBeenCalled();
  });

  it('does not read a file when the import dialog is cancelled', async () => {
    backend.backendChooseOpenFile.mockResolvedValue(null);
    const store = useContactCardsStore();
    expect(await store.importFile(null, { filterName: 'vCard' })).toBeNull();
    expect(backend.backendImportContactsVcard).not.toHaveBeenCalled();
  });

  it('imports the granted path and exports in the chosen format', async () => {
    backend.backendChooseOpenFile.mockResolvedValue('/tmp/a.vcf');
    backend.backendImportContactsVcard.mockResolvedValue({ imported: 2, skipped: 0, failed: 0, oversized: 0, truncated: false });
    backend.backendChooseSavePath.mockResolvedValue('/tmp/out.csv');
    backend.backendExportContacts.mockResolvedValue({ count: 2 });
    const store = useContactCardsStore();
    expect(await store.importFile('a1', { filterName: 'vCard' })).toMatchObject({ imported: 2 });
    expect(backend.backendImportContactsVcard).toHaveBeenCalledWith('/tmp/a.vcf', 'a1');
    await store.exportFile('csv', 'CSV');
    expect(backend.backendChooseSavePath).toHaveBeenCalledWith(expect.objectContaining({ extensions: ['csv'] }));
    expect(backend.backendExportContacts).toHaveBeenCalledWith('/tmp/out.csv', 'csv', false);
  });
});
