import { defineStore, storeToRefs } from 'pinia';
import {
  backendDeleteSmartFolder,
  backendListSmartFolders,
  backendUpsertSmartFolder,
  type BackendSmartFolder,
} from '@/services/backend';
import { useShellSignalsStore } from './shellSignals';
import { createEntityCollection } from './internal/entityCollection';

export const useSmartFoldersStore = defineStore('smartFolders', () => {
  const {
    smartFolderItems,
    smartFoldersLoading,
    smartFoldersLoadFailed,
  } = storeToRefs(useShellSignalsStore());
  const { items, loading, loadFailed, load, upsert, remove } = createEntityCollection({
    items: smartFolderItems,
    loading: smartFoldersLoading,
    loadFailed: smartFoldersLoadFailed,
    errorChannel: 'smartFolders',
    list: () => backendListSmartFolders(),
    save: (input: Parameters<typeof backendUpsertSmartFolder>[0]) => backendUpsertSmartFolder(input),
    delete: (id) => backendDeleteSmartFolder(id),
  });

  /** Undo for a delete: same id and same place in the sidebar order. */
  async function restore(folder: BackendSmartFolder) {
    await upsert({
      id: folder.id,
      name: folder.name,
      icon: folder.icon ?? null,
      query: folder.query,
      sortOrder: folder.sort_order,
    });
  }

  return { items, loading, loadFailed, load, upsert, remove, restore };
});
