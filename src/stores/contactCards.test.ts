// @vitest-environment jsdom
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const backend = vi.hoisted(() => ({
  backendChooseOpenFile: vi.fn(),
  backendChooseSavePath: vi.fn(),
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
const connection = vi.hoisted(() => ({ reportBackendError: vi.fn(), clearBackendError: vi.fn() }));
vi.mock('@/stores/connection', () => ({ useConnectionStore: () => connection }));
vi.mock('@/stores/accounts', () => ({ useAccountsStore: () => ({ startReauth: vi.fn() }) }));
import { emptyCardFields, useContactCardsStore } from './contactCards';

beforeEach(() => {
  setActivePinia(createPinia());
  vi.clearAllMocks();
  backend.backendListContactCards.mockResolvedValue([]);
  backend.backendListContactDestinations.mockResolvedValue([]);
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

  it('loads one card by id when the list has not been read', async () => {
    backend.backendGetContactCard.mockResolvedValue({ id: 'card-5', provider: 'google' });
    const store = useContactCardsStore();
    expect((await store.loadCard('card-5'))?.id).toBe('card-5');
    expect(store.byId.get('card-5')).toBeDefined();
    await store.loadCard('card-5');
    expect(backend.backendGetContactCard).toHaveBeenCalledOnce();
  });

  it('answers null for a card that cannot be read instead of throwing', async () => {
    backend.backendGetContactCard.mockRejectedValue(new Error('backend.errors.contactNotFound'));
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    expect(await useContactCardsStore().loadCard('gone')).toBeNull();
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
    expect(backend.backendExportContacts).toHaveBeenCalledWith('/tmp/out.csv', 'csv');
  });
});
