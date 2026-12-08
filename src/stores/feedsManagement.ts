import { backendListSources, type BackendFeedPreview, type BackendSource, type OpmlImportSummary } from '@/services/backend';
import {
  backendCreateSource,
  backendDeleteSource,
  backendExportOpml,
  backendImportOpml,
  backendPollSource,
  backendPreviewFeed,
  backendUpdateSource,
} from '@/services/backend/sourcesAdmin';
import { useFeedsStore } from './feeds';

export type FeedPatch = Omit<Parameters<typeof backendUpdateSource>[0], 'id'>;

export interface NewFeed {
  name: string;
  url: string;
  color?: string;
  pollMinutes: number;
  notify: boolean;
  deliverToInbox: boolean;
  allowLocalNetwork: boolean;
}

/**
 * Everything that changes subscriptions. Kept out of the startup graph: only
 * the Feeds settings page imports it. Writes go through the feed store's
 * ordered loader, so a list read that started earlier cannot overwrite them.
 */
export function useFeedsManagement() {
  const feeds = useFeedsStore();

  async function create(input: NewFeed): Promise<BackendSource> {
    return feeds.mutate(async () => {
      const feed = await backendCreateSource({
        name: input.name,
        kind: 'rss',
        identity: input.url,
        color: input.color,
        allowLocalNetwork: input.allowLocalNetwork,
        config: {
          poll_minutes: input.pollMinutes,
          notify: input.notify,
          deliver_to_inbox: input.deliverToInbox,
        },
      });
      feeds.replace(feed);
      return feed;
    });
  }

  async function update(id: string, patch: FeedPatch): Promise<BackendSource> {
    return feeds.mutate(async () => {
      const feed = await backendUpdateSource({ id, ...patch });
      feeds.replace(feed);
      return feed;
    });
  }

  async function remove(id: string): Promise<void> {
    await feeds.mutate(async () => {
      await backendDeleteSource(id);
      feeds.drop(id);
    });
  }

  /** Fetches now; resolves with the number of new items. */
  async function poll(id: string): Promise<number> {
    try {
      return await feeds.mutate(() => backendPollSource(id));
    } finally {
      // Success or failure, the row now carries the new time or the recorded error.
      await feeds.load();
    }
  }

  async function importOpml(
    opml: string,
    options: { pollMinutes: number; notify: boolean; deliverToInbox: boolean },
  ): Promise<OpmlImportSummary> {
    const summary = await feeds.mutate(() => backendImportOpml({ opml, ...options }));
    await feeds.load();
    return summary;
  }

  function exportOpml(path: string): Promise<number> {
    return backendExportOpml(path);
  }

  /** `allowLocalNetwork` only after the person confirmed this address. */
  function preview(url: string, allowLocalNetwork = false): Promise<BackendFeedPreview> {
    return backendPreviewFeed(url, allowLocalNetwork);
  }

  /** Script and incoming-webhook sources from before feeds: listed so they can still be removed. */
  async function listOtherSources(): Promise<BackendSource[]> {
    return (await backendListSources()).filter((source) => source.kind !== 'rss');
  }

  async function removeOtherSource(id: string): Promise<void> {
    await backendDeleteSource(id);
  }

  return { create, update, remove, poll, importOpml, exportOpml, preview, listOtherSources, removeOtherSource };
}
