import { ref, type Ref } from 'vue';
import { backendCommandsAvailable } from '@/services/backend';
import { useConnectionStore } from '@/stores/connection';
import { orderedLoad } from './orderedLoad';

export interface EntityCollectionOptions<T extends { id: string }, UpsertInput> {
  /** Shared ref when another surface mirrors the list; defaults to a fresh ref. */
  items?: Ref<T[]>;
  loading?: Ref<boolean>;
  loadFailed?: Ref<boolean>;
  /** Connection error channel reported on load failure and cleared on success. */
  errorChannel?: string;
  list(): Promise<T[]>;
  save(input: UpsertInput): Promise<T>;
  delete(id: string): Promise<void>;
}

/**
 * Shared ordered-load + optimistic-safe CRUD backing for flat ID-keyed
 * backend entity stores (templates, smart folders, aliases, sweep rules).
 */
export function createEntityCollection<T extends { id: string }, UpsertInput>(
  options: EntityCollectionOptions<T, UpsertInput>,
) {
  const items = (options.items ?? ref<T[]>([])) as Ref<T[]>;
  const connection = options.errorChannel ? useConnectionStore() : null;
  const loader = orderedLoad(undefined, {
    ...(options.loading ? { loading: options.loading } : {}),
    ...(options.loadFailed ? { loadFailed: options.loadFailed } : {}),
  });
  const { loading, loadFailed } = loader;

  async function load() {
    if (!backendCommandsAvailable()) return;
    const channel = options.errorChannel;
    await loader.load(
      options.list,
      (rows) => { items.value = rows; },
      channel && connection ? (error) => connection.reportBackendError(channel, error) : undefined,
      channel && connection ? () => connection.clearBackendError(channel) : undefined,
    );
  }

  async function upsert(input: UpsertInput): Promise<T> {
    return loader.mutate(async () => {
      const saved = await options.save(input);
      const index = items.value.findIndex((item) => item.id === saved.id);
      if (index >= 0) items.value.splice(index, 1, saved);
      else items.value.push(saved);
      return saved;
    });
  }

  /** Resolves with the removed item (when present) so callers can offer Undo. */
  async function remove(id: string): Promise<T | null> {
    return loader.mutate(async () => {
      const existing = items.value.find((item) => item.id === id) ?? null;
      await options.delete(id);
      items.value = items.value.filter((item) => item.id !== id);
      return existing;
    });
  }

  return { items, loading, loadFailed, load, upsert, remove };
}
