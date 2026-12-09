import { invoke } from './core';
import type {
  BackendFeedPreview,
  BackendSource,
  OpmlImportSummary,
} from './sources';

// Subscription and webhook management. A module of its own, so the startup
// bundle (which only lists feeds) does not carry the calls only Settings makes.

export async function backendCreateSource({localNetworkOrigin,...input}:{name:string;kind:'webhook'|'script'|'rss';identity:string;color?:string;config?:Record<string,unknown>;localNetworkOrigin?:string}):Promise<BackendSource>{return invoke('create_source',{input:{...input,config:input.config??{},local_network_origin:localNetworkOrigin??null}})}

export async function backendDeleteSource(sourceId:string):Promise<void>{return invoke('delete_source',{sourceId})}

export async function backendPollSource(sourceId:string):Promise<number>{return invoke('poll_source',{sourceId})}

export async function backendImportOpml(input:{opml:string;pollMinutes:number;notify:boolean;deliverToInbox:boolean}):Promise<OpmlImportSummary>{return invoke('import_opml',{input:{opml:input.opml,poll_minutes:input.pollMinutes,notify:input.notify,deliver_to_inbox:input.deliverToInbox}})}

/** Writes the subscriptions to a path the save dialog returned; resolves to how many. */
export async function backendExportOpml(path: string): Promise<number> {
  return invoke<number>('export_opml', { path });
}

export async function backendUpdateSource(input: {
  id: string;
  name?: string;
  color?: string;
  pollMinutes?: number;
  notify?: boolean;
  deliverToInbox?: boolean;
  paused?: boolean;
  allowLocalNetwork?: boolean;
  /** With `allowLocalNetwork: true`: the origin the person confirmed. */
  localNetworkOrigin?: string;
}): Promise<BackendSource> {
  return invoke<BackendSource>('update_source', {
    input: {
      id: input.id,
      name: input.name ?? null,
      color: input.color ?? null,
      poll_minutes: input.pollMinutes ?? null,
      notify: input.notify ?? null,
      deliver_to_inbox: input.deliverToInbox ?? null,
      paused: input.paused ?? null,
      allow_local_network: input.allowLocalNetwork ?? null,
      local_network_origin: input.localNetworkOrigin ?? null,
    },
  });
}

/** What an address is, without subscribing: finds the feed a page links to. */
export async function backendPreviewFeed(url: string, localNetworkOrigin?: string): Promise<BackendFeedPreview> {
  return invoke<BackendFeedPreview>('preview_feed', { url, localNetworkOrigin: localNetworkOrigin ?? null });
}

