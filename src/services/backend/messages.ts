// Auto-split from services/backend.ts — domain module.
import { invoke } from './core';
import type {
  BackendArchiveEntryContent,
  BackendArchiveListing,
  BackendAttachmentDto,
  BackendDownloadAttachmentResult,
  BackendInlineCacheStatus,
  BackendLoadedMessageBody,
  BackendMessage,
  BackendMessageBody,
  BackendMessageSearchResponse,
  BackendOpenedThread,
  BackendSearchListScope,
  BackendServerSearchResult,
  BackendUnsubscribeMail,
  BackendUnsubscribeResult,
} from '@/types/messages';

export type {
  BackendArchiveEntry,
  BackendArchiveEntryContent,
  BackendArchiveListing,
  BackendAttachmentDto,
  BackendDownloadAttachmentResult,
  BackendInlineCacheProgress,
  BackendInlineCacheStatus,
  BackendLoadedMessageBody,
  BackendMessage,
  BackendMessageBody,
  BackendMessageSearchHit,
  BackendMessageSearchResponse,
  BackendOpenedThread,
  BackendSearchListScope,
  BackendSearchWarning,
  BackendServerSearchHit,
  BackendServerSearchResult,
  BackendUnsubscribeMail,
  BackendUnsubscribeResult,
} from '@/types/messages';


export async function backendListMessagesPreview(threadId: string): Promise<BackendMessage[]> {
  return invoke<BackendMessage[]>('list_messages_preview', { threadId });
}


/**
 * Previews of a whole thread and the bodies of its latest `bodyCount`
 * messages (plus drafts) in one round trip — what the reader needs to paint.
 */
export async function backendLoadThreadMessages(
  threadId: string,
  bodyCount: number,
): Promise<BackendOpenedThread> {
  return invoke<BackendOpenedThread>('load_thread_messages', {
    input: { thread_id: threadId, body_count: bodyCount },
  });
}


export async function backendListMessageBodies(messageIds: string[]): Promise<BackendMessageBody[]> {
  return invoke<BackendMessageBody[]>('list_message_bodies', {
    input: {
      message_ids: messageIds,
    },
  });
}


export async function backendSearchMessageHits(
  query: string,
  options?: {
    accountId?: string;
    limit?: number;
    cursor?: NonNullable<BackendMessageSearchResponse['next_cursor']>;
    /** Only hits whose thread is in this list, as the list itself decides. */
    listScope?: BackendSearchListScope;
  },
): Promise<BackendMessageSearchResponse> {
  return invoke<BackendMessageSearchResponse>('search_message_hits', {
    input: {
      query,
      account_id: options?.accountId ?? null,
      limit: options?.limit ?? null,
      cursor: options?.cursor ?? null,
      list_scope: options?.listScope ?? null,
    },
  });
}


/**
 * Without `confirmedMail` a mailto route sends nothing and comes back with
 * `confirm_mail`; passing that mail back sends it.
 */
export async function backendUnsubscribe(
  messageId: string,
  confirmedMail?: BackendUnsubscribeMail,
): Promise<BackendUnsubscribeResult> {
  return invoke<BackendUnsubscribeResult>('unsubscribe', {
    input: { message_id: messageId, confirmed_mail: confirmedMail ?? null },
  });
}


/** Attachment rows for several messages, in one round trip. */
export async function backendListAttachmentsForMessages(
  messageIds: string[],
): Promise<BackendAttachmentDto[]> {
  return invoke<BackendAttachmentDto[]>('list_attachments_for_messages', { messageIds });
}


export async function backendDownloadAttachment(
  attachmentId: string,
): Promise<BackendDownloadAttachmentResult> {
  return invoke<BackendDownloadAttachmentResult>('download_attachment', {
    input: { attachment_id: attachmentId },
  });
}

/** `null` when the file would have to be downloaded and is larger than `maxRemoteBytes` or of unknown size. */
export async function backendDownloadAttachmentWithin(
  attachmentId: string,
  maxRemoteBytes: number,
): Promise<BackendDownloadAttachmentResult | null> {
  return invoke<BackendDownloadAttachmentResult | null>('download_attachment_within', {
    input: { attachment_id: attachmentId },
    maxRemoteBytes,
  });
}

/**
 * Open a prepared attachment with the operating system's registered app.
 *
 * `confirmedExecutable` is the answer to the dialog the backend demands for a
 * type the OS runs; without it those are refused rather than handed over.
 */
export async function backendOpenAttachmentDefault(
  attachmentId: string,
  confirmedExecutable = false,
): Promise<void> {
  return invoke<void>('open_attachment_default', {
    input: { attachment_id: attachmentId, confirmed_executable: confirmedExecutable },
  });
}

/** The entries of a ZIP attachment, read from its central directory only. */
export async function backendListAttachmentArchive(attachmentId: string): Promise<BackendArchiveListing> {
  return invoke<BackendArchiveListing>('list_attachment_archive', {
    input: { attachment_id: attachmentId },
  });
}

/** One entry of a ZIP attachment, decompressed in memory for the preview. */
export async function backendReadAttachmentArchiveEntry(
  attachmentId: string,
  index: number,
): Promise<BackendArchiveEntryContent> {
  return invoke<BackendArchiveEntryContent>('read_attachment_archive_entry', {
    input: { attachment_id: attachmentId, index },
  });
}

/** Toggle native Quick Look. Returns false on platforms without Quick Look. */
export async function backendToggleAttachmentQuickLook(attachmentId: string): Promise<boolean> {
  return invoke<boolean>('toggle_attachment_quick_look', {
    input: { attachment_id: attachmentId },
  });
}


export async function backendInlineImageCacheStatus(): Promise<BackendInlineCacheStatus> {
  return invoke<BackendInlineCacheStatus>('inline_image_cache_status');
}


export async function backendStartInlineImageBackfill(): Promise<void> {
  return invoke<void>('start_inline_image_backfill');
}


export async function backendStopInlineImageBackfill(): Promise<void> {
  return invoke<void>('stop_inline_image_backfill');
}


export async function backendFetchServerSearchHit(input: {
  accountId: string;
  remoteId: string;
}): Promise<{ message_id: string; thread_id: string }> {
  return invoke('fetch_server_search_hit', {
    input: { account_id: input.accountId, remote_id: input.remoteId },
  });
}


export async function backendServerSearch(input: {
  accountId: string;
  query: string;
  /** Names the search for `backendCancelServerSearch`. */
  searchId: string;
}): Promise<BackendServerSearchResult> {
  return invoke<BackendServerSearchResult>('server_search', {
    input: { account_id: input.accountId, query: input.query, search_id: input.searchId },
  });
}

export async function backendCancelServerSearch(searchId: string): Promise<void> {
  return invoke<void>('cancel_server_search', { searchId });
}


/**
 * Fetch a body the sync stored the message without.
 *
 * Envelopes are cheap and bodies are not, so a phone is meant to keep every
 * message's header and only recent bodies. This is what makes an older message
 * open anyway instead of showing a blank page.
 */
export async function backendLoadMessageBody(
  messageId: string,
): Promise<BackendLoadedMessageBody> {
  return invoke<BackendLoadedMessageBody>('load_message_body', {
    input: { message_id: messageId },
  });
}
