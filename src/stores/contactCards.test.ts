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
  backendImportContactsVcard: vi.fn(),
  backendListContactCards: vi.fn(),
  backendListContactDestinations: vi.fn(),
  backendResolveContactCardConflict: vi.fn(),
  backendRetryContactCard: vi.fn(),
  backendSaveContactCard: vi.fn(),
}));
vi.mock('@/services/backend', () => backend);
const contactsLoad = vi.hoisted(() => vi.fn());
vi.mock('@/stores/contacts', () => ({ useContactsStore: () => ({ load: contactsLoad }) }));
vi.mock('@/stores/accounts', () => ({ useAccountsStore: () => ({ startReauth: vi.fn() }) }));
import { emptyCardFields, useContactCardsStore } from './contactCards';

beforeEach(() => {
  setActivePinia(createPinia());
  vi.clearAllMocks();
  backend.backendListContactCards.mockResolvedValue([]);
  backend.backendListContactDestinations.mockResolvedValue([]);
});

describe('contact cards store', () => {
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
    backend.backendImportContactsVcard.mockResolvedValue({ imported: 2, skipped: 0, failed: 0 });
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
