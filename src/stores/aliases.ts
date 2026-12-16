import { defineStore } from 'pinia';
import { computed } from 'vue';
import {
  backendDeleteAlias,
  backendListAliases,
  backendUpsertAlias,
  type BackendAlias,
} from '@/services/backend';
import { createEntityCollection } from './internal/entityCollection';

export const useAliasesStore = defineStore('aliases', () => {
  const { items, loading, loadFailed, load, upsert, remove } = createEntityCollection({
    list: () => backendListAliases(),
    save: (input: Parameters<typeof backendUpsertAlias>[0]) => backendUpsertAlias(input),
    delete: (id) => backendDeleteAlias(id),
  });

  const byAccount = computed(() => {
    const map = new Map<string, BackendAlias[]>();
    for (const a of items.value) {
      const list = map.get(a.account_id) ?? [];
      list.push(a);
      map.set(a.account_id, list);
    }
    return map;
  });

  function aliasesFor(accountId: string): BackendAlias[] {
    return byAccount.value.get(accountId) ?? [];
  }

  /** Undo for a delete: the same id, so it survives a reload as itself. */
  async function restore(alias: BackendAlias) {
    await upsert({
      id: alias.id,
      accountId: alias.account_id,
      email: alias.email,
      displayName: alias.display_name ?? null,
      isDefault: alias.is_default === 1,
    });
  }

  return { items, byAccount, loading, loadFailed, aliasesFor, load, upsert, remove, restore };
});
