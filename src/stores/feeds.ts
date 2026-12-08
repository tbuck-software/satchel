import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import { backendCommandsAvailable, backendListSources, type BackendSource } from '@/services/backend';
import { orderedLoad } from './internal/orderedLoad';

/**
 * The subscriptions as the rest of the app reads them: feeds are sources of
 * kind `rss`, each one an account of its own. This is the part in the startup
 * graph; subscribing, editing and OPML live in `feedsManagement.ts`, which only
 * Settings loads.
 */
export const useFeedsStore = defineStore('feeds', () => {
  const items = ref<BackendSource[]>([]);
  const loaded = ref(false);
  const loader = orderedLoad();
  const { loading, loadFailed } = loader;

  const unreadTotal = computed(() => items.value.reduce((sum, feed) => sum + feed.unread_count, 0));

  async function load() {
    if (!backendCommandsAvailable()) {
      loaded.value = true;
      return;
    }
    await loader.load(
      async () => (await backendListSources()).filter((source) => source.kind === 'rss'),
      (rows) => { items.value = rows; loaded.value = true; },
    );
  }

  function replace(feed: BackendSource) {
    const index = items.value.findIndex((entry) => entry.id === feed.id);
    if (index >= 0) items.value.splice(index, 1, feed);
    else items.value.push(feed);
  }

  function drop(id: string) {
    items.value = items.value.filter((feed) => feed.id !== id);
  }

  return { items, loaded, loading, loadFailed, unreadTotal, load, replace, drop, mutate: loader.mutate };
});
