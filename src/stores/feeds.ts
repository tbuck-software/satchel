import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import {
  backendCommandsAvailable,
  backendCreateSource,
  backendDeleteSource,
  backendExportOpml,
  backendImportOpml,
  backendListSources,
  backendPollSource,
  backendPreviewFeed,
  backendUpdateSource,
  type BackendFeedPreview,
  type BackendSource,
  type OpmlImportSummary,
} from '@/services/backend';
import { orderedLoad } from './internal/orderedLoad';

export type FeedPatch = Omit<Parameters<typeof backendUpdateSource>[0], 'id'>;

export interface NewFeed {
  name: string;
  url: string;
  color?: string;
  pollMinutes: number;
  notify: boolean;
  deliverToInbox: boolean;
}

/**
 * The subscriptions: feeds are sources of kind `rss`, each one an account of
 * its own. The list, its unread counts and every setting come from the
 * backend; this store only keeps the last answer.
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

  async function create(input: NewFeed): Promise<BackendSource> {
    return loader.mutate(async () => {
      const feed = await backendCreateSource({
        name: input.name,
        kind: 'rss',
        identity: input.url,
        color: input.color,
        config: {
          poll_minutes: input.pollMinutes,
          notify: input.notify,
          deliver_to_inbox: input.deliverToInbox,
        },
      });
      replace(feed);
      return feed;
    });
  }

  async function update(id: string, patch: FeedPatch): Promise<BackendSource> {
    return loader.mutate(async () => {
      const feed = await backendUpdateSource({ id, ...patch });
      replace(feed);
      return feed;
    });
  }

  async function remove(id: string): Promise<void> {
    await loader.mutate(async () => {
      await backendDeleteSource(id);
      items.value = items.value.filter((feed) => feed.id !== id);
    });
  }

  /** Fetches now; resolves with the number of new items. */
  async function poll(id: string): Promise<number> {
    try {
      return await loader.mutate(() => backendPollSource(id));
    } finally {
      // Success or failure, the row now carries the new time or the recorded error.
      await load();
    }
  }

  async function importOpml(
    opml: string,
    options: { pollMinutes: number; notify: boolean; deliverToInbox: boolean },
  ): Promise<OpmlImportSummary> {
    const summary = await loader.mutate(() => backendImportOpml({ opml, ...options }));
    await load();
    return summary;
  }

  function exportOpml(path: string): Promise<number> {
    return backendExportOpml(path);
  }

  function preview(url: string): Promise<BackendFeedPreview> {
    return backendPreviewFeed(url);
  }

  return { items, loaded, loading, loadFailed, unreadTotal, load, create, update, remove, poll, importOpml, exportOpml, preview };
});
