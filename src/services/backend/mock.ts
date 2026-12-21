import { t } from '@/i18n/runtime';
import { normalizeVipAddress } from '@/utils/vipAddress';
import { emitLocalBackendEvent } from '@/services/appEvents';
import type { BackendBlockedSender, BackendTraySnapshot, BackendVacationSettings } from './system';
import type { VacationInput } from './generated/app/commands/vacation/VacationInput';
import type { BackendReadUndoReceipt, BackendThreadReadResult } from './threads';
import { MOCK_PDF_BASE64 } from './mockPdf';
import {
  formatBoundary,
  parseBoundary,
  recurrenceStarts,
  validateRecurrence,
  type MockRecurrence,
} from './mockCalendarSeries';
import { createPersistedSlot, persistence } from '@/persistence';
import { base64ByteLength } from '@/utils/composerDraftState';
import type { BackendAccountQuota, BackendAccountVisibilityPolicy } from './accounts';
import type { BackendTask, BackendTaskList } from './tasks';
import type { BackendFeedPreview, BackendSource, BackendWebhook, BackendWebhookDelivery } from './sources';
import { splitSubjectPrefixes } from '@/utils/composerText';
import { cleanContactName, isContactEmail } from '@/utils/contactIdentity';
import { bytesToBase64 } from '@/utils/base64';
import { joinComposerTextHistory, splitComposerTextHistory, splitComposerHtmlHistory } from '@/utils/composerHistory';
/**
 * Stand-in command transport for `dev:mock` and the browser E2E suite.
 *
 * `vite.config.ts` aliases `@/services/backend/transport` onto this file when
 * `VITE_SATCHEL_MOCK` is set. Everything above the transport — services,
 * stores, composables, components — runs the exact code it runs in the app;
 * only the far side of `invoke` is different. That is the whole point: the
 * suite used to skip the backend call it was meant to prove.
 *
 * The fixtures live in `@/data/mock`, which nothing else may import.
 */
import { assertCommandPayload } from './commandContract';
import { matchesMockSearch, planIsEmpty, planMockRemoteSearch, planMockSearch, type MockSearchContext } from './mockSearch';
import { isInvitation } from '@/utils/inviteMethods';
import {
  mockAccounts,
  mockCalendarEvents,
  mockCalendarInvites,
  mockCalendarSources,
  mockChatThreads,
  mockDrafts,
  mockMessagesByThread,
  mockOutboxItems,
  mockThreads,
  mockTopics,
  mockTopicTimeline,
} from '@/data/mock';
import type { Account, Message, Thread } from '@/types/mail';
import type { BackendContact } from '@/types/contacts';
import { createContactCardHandlers } from './mockContactCards';
import type { BackendLocalCertificate } from './certificatePins';
import {
  mockAdoptCertificatePins,
  mockConnectAccount,
  mockDiscardCertificateSetup,
  mockDiscoverAccount,
  mockHandshake,
  mockListCertificatePins,
  mockMailServers,
  mockRemoveCertificatePin,
  mockTrustLocalCertificate,
  mockUndoCertificatePin,
} from './mockCertificates';
import type { BackendDraft, BackendSignature, BackendResolvedSignature } from '@/types/composer';
import type { BackendMessage, BackendMessageBody, BackendUnsubscribeMail } from '@/types/messages';
import type { BackendCalendarEvent, BackendCalendarInvite, BackendCalendarSource } from '@/types/calendar';
import type { BackendBusyBlock, BackendFreeBusyInput, BackendFreeSlotsInput } from './availability';
import type { BackendOutboxItem } from '@/types/outbox';
import type { BackendTopic, BackendTopicTimelineItem } from '@/types/topics';
import { matchesWorkflowFilter, type WorkflowFilter, type WorkflowState } from '@/types/workflow';
import { classifySmartBucket } from '@/utils/threadList';
import { checkFeedAddress, feedOrigin, type FeedAddress } from '@/utils/feedAddress';

export function backendCommandsAvailable(): boolean {
  return true;
}

type Payload = Record<string, unknown>;
type Handler = (payload: Payload) => unknown;

/* -------------------------------------------------------------------------- */
/* Mutable state                                                              */
/* -------------------------------------------------------------------------- */

const accounts: Account[] = mockAccounts.map((account) => ({ ...account }));
const vacations = new Map<string, BackendVacationSettings>();
const blockedSenders = new Map<string, BackendBlockedSender>();
let nextBlockedSender = 0;
/** What the connection-security editor last saved, per account. */
const connectionSecurity: Record<string, { incoming: string | null; smtp: string | null }> = {};
const threads: Thread[] = mockThreads.map((thread) => ({ ...thread }));
/** The `.eml` a dragged thread or message becomes in the composer. */
function mockEmlAttachment(message: Message) {
  const raw = [
    `From: ${message.from.name} <${message.from.email}>`,
    `To: ${message.to.map((participant) => participant.email).join(', ')}`,
    `Subject: ${message.subject}`,
    `Date: ${new Date(message.timestamp).toUTCString()}`,
    'Content-Type: text/plain; charset=utf-8',
    '',
    message.bodyText,
  ].join('\r\n');
  return {
    filename: `${message.subject.replace(/[\\/:*?"<>|]/g, '_').trim() || 'message'}.eml`,
    mime_type: 'message/rfc822',
    content_base64: bytesToBase64(new TextEncoder().encode(raw)),
    content_id: null,
    inline: false,
  };
}

const messages: Record<string, Message[]> = Object.fromEntries(
  Object.entries(mockMessagesByThread).map(([id, list]) => [id, list.map((m) => ({ ...m }))]),
);
const visibilitySlot = createPersistedSlot<Record<string, BackendAccountVisibilityPolicy>>('satchel.mock.accountVisibility', {
  fallback: () => ({}),
  decode: raw => JSON.parse(raw),
  encode: value => JSON.stringify(value),
});
const visibilityPolicies = persistence.read(visibilitySlot);
const sentCopySlot = createPersistedSlot<Record<string, 'auto' | 'append' | 'skip'>>('satchel.mock.accountSentCopy', {
  fallback: () => ({}),
  decode: raw => JSON.parse(raw),
  encode: value => JSON.stringify(value),
});
const sentCopyModes = persistence.read(sentCopySlot);
/** The recovery files the backend keeps on disk, so a reload finds them. */
const recoveryFilesSlot = createPersistedSlot<Record<string, Record<string, string>>>('satchel.mock.recoveryFiles', {
  fallback: () => ({}),
  decode: raw => JSON.parse(raw),
  encode: value => JSON.stringify(value),
});
function updateRecoveryFiles(update: (files: Record<string, Record<string, string>>) => void) {
  const files = persistence.read(recoveryFilesSlot);
  update(files);
  if (!persistence.write(recoveryFilesSlot, files)) throw new Error('recovery file not stored');
}
function defaultVisibilityPolicy(): BackendAccountVisibilityPolicy {
  return { mode: 'always', weekdays: [1, 2, 3, 4, 5], from: null, to: null, override_date: null, override_visible: null };
}
function localDate(now: Date): string {
  return `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, '0')}-${String(now.getDate()).padStart(2, '0')}`;
}
function accountVisible(accountId: string, now = new Date()): boolean {
  const policy = visibilityPolicies[accountId] ?? defaultVisibilityPolicy();
  if (policy.override_date === localDate(now) && policy.override_visible !== null) return policy.override_visible;
  if (policy.mode === 'always') return true;
  const time = `${String(now.getHours()).padStart(2, '0')}:${String(now.getMinutes()).padStart(2, '0')}`;
  return policy.mode === 'schedule' && policy.weekdays.includes(now.getDay())
    && time >= (policy.from ?? '00:00') && time < (policy.to ?? '24:00');
}
/*
 * Labs flags as `labs_flags` holds them, per browser profile. Chats brings
 * its fixture threads along: Inbox mail that carries `Chat-Version`.
 */
const LABS_FLAG_IDS = ['chats'] as const;
const labsSlot = createPersistedSlot<Record<string, boolean>>('satchel.mock.labs', {
  fallback: () => ({}),
  decode: raw => JSON.parse(raw),
  encode: value => JSON.stringify(value),
});
const labsFlags = persistence.read(labsSlot);
const chatThreads = new Map<string, { groupId: string | null; groupName: string | null; encrypted: boolean; encryptedBefore: boolean }>();
/*
 * The account's own OpenPGP key for chats. `?mockChatKeyLocked` starts it
 * locked, behind the passphrase below, as after a restart.
 */
const MOCK_CHAT_KEY_ID = 'pgp-own-chat';
const MOCK_CHAT_KEY_PASSPHRASE = 'correct horse';
let chatKeyUnlocked = !(typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mockChatKeyLocked'));
function seedChats() {
  if (chatThreads.size > 0) return;
  const params = typeof window !== 'undefined' ? new URLSearchParams(window.location.search) : new URLSearchParams();
  for (const chat of mockChatThreads()) {
    const list = chat.messages.map((message) => ({ ...message }));
    let encryptedBefore = chat.encrypted;
    if (chat.groupId && params.has('mockChatHijack')) {
      // A stranger threads into the group with its id and a list of their own.
      list.push({ ...list.at(-1)!, id: `${chat.thread.id}-evil`, from: { name: 'Mia', email: 'spam@evil.test' },
        to: [{ name: 'Tom', email: 'tom@satchel.dev' }, { name: 'Victim', email: 'victim@example.test' }],
        bodyText: 'Neue Gruppe, bitte hier antworten', timestamp: new Date().toISOString() });
    }
    if (chat.groupId && params.has('mockChatNewMember')) {
      // Your last reply went to the three; then Mia brought Noah in. The group was encrypted.
      list.splice(1, 0, { ...list[0]!, id: `${chat.thread.id}-own`, from: { name: 'Tom', email: 'tom@satchel.dev' },
        to: list[0]!.to.filter((person) => person.email !== 'tom@satchel.dev').concat([list[0]!.from]),
        bodyText: 'Super!', timestamp: list[0]!.timestamp });
      list.push({ ...list.at(-1)!, id: `${chat.thread.id}-noah`, to: [...list.at(-1)!.to, { name: 'Noah', email: 'noah@example.test' }],
        bodyText: 'Ich hab Noah dazugeholt', timestamp: new Date().toISOString() });
      encryptedBefore = true;
    }
    chatThreads.set(chat.thread.id, { groupId: chat.groupId, groupName: chat.groupName, encrypted: chat.encrypted, encryptedBefore });
    threads.push({ ...chat.thread });
    messages[chat.thread.id] = list;
  }
}
if (labsFlags.chats || (typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mockChats'))) {
  seedChats();
}
/**
 * Who a chat line goes to, as `db::chats` works it out: the chat is what its
 * first message (or your last reply) says; a group starts from your last
 * reply (or its first message) and grows only through members; a one-to-one
 * chat keeps its peer. Also returns the baseline the recipients are compared
 * with, and the messages from neither you nor a member. The fixture's own
 * messages count as sent from here.
 */
function chatRecipients(threadId: string, own: string): { recipients: string[]; baseline: string[]; untrusted: string[]; firstReply: boolean } {
  const list = (messages[threadId] ?? []).filter((message) => !message.isDraft);
  const isOwn = (email: string) => email.toLowerCase() === own.toLowerCase();
  const others = (message: Message) => [message.from, ...message.to, ...(message.cc ?? [])]
    .map((person) => person.email.toLowerCase()).filter((email) => !isOwn(email));
  const lastOwn = list.map((message) => isOwn(message.from.email)).lastIndexOf(true);
  const recipients: string[] = [];
  const add = (email: string) => { if (!recipients.includes(email)) recipients.push(email); };
  let baseline: string[] = [];
  if (chatThreads.get(threadId)?.groupId) {
    const base = lastOwn >= 0 ? lastOwn : 0;
    if (list[base]) others(list[base]).forEach(add);
    baseline = [...recipients];
    for (const message of list.slice(base + 1)) {
      if (recipients.includes(message.from.email.toLowerCase())) others(message).forEach(add);
    }
  } else {
    const anchor = lastOwn >= 0 ? list[lastOwn] : list[0];
    const peer = anchor && (isOwn(anchor.from.email) ? others(anchor)[0] : anchor.from.email.toLowerCase());
    if (peer) add(peer);
    baseline = [...recipients];
  }
  if (lastOwn >= 0) baseline = others(list[lastOwn]!);
  const untrusted = list
    .filter((message) => !isOwn(message.from.email) && !recipients.includes(message.from.email.toLowerCase()))
    .map((message) => message.id);
  return { recipients, baseline, untrusted, firstReply: lastOwn < 0 };
}
const sameSet = (a: string[], b: string[]) => [...new Set(a)].sort().join() === [...new Set(b)].sort().join();
// 96px PNG, a rowing boat at sunset: an account picture the user chose.
const MOCK_CLUB_AVATAR = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAGAAAABgCAMAAADVRocKAAAASFBMVEX/8Mj+w278wm/7wW/6wHD5v3D4v3H3vnH1vXL0vHPzu3PyunTwuXXvuHXut3bttnbstnfrtXfqtHjos3nnsnlGgrQmXIwoHh7S40JTAAABZklEQVR42u2T21LDMAwFxb2QFGhx7P//Ux6apmAf2YosM03xvmlG3m3SmO4aQz1QDNw3pgfKgYfGtA88NuYGAk+NaR94bkxtgE5kFl5qoAvsio2eT5CZnynQTgulwDVDPyxcbYBIWKBXHUwALJr6QYHeVLCBdHP7gUEFG0g3/2tgkPoHGnUwAbA4WhbGLQVGmX+kvZrEj7f2ZgVm6b2GH3p2JSsIIZTmvD4fCCfEMw588MwC8Qyhon8xlGYm8MmyCIQzhg4si0A4YzKBw+V8EM36wPwrS7M6cD5fmnHgyLO85CCbIaKAcFYHpDMOfPHM58Uz5AYCjmcWiGcIAWM9XMDZ+6OAM/fHAWftd+Qjqv2RLwl4Wz8IeFM/CnhL/zkw/cLQbxvwfMDkFXlhIF4F81Qk/5nW+zMBgd+vgRr7wROsnIWB8rvU8leBdigC01T1mV5BYPv/Qb8H/R70e9DvQb8H/R6s5xsUyBEGcUIQNgAAAABJRU5ErkJggg==';
// A second mailbox for visibility walkthroughs; all policy behavior still runs
// through the same command handlers as the ordinary fixture.
if (typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mockVisibility')) {
  // Three mailboxes in three colours, one of them with a picture of its own.
  accounts.push(
    { ...accounts[0]!, id: 'acc-personal', displayName: 'Personal', email: 'tom@example.net', color: '#4cd68a' },
    { ...accounts[0]!, id: 'acc-club', displayName: 'Rowing club', email: 'kasse@ruderclub.example', color: '#f0b232', avatar: MOCK_CLUB_AVATAR },
  );
  const extra: Array<[string, string, string]> = [
    ['acc-personal', 'Sunday lunch at our place', 'Alex'],
    ['acc-personal', 'Your weekend reading', 'Alex'],
    ['acc-personal', 'Photos from the coast', 'Alex'],
    ['acc-club', 'Boat house keys for Saturday', 'Mia'],
    ['acc-club', 'Membership fees 2027', 'Mia'],
  ];
  for (const [index, [accountId, subject, sender]] of extra.entries()) {
    const template = threads.find(thread => thread.id === 'th-1')!;
    const id = `th-${accountId.slice(4)}-${index}`;
    const owner = accounts.find(account => account.id === accountId)!;
    const from = { name: sender, email: `${sender.toLowerCase()}@example.net` };
    threads.push({ ...template, id, accountId, subject, priority: 0, messageCount: 1, senderKnown: true, hasAttachments: false,
      snippet: 'A quiet weekend, with time to catch up.', dueDate: undefined,
      participants: [from, { name: 'Tom', email: owner.email }],
      lastMessageAt: new Date(Date.now() - (index + 1) * 3600_000).toISOString(),
      lastMessageAtMs: Date.now() - (index + 1) * 3600_000,
    });
    messages[id] = [{ ...messages['th-1']![0]!, id: `${id}-m`, threadId: id, subject,
      from, to: [{ name: 'Tom', email: owner.email }],
      attachments: [],
      bodyText: `Hi Tom, a quiet weekend, with time to catch up. See you on Sunday! ${sender}`,
      bodyHtml: `<p>Hi Tom,</p><p>A quiet weekend, with time to catch up.</p><p>See you on Sunday!<br>${sender}</p>`,
    }];
  }
  visibilityPolicies['acc-work'] ??= { ...defaultVisibilityPolicy(), mode: 'schedule', weekdays: [1, 2, 4, 5], from: '09:00', to: '17:00' };
}
// Mailbox quotas as `account_quota` holds them: storage in bytes, only
// accounts whose server sets a limit. `?mockQuota=warning|critical` fills the
// work mailbox far enough to show the sidebar marker.
const MOCK_QUOTA_LIMIT = 2 * 1024 ** 3;
const mockQuotaFill: Record<string, number> = { warning: 0.93, critical: 0.99 };
const quotaParam = typeof window !== 'undefined' ? new URLSearchParams(window.location.search).get('mockQuota') : null;
const quotas = new Map<string, BackendAccountQuota>([['acc-work', {
  account_id: 'acc-work',
  storage_used_bytes: Math.round(MOCK_QUOTA_LIMIT * (mockQuotaFill[quotaParam ?? ''] ?? 0.62)),
  storage_limit_bytes: MOCK_QUOTA_LIMIT,
  messages_used: null,
  messages_limit: null,
  fetched_at: new Date(Date.now() - 2 * 3600_000).toISOString(),
}]]);
// Accounts that keep Done and Snooze on the device, as `account_workflow_sync`
// lists them. `?mockWorkflowSync=local|store_refused|gmail_imap` shows the
// note on the work account (`local`: a server without custom keywords).
const workflowSyncParam = typeof window !== 'undefined' ? new URLSearchParams(window.location.search).get('mockWorkflowSync') : null;
const workflowSyncReasons: Record<string, string> = { local: 'no_custom_keywords', store_refused: 'store_refused', gmail_imap: 'gmail_imap' };
const localOnlyWorkflowAccounts = new Map<string, string>(
  workflowSyncParam && workflowSyncReasons[workflowSyncParam] ? [['acc-work', workflowSyncReasons[workflowSyncParam]]] : [],
);
const trashReceipts = new Map<string, Thread[]>();
const folderMoveReceipts = new Map<string, Array<{ thread: Thread; folders: string[] }>>();
/** Folder receipts a later move of the same thread overtook, as the backend invalidates them. */
const supersededReceipts = new Set<string>();

function supersedeFolderReceipts(threadIds: readonly string[]) {
  const moving = new Set(threadIds);
  for (const [token, entries] of folderMoveReceipts) {
    if (!entries.some((entry) => moving.has(entry.thread.id))) continue;
    folderMoveReceipts.delete(token);
    supersededReceipts.add(token);
  }
}
let nextTrashReceipt = 0;

/*
 * The local spam filter, as far as the UI can see it: a mode, how many
 * messages of each class it learned, and which receipt taught what. Spam
 * trains under its receipt and Undo untrains it, like `spam_training`.
 */
const SPAM_MIN_PER_CLASS = 50;
const SPAM_MOVE_MIN_PER_CLASS = 200;
const SPAM_MAX_CLASS_RATIO = 4;
let spamFilterMode: 'off' | 'mark' | 'move' = 'mark';
const spamTraining = new Map<string, 'spam' | 'ham'>();
const spamReceiptThreads = new Map<string, string[]>();
/** Not spam receipts: the label each thread had before, and what moved. */
const notSpamReceipts = new Map<string, Array<{ thread: Thread; label?: 'spam' | 'ham'; folders: string[]; state: Thread['workflowState']; likely: boolean; moved: boolean }>>();
let nextNotSpamReceipt = 0;
const SPAM_FOLDER_NAME = /^(spam|junk|junk e-?mail|bulk mail)$/i;

/** More `[spam, ham]` examples to reach `floor` of each, the classes at most 4:1. */
function spamNeeded(spam: number, ham: number, floor: number): [number, number] {
  const spamTarget = Math.max(floor, Math.ceil(ham / SPAM_MAX_CLASS_RATIO));
  const hamTarget = Math.max(floor, Math.ceil(spam / SPAM_MAX_CLASS_RATIO));
  return [Math.max(0, spamTarget - spam), Math.max(0, hamTarget - ham)];
}

function spamFilterStatus() {
  const labels = [...spamTraining.values()];
  const spam = labels.filter((label) => label === 'spam').length;
  const ham = labels.length - spam;
  const [spamNeededForVerdicts, hamNeededForVerdicts] = spamNeeded(spam, ham, SPAM_MIN_PER_CLASS);
  const [spamNeededForMove, hamNeededForMove] = spamNeeded(spam, ham, SPAM_MOVE_MIN_PER_CLASS);
  return {
    mode: spamFilterMode,
    spam_messages: spam,
    ham_messages: ham,
    tokens: 0,
    ready: spamNeededForVerdicts === 0 && hamNeededForVerdicts === 0,
    bootstrap_pending: false,
    spam_needed: spamNeededForVerdicts,
    ham_needed: hamNeededForVerdicts,
    move_ready: spamNeededForMove === 0 && hamNeededForMove === 0,
    move_spam_needed: spamNeededForMove,
    move_ham_needed: hamNeededForMove,
  };
}
const importPhase = typeof window === 'undefined' ? null : new URLSearchParams(window.location.search).get('mockImportPhase');
// The default start has nothing failed, so it does not open on error toasts.
// `?mockOutbox=failed` adds a failed send and a failed move; `?mockOutbox=0`
// starts with an empty Outbox, for screens that are not about it.
const outboxParam = typeof window === 'undefined' ? null : new URLSearchParams(window.location.search).get('mockOutbox');
const outbox: BackendOutboxItem[] = mockOutboxItems
  .filter((item) => outboxParam === 'failed' || item.status !== 'failed')
  .map((item) => ({
    ...item,
    last_error: item.id === 'failed-move' ? 'backend.errors.queueFolderChanged'
      : item.id === 'ob-failed' ? 'backend.errors.queueMessageTooLarge' : item.last_error,
  }));
if (typeof window !== 'undefined' && (new URLSearchParams(window.location.search).has('mockVisibility')
  || outboxParam === '0')) outbox.splice(0);
/*
 * `?mockLongThread=120` adds one HTML conversation of that many messages on
 * top of the Inbox, and `?mockExtraThreads=40` that many short threads below
 * it. Both exist for the reader's performance measurements.
 */
function searchNumber(name: string, maximum = 1_000): number {
  if (typeof window === 'undefined') return 0;
  const raw = Number(new URLSearchParams(window.location.search).get(name) ?? 0);
  return Number.isFinite(raw) ? Math.min(Math.max(Math.trunc(raw), 0), maximum) : 0;
}

// Opt-in composer fixtures also exercise signature switching and plain-text mode.
const signatures: BackendSignature[] = searchNumber('mockSignatures', 1) ? accounts
  .filter((account) => account.kind === 'email')
  .flatMap((account) => ['Default', 'Brief'].map((name, index) => ({
    id: `signature-${account.id}-${index}`,
    account_id: account.id,
    name,
    body_text: index ? `Thanks,\n${account.displayName}` : `Kind regards,\n${account.displayName}\n${account.email}`,
    body_html: index ? `<p>Thanks,<br>${account.displayName}</p>` : `<p>Kind regards,<br><strong>${account.displayName}</strong><br>${account.email}</p>`,
    short_body_text: `Thanks,\n${account.displayName}`,
    short_body_html: `<p>Thanks,<br>${account.displayName}</p>`,
    assets: [],
    is_default: index === 0 ? 1 : 0,
    created_at: '',
    updated_at: '',
  }))) : [];

function resolveMockSignature(scope: Payload): BackendResolvedSignature | null {
  if (scope.preference === 'none' || scope.signature_variant === 'none') return null;
  const selected = signatures.find((signature) => signature.id === scope.signature_id);
  if (!selected) return null;
  const variant = scope.preference === 'short' || scope.signature_variant === 'short' ? 'short' : 'long';
  return {
    signature_id: selected.id,
    variant,
    body_text: variant === 'short' ? selected.short_body_text : selected.body_text,
    body_html: variant === 'short' ? selected.short_body_html ?? null : selected.body_html ?? null,
    attachments: [],
  };
}

function mockSignedBody(scope: Payload) {
  const resolved = resolveMockSignature(scope);
  const body = (scope.body as string) ?? '';
  const bodyHtml = (scope.body_html as string | null) ?? null;
  if (!resolved) return { body, bodyHtml };
  const text = (scope.signature_override_text as string | null) ?? resolved.body_text;
  const html = (scope.signature_override_html as string | null) ?? resolved.body_html;
  const parts = splitComposerTextHistory(body);
  const signed = text.trim() ? `${parts.writing.trimEnd()}\n\n-- \n${text}` : parts.writing;
  const htmlParts = bodyHtml === null ? null : splitComposerHtmlHistory(bodyHtml);
  return {
    body: joinComposerTextHistory(signed, parts.history),
    bodyHtml: htmlParts ? `${htmlParts.writing}<div data-satchel-signature="${resolved.signature_id}">${html ?? text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/\n/g, '<br>')}</div>${htmlParts.history}` : null,
  };
}

function seedMeasurementThreads() {
  const longCount = searchNumber('mockLongThread');
  const now = Date.now();
  const people = [
    { name: 'Sarah Kim', email: 'sarah@app.io' },
    { name: 'Tom', email: 'tom@satchel.dev' },
    { name: 'Jonas Weber', email: 'jonas@partner.example' },
  ];
  if (searchNumber('mockHtmlOnlyPrint', 1)) {
    const list = messages['th-1'];
    const first = list?.[0];
    const thread = threads.find(thread => thread.id === 'th-1');
    if (first && thread) {
      list.unshift({
        ...first,
        id: 'm-print-html',
        timestamp: new Date(Date.parse(first.timestamp) - 60_000).toISOString(),
        bodyText: '',
        bodyHtml: '<p>Full text of the first reply, stored only as HTML.</p>',
        attachments: [],
      });
      thread.messageCount += 1;
    }
  }
  if (longCount > 0) {
    const id = 'th-long';
    const list: Message[] = Array.from({ length: longCount }, (_, index) => {
      const from = people[index % people.length]!;
      const paragraphs = Array.from({ length: 6 }, (_unused, line) =>
        `<p>Reply ${index + 1}, paragraph ${line + 1}: the rollout plan for the payment `
        + 'service needs another look before Friday. Please check the numbers in the table below.</p>').join('');
      return {
        id: `m-long-${index + 1}`,
        threadId: id,
        from,
        to: [people[(index + 1) % people.length]!],
        subject: 'Rollout plan for the payment service',
        bodyText: `Reply ${index + 1}: the rollout plan for the payment service needs another look before Friday.`,
        bodyHtml: `<div>${paragraphs}<table><tr><td>Region</td><td>Share</td></tr>`
          + `<tr><td>EU</td><td>${index % 100}%</td></tr></table></div>`,
        timestamp: new Date(now - (longCount - index) * 15 * 60_000).toISOString(),
        isRead: true,
        attachments: [],
      };
    });
    messages[id] = list;
    threads.push({
      id,
      accountId: 'acc-work',
      subject: 'Rollout plan for the payment service',
      participants: people,
      snippet: list.at(-1)!.bodyText,
      lastMessageAt: new Date(now - 60_000).toISOString(),
      lastMessageAtMs: now - 60_000,
      messageCount: longCount,
      unreadCount: 0,
      hasAttachments: false,
      workflowState: 'inbox',
      priority: 1,
      mailboxNames: ['INBOX'],
    });
  }
  const extraCount = searchNumber('mockExtraThreads', 20_000);
  for (let index = 0; index < extraCount; index += 1) {
    const id = `th-extra-${index + 1}`;
    const at = now - (2 + index) * 60 * 60_000;
    const from = people[index % 2 === 0 ? 0 : 2]!;
    messages[id] = [1, 2, 3].map((position) => ({
      id: `m-extra-${index + 1}-${position}`,
      threadId: id,
      from,
      to: [people[1]!],
      subject: `Status update ${index + 1}`,
      bodyText: `Update ${index + 1}.${position}`,
      bodyHtml: `<p>Update ${index + 1}.${position}: numbers attached.</p>`,
      timestamp: new Date(at - (3 - position) * 60_000).toISOString(),
      isRead: position < 3,
      attachments: [],
    }));
    threads.push({
      id,
      accountId: 'acc-work',
      subject: `Status update ${index + 1}`,
      participants: [from],
      snippet: `Update ${index + 1}.3`,
      lastMessageAt: new Date(at).toISOString(),
      lastMessageAtMs: at,
      messageCount: 3,
      unreadCount: 1,
      hasAttachments: false,
      // Done keeps them in one flat, dated list instead of the Inbox buckets.
      workflowState: 'done',
      senderKnown: true,
      priority: 1,
      mailboxNames: ['INBOX'],
    });
  }
}
seedMeasurementThreads();

// Ingest touches senders and To/Cc recipients in the same contact table.
const contacts: BackendContact[] = [];
for (const message of Object.values(messages).flat().filter((message) => !message.isDraft)) {
  const account = accounts.find((item) => item.email.trim().toLowerCase() === message.from.email.trim().toLowerCase());
  const sender = { ...message.from, name: account?.displayName || message.from.name };
  for (const person of [sender, ...[...message.to, ...(message.cc ?? [])].map((recipient) => ({ ...recipient, name: '' }))]) {
    const email = person.email.trim().toLowerCase();
    if (!isContactEmail(email)) continue;
    const existing = contacts.find((contact) => contact.email === email);
    if (existing) {
      existing.frequency += 1;
      if (!existing.display_name) existing.display_name = cleanContactName(person.name) || null;
      if (!existing.last_contacted || message.timestamp > existing.last_contacted) existing.last_contacted = message.timestamp;
    } else {
      contacts.push({
        id: `contact-${email}`, email, display_name: cleanContactName(person.name) || null,
        avatar_url: null, avatar_source: null, avatar_locked: 0, avatar_updated_at: null,
        frequency: 1, last_contacted: message.timestamp, notes: null,
        created_at: message.timestamp, updated_at: message.timestamp,
      });
    }
  }
}
function sortedContacts() {
  return [...contacts].sort((left, right) => right.frequency - left.frequency
    || (right.last_contacted ?? right.created_at).localeCompare(left.last_contacted ?? left.created_at)
    || left.email.localeCompare(right.email));
}

/** Commands answered so far, by name. Read by the reader's measurement script. */
const commandCounts: Record<string, number> = {};
if (typeof window !== 'undefined') {
  (window as typeof window & { __satchelMockCommands?: Record<string, number> })
    .__satchelMockCommands = commandCounts;
}

const drafts: BackendDraft[] = mockDrafts.map((draft) => ({ ...draft, revision: draft.revision ?? 0 }));
const queuedDrafts = new Map<string, BackendDraft>();
// `?mockPop3` adds an account without server folders, with a draft saved on this device.
if (typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mockPop3')) {
  accounts.push({ ...accounts[0]!, id: 'acc-pop3', displayName: 'Old mail', email: 'tom@pop.example', provider: 'pop3' });
  drafts.push({ id: 'dr-pop3', account_id: 'acc-pop3', to: ['anna@example.net'], cc: [], bcc: [],
    subject: 'Allotment rota for May', body: 'I can take the first two weekends.', revision: 0,
    updated_at: new Date(Date.now() - 3_600_000).toISOString() });
}
for (const item of outbox.filter((entry) => entry.status === 'scheduled')) {
  const draft = drafts.find((entry) => entry.account_id === item.account_id && entry.subject === item.subject);
  if (draft) queuedDrafts.set(item.id, { ...draft });
}
const topics: BackendTopic[] = mockTopics.map((topic) => ({ ...topic }));
const topicTimeline: Record<string, BackendTopicTimelineItem[]> = Object.fromEntries(Object.entries(mockTopicTimeline).map(([id, rows]) => [id, rows.map((row) => ({ ...row }))]));
const topicLinks: { topic_id: string; item_type: string; item_id: string }[] = Object.entries(topicTimeline)
  .flatMap(([topicId, rows]) => rows.filter((row) => row.item_type !== 'note').map((row) => ({
    topic_id: topicId, item_type: row.item_type, item_id: row.item_id,
  })));
const topicVersions = new Map<string, string>();
const removedTopicItems = new Map<string, BackendTopicTimelineItem>();
function topicLinkKey(topicId: string, itemType: string, itemId: string): string {
  return JSON.stringify([topicId, itemType, itemId]);
}

function changeTopicLink(topicId: string, itemType: string, itemId: string, present: boolean, addedBy = 'user', restore = false) {
  const topic = topics.find((topic) => topic.id === topicId);
  if (!topic) throw new Error('topic not found');
  const index = topicLinks.findIndex((link) => link.topic_id === topicId && link.item_type === itemType && link.item_id === itemId);
  if ((index >= 0) === present) return null;
  const key = topicLinkKey(topicId, itemType, itemId);
  const rows = topicTimeline[topicId] ?? [];
  if (present) {
    topicLinks.push({ topic_id: topicId, item_type: itemType, item_id: itemId });
    // Events are memberships but are rendered separately, like Core's timeline.
    if (itemType === 'thread' || itemType === 'message') {
      const message = itemType === 'message' ? Object.values(messages).flat().find((m) => m.id === itemId) : undefined;
      const thread = findThread(message?.threadId ?? itemId);
      if (thread || message) {
        const now = new Date().toISOString();
        const original = restore ? removedTopicItems.get(key) : undefined;
        rows.push(original ?? {
          item_type: itemType, item_id: itemId, thread_id: message?.threadId ?? itemId,
          title: message?.subject ?? thread!.subject, snippet: message?.bodyText ?? thread!.snippet,
          content: null, from_address: message?.from.email ?? thread?.participants[0]?.email ?? null,
          sort_date: message?.timestamp ?? thread!.lastMessageAt, added_at: now, added_by: addedBy,
          message_count: itemType === 'message' ? 1 : thread!.messageCount,
          unread_count: message ? Number(!message.isRead) : thread!.unreadCount,
        });
      }
    }
    topic.item_count++;
  } else {
    topicLinks.splice(index, 1);
    const row = rows.find((row) => row.item_type === itemType && row.item_id === itemId);
    if (row) removedTopicItems.set(key, row);
    topic.item_count = Math.max(0, topic.item_count - 1);
  }
  topicTimeline[topicId] = (present ? rows : rows.filter((row) => row.item_type !== itemType || row.item_id !== itemId))
    .sort((a, b) => b.sort_date.localeCompare(a.sort_date));
  const revision = crypto.randomUUID();
  topicVersions.set(key, revision);
  return { item_id: itemId, revision };
}

function draftFromInput(scope: Record<string, unknown>): BackendDraft {
  return {
    ...scope,
    id: (scope.id as string | null) ?? nextId('draft'),
    account_id: scope.account_id as string, thread_id: (scope.thread_id as string | null) ?? null,
    to: (scope.to as string[] | undefined) ?? [], cc: (scope.cc as string[] | undefined) ?? [], bcc: (scope.bcc as string[] | undefined) ?? [],
    subject: (scope.subject as string | undefined) ?? '', body: (scope.body as string | undefined) ?? '',
    body_html: (scope.body_html as string | null) ?? null, scheduled_for: (scope.scheduled_for as string | null) ?? null,
    attachments: (scope.attachments as BackendDraft['attachments']) ?? [], updated_at: new Date().toISOString(),
  };
}

/**
 * A draft that belongs to a thread is also a message in it, as in the
 * database. Deleting the draft takes the message out of the thread; saving it
 * again (an undo) puts it back where it was.
 */
const removedDraftMessages = new Map<string, Message>();

function syncDraftMessage(draft: BackendDraft) {
  const threadId = draft.thread_id;
  if (!threadId) return;
  const list = messages[threadId] ?? [];
  const current = list.find((message) => message.id === draft.id) ?? removedDraftMessages.get(draft.id);
  if (!current) return;
  removedDraftMessages.delete(draft.id);
  const updated = { ...current, bodyText: draft.body, timestamp: draft.updated_at };
  messages[threadId] = [...list.filter((message) => message.id !== draft.id), updated];
}

function removeDraftMessage(id: string) {
  for (const [threadId, list] of Object.entries(messages)) {
    const message = list.find((entry) => entry.id === id && entry.isDraft);
    if (!message) continue;
    removedDraftMessages.set(id, message);
    messages[threadId] = list.filter((entry) => entry !== message);
  }
}

/**
 * Threads a new mail's draft was filed in when it was saved, as the core does
 * (`own_draft_thread`): every list is a list of threads, and a draft without
 * one would be in none of them.
 */
const ownDraftThreads = new Set<string>();

function dropOwnDraftThread(threadId: string | null | undefined) {
  if (!threadId || !ownDraftThreads.has(threadId) || (messages[threadId]?.length ?? 0) > 0) return;
  ownDraftThreads.delete(threadId);
  delete messages[threadId];
  const index = threads.findIndex((thread) => thread.id === threadId);
  if (index >= 0) threads.splice(index, 1);
}

function fileDraftInThread(named: BackendDraft): BackendDraft {
  // A conversation that is gone is no conversation to answer.
  const draft = named.thread_id && !findThread(named.thread_id) ? { ...named, thread_id: null } : named;
  const previous = drafts.find((entry) => entry.id === draft.id)?.thread_id ?? null;
  const leave = (threadId: string | null) => {
    if (!threadId || threadId === draft.thread_id) return;
    const list = messages[threadId];
    if (list) messages[threadId] = list.filter((message) => message.id !== draft.id);
    dropOwnDraftThread(threadId);
  };
  if (draft.thread_id) {
    leave(previous);
    return draft;
  }
  const kept = previous && ownDraftThreads.has(previous) && findThread(previous)?.accountId === draft.account_id
    ? previous
    : null;
  leave(previous && previous !== kept ? previous : null);
  const threadId = kept ?? nextId('th-draft');
  const account = accounts.find((entry) => entry.id === draft.account_id);
  const from = { name: draft.from_name || account?.displayName || '', email: draft.from_address || account?.email || '' };
  const at = draft.updated_at;
  messages[threadId] = [{
    id: draft.id, threadId, from,
    to: draft.to.map((email) => ({ name: email, email })),
    cc: draft.cc.map((email) => ({ name: email, email })),
    subject: draft.subject, bodyText: draft.body, bodyHtml: draft.body_html ?? undefined,
    timestamp: at, isRead: true, isDraft: true, attachments: [],
  }];
  const fields = {
    subject: draft.subject, snippet: draft.body.slice(0, 180), lastMessageAt: at, sortDate: at,
    lastMessageAtMs: Date.parse(at), hasDraft: true, draftSnippet: draft.body.slice(0, 180),
  };
  const thread = findThread(threadId);
  if (thread) Object.assign(thread, fields);
  else {
    threads.push({
      id: threadId, accountId: draft.account_id, participants: [from], messageCount: 1, unreadCount: 0,
      hasAttachments: false, workflowState: 'inbox', priority: 0, mailboxNames: ['Drafts'], ...fields,
    });
  }
  ownDraftThreads.add(threadId);
  return { ...draft, thread_id: threadId };
}

function putDraft(draft: BackendDraft) {
  const index = drafts.findIndex((entry) => entry.id === draft.id);
  const revision = (index >= 0 ? drafts[index]!.revision ?? 0 : 0) + 1;
  const stored = { ...fileDraftInThread(draft), revision };
  if (index >= 0) drafts.splice(index, 1, stored);
  else drafts.unshift(stored);
  syncDraftMessage(stored);
  return { ...stored };
}

function assertDraftRevision(id: unknown, expected: unknown) {
  if (typeof id !== 'string' || typeof expected !== 'number') return;
  const current = drafts.find((entry) => entry.id === id);
  if (!current) throw new Error('backend.errors.draftGoneElsewhere');
  if ((current.revision ?? 0) !== expected) throw new Error('backend.errors.draftChangedElsewhere');
}

function assertDraftNotQueued(id: unknown) {
  for (const [queuedId, draft] of queuedDrafts) {
    if (draft.id !== id) continue;
    const item = outbox.find((entry) => entry.id === queuedId);
    if (item?.status !== 'failed') throw new Error('backend.errors.draftSendPending');
    outbox.splice(outbox.indexOf(item), 1);
    queuedDrafts.delete(queuedId);
  }
}

function takeQueuedDraft(id: string): BackendDraft {
  const index = outbox.findIndex((item) => item.id === id && ['pending', 'scheduled', 'failed'].includes(item.status));
  const draft = queuedDrafts.get(id);
  if (index < 0 || !draft) throw new Error('backend.errors.outboxActionCannotBeDiscarded');
  outbox.splice(index, 1);
  queuedDrafts.delete(id);
  return putDraft({ ...draft, scheduled_for: null });
}

const calendarEvents: BackendCalendarEvent[] = mockCalendarEvents.map((event) => ({ ...event }));
const calendarInvites: BackendCalendarInvite[] = mockCalendarInvites.map((invite) => ({ ...invite }));
const calendarSources: BackendCalendarSource[] = mockCalendarSources.map((source) => ({ ...source }));
// Feeds and webhooks start empty, as on a fresh install.
const webhooks: BackendWebhook[] = [];
const webhookDeliveries = new Map<string, BackendWebhookDelivery[]>();

/*
 * Feeds are accounts of kind `rss`, like the backend keeps them. The mock
 * fetches nothing: every feed "serves" the same dated articles, newest first.
 * The first poll takes the newest, each later one the next, as a feed that
 * keeps publishing would.
 */
interface MockFeedState {
  poll_minutes: number;
  notify: boolean;
  deliver_to_inbox: boolean;
  paused: boolean;
  /** The origin allowed on the local network, as `accounts.feed_local_origin`. */
  local_origin: string | null;
  last_sync_at: string | null;
  last_sync_error: string | null;
  taken: number;
}
const feedStates = new Map<string, MockFeedState>();
const FEED_ARTICLES = [
  'Release notes for version 2.4', 'Why we rewrote the sync engine', 'Keyboard shortcuts you may have missed',
  'A year of local-first mail', 'Notes from the offline-first meetup', 'Monthly changelog',
];

function feedHost(url: string): string {
  try { return new URL(url).hostname; } catch { return url; }
}

/** Where a fetch ends up. A `.local` name stands for one that resolves locally. */
function feedNetwork(url: string): FeedAddress {
  const address = checkFeedAddress(url);
  return address === 'public' && feedHost(url).replace(/\.$/, '').endsWith('.local') ? 'local' : address;
}

/** The permission a confirmation gives for `url`: none unless it names its origin. */
function mockConfirmedOrigin(url: string, confirmed: string | null | undefined): string | null {
  const origin = feedOrigin(url);
  return origin === confirmed ? origin : null;
}

/** The errors of one fetch of `url`, with the local origin the feed is allowed to read. */
function mockCheckFeedFetch(url: string, localOrigin: string | null): void {
  const network = feedNetwork(url);
  if (network === 'rejected') throw new Error('backend.errors.feedTargetRejected');
  if (network === 'local' && (localOrigin === null || localOrigin !== feedOrigin(url))) {
    throw new Error('backend.errors.feedLocalNetworkRequired');
  }
}

function feedAccount(id: string): Account | undefined {
  return accounts.find((account) => account.id === id && account.kind === 'rss');
}

function mockIngestFeedItem(accountId: string, index: number): boolean {
  const account = feedAccount(accountId);
  const state = feedStates.get(accountId);
  // A host with "quiet" in its name serves a valid feed with no entries yet.
  if (!account || !state || index >= FEED_ARTICLES.length || feedHost(account.email).includes('quiet')) return false;
  const title = FEED_ARTICLES[index]!;
  const when = new Date(Date.now() - (index * 5 + 1) * 3_600_000).toISOString();
  const threadId = `th-${accountId}-${index}`;
  const url = `${account.email.replace(/\/[^/]*$/, '')}/posts/${index + 1}`;
  const html = `<p>${title}: the short version.</p><p>Read the <a href="${url}">full article</a> for details.</p>`;
  const author = { name: account.displayName, email: `rss:${accountId}` };
  threads.push({
    id: threadId, accountId, subject: title, participants: [author],
    snippet: `${title}: the short version.`, lastMessageAt: when, sortDate: when,
    lastMessageAtMs: Date.parse(when), messageCount: 1, unreadCount: 1, hasAttachments: false,
    workflowState: 'inbox', priority: 0,
    mailboxNames: ['Feed'], category: 'updates',
  });
  messages[threadId] = [{
    id: `m-${threadId}`, threadId, from: author, to: [], subject: title,
    bodyText: `${title}: the short version.\nRead the full article for details.`, bodyHtml: html,
    timestamp: when, isRead: false, attachments: [],
    sourcePayload: { kind: 'rss', level: 'info', url },
  }];
  state.taken = Math.max(state.taken, index + 1);
  return true;
}

/** A feed's own folder is never the Inbox by name; its delivery choice decides. */
function threadInInbox(thread: Thread): boolean {
  const feed = feedStates.get(thread.accountId);
  if (feed) return feed.deliver_to_inbox;
  return (thread.mailboxNames ?? []).some((folder) => folder.toLowerCase() === 'inbox');
}

/** Like the backend: a failed poll is recorded on the feed and then reported. */
function mockPollFeed(accountId: string): number {
  const state = feedStates.get(accountId);
  const account = feedAccount(accountId);
  if (!state || !account) throw new Error('rss source not found');
  state.last_sync_at = new Date().toISOString();
  try {
    mockCheckFeedFetch(account.email, state.local_origin);
  } catch (error) {
    state.last_sync_error = (error as Error).message;
    throw error;
  }
  if (feedHost(account.email).includes('broken')) {
    const failure = JSON.stringify({ key: 'backend.errors.feedHttpStatus', params: { status: 404 } });
    state.last_sync_error = failure;
    throw new Error(failure);
  }
  state.last_sync_error = null;
  return mockIngestFeedItem(accountId, state.taken) ? 1 : 0;
}

function sourceDto(account: Account): BackendSource {
  const state = feedStates.get(account.id)!;
  const own = threads.filter((thread) => thread.accountId === account.id);
  return {
    id: account.id, display_name: account.displayName, identity: account.email, kind: account.kind,
    provider: account.provider, color: account.color, poll_minutes: state.poll_minutes, notify: state.notify,
    deliver_to_inbox: state.deliver_to_inbox, paused: state.paused, last_sync_at: state.last_sync_at,
    allow_local_network: state.local_origin !== null && state.local_origin === feedOrigin(account.email),
    last_sync_error: state.last_sync_error, last_sync_error_at: state.last_sync_error ? state.last_sync_at : null,
    unread_count: own.filter((thread) => ['inbox', 'todo'].includes(thread.workflowState) && thread.unreadCount > 0).length,
    item_count: own.length,
  };
}

function mockFeedPreview(url: string, confirmed: string | null): BackendFeedPreview {
  const origin = mockConfirmedOrigin(url, confirmed);
  mockCheckFeedFetch(url, origin);
  const host = feedHost(url);
  if (host.includes('broken')) throw new Error(JSON.stringify({ key: 'backend.errors.feedHttpStatus', params: { status: 404 } }));
  if (host.includes('nofeed')) throw new Error('backend.errors.feedNotAFeed');
  const isFeed = /\.(xml|rss|atom)$|\/(feed|rss|atom)\/?$/.test(new URL(url).pathname);
  return {
    feed_url: isFeed ? url : `${new URL(url).origin}/feed.xml`,
    title: `${host} blog`,
    local_network_origin: feedNetwork(url) === 'local' ? origin : null,
    items: (host.includes('quiet') ? [] : FEED_ARTICLES.slice(0, 5)).map((title, index) => ({
      title, url: `${new URL(url).origin}/posts/${index + 1}`,
      published: new Date(Date.now() - (index * 5 + 1) * 3_600_000).toISOString(),
    })),
  };
}

function webhookUrlValid(raw: unknown): boolean {
  try {
    const url = new URL(String(raw));
    return url.protocol === 'https:' || (url.protocol === 'http:' && ['localhost', '127.0.0.1'].includes(url.hostname));
  } catch {
    return false;
  }
}
const senderPreferences = new Map<string, { category: string | null; isPriority: boolean }>();

/** Contents of the mock's text files, by attachment id (ASCII, for `btoa`). */
const MOCK_FILE_TEXT: Record<string, string> = {
  'a-1': 'POST /oauth/token 401\ninvalid_grant: refresh token rotated\nretry scheduled\n',
};

/** What `staging-logs.zip` holds: one of each row the archive list draws. */
const MOCK_ARCHIVE_ENTRIES = [
  { index: 0, name: 'logs/', size: 0, is_dir: true, encrypted: false, executable: false, double_extension: false, content: '' },
  { index: 1, name: 'logs/auth.log', size: 2_048, is_dir: false, encrypted: false, executable: false, double_extension: false, content: btoa('12:04:11 POST /oauth/token 500\n12:04:12 retrying with refreshed config\n') },
  { index: 2, name: 'logs/screenshot.png', size: 48_210, is_dir: false, encrypted: false, executable: false, double_extension: false, content: '' },
  { index: 3, name: 'secrets.txt', size: 512, is_dir: false, encrypted: true, executable: false, double_extension: false, content: '' },
  { index: 4, name: 'fix-login.pdf.exe', size: 913_408, is_dir: false, encrypted: false, executable: true, double_extension: true, content: '' },
];

/**
 * A 336x208 sketch of a login page under an error banner, about 800 bytes.
 * Every image attachment in the demo mailbox thumbnails from it, so it has to
 * read as a screenshot; a flat swatch made the card look broken.
 */
const MOCK_PNG_BASE64 =
  'iVBORw0KGgoAAAANSUhEUgAAAVAAAADQBAMAAACjASSGAAAAKlBMVEX////09vjs7/P94uDe4ufc4efW2+H0v0+qsbphxVQX' +
  'cH/sal7WRUE0OkLa/vY3AAACuElEQVR42u2dMU5bQRCGx46xiCUk06PIMhfgBMgFB6AJDc2rnDYlJUegdvUaGtJwAAofIQdI' +
  'kE8AlixZkbHsFCslSCD8dmc9b5/ft9Ir8DDaj39mdnYXya/xVaoxmgIooIBGGa2Nv7EcW3CcFVS0PXQ/9R39azcTzs2zONB2' +
  'JkMRafakLyKtwas/cGkT2aU6R8dGOTguBJq5pyciPZGBuIeqrwFo7p6JiExcuowrp6hVsg4KgS5yGYnIaiKPbol/8OgINo2n' +
  'sXE/mkhn2ixY64yqBxTQXQJt9FEUUEABBRRQQLdxBHin63b10z4bKBqDUw7J0f+jG2XeLopWsOpF5PPNx/ZvqSh6o7TTmSoL' +
  '+l1pNzmFHkaZdz0l9JUDnUaZd4qi4WUQZz8a0ELXzxQToIACmugOX3udvprYgPYftOqc+pMG/LOh+Usfxy8WOXqkT7hlz0DR' +
  'CIKGSLrDy9NRjGn9Y8+CDyiggO7S7smN3x/YZifpKHoQbDQG/amwUkyVBj1RWE1BZ8FG6+XpmBwFFFBAAQUUUEAT2JTsX4d4' +
  'Xdkrem3oRY4mBWoc+vBi+nNF6Gu6jko78/cZlQDavvzh7zQclRD6eyMfLehliNNLRtUDCiig2wa9DXHay0tQ9NzIR9tCF7cV' +
  '6fWyGFFMgAIKaIpnJu6eyNHUQY1Dz90T66j/4O4pdujvjXy0oNw9AQoooImCcvcUu4Vy90TVAwoooIACCmgdQRWbkk7A3vKi' +
  'DEVzIx8taMfMSQmaG3pR9WlV/Zsxf3OIuktT0azAJ3SmnQTNI67vWy2mzh2hrwVoZuilAp2bOWlDn1kKqqn6+QXFBCiggAIK' +
  'KKCA1g70k/dXh8+eYhzV1oT+31gNIkx7ahD6GLH3j3xI6FfqlzO2/AUNe31cGd+Ry3vuAAUUUEABBRRQQAEFtMD4C4tNcaDi' +
  'eAAwAAAAAElFTkSuQmCC';

let sequence = 0;
function nextId(prefix: string): string {
  sequence += 1;
  return `${prefix}-mock-${sequence}`;
}

/* -------------------------------------------------------------------------- */
/* Forced failures                                                            */
/* -------------------------------------------------------------------------- */

/**
 * `?backendFailure=send_message,cancel_outbox_action` makes those commands
 * reject with a backend-shaped error.
 *
 * This is the negative half of the send coverage: a test that only asserts the
 * happy path cannot tell a call that happened from a call that was skipped.
 * With the switch on, the same test must see the failure surface in the UI.
 */
function forcedFailures(): Set<string> {
  if (typeof window === 'undefined') return new Set();
  const raw = new URLSearchParams(window.location.search).get('backendFailure');
  return new Set((raw ?? '').split(',').map((value) => value.trim()).filter(Boolean));
}

/* -------------------------------------------------------------------------- */
/* DTO conversion                                                             */
/* -------------------------------------------------------------------------- */

function threadDrafts(threadId: string): Message[] {
  return (messages[threadId] ?? []).filter((message) => message.isDraft);
}

function threadDto(thread: Thread) {
  return {
    id: thread.id,
    account_id: thread.accountId,
    subject: thread.subject,
    normalized_subject: splitSubjectPrefixes(thread.subject).base.replace(/\s+/g, ' '),
    snippet: thread.snippet,
    last_message_date: thread.lastMessageAt,
    sort_date: thread.sortDate ?? thread.lastMessageAt,
    message_count: thread.messageCount,
    workflow_state: thread.workflowState,
    unread_count: thread.unreadCount,
    has_attachments: thread.hasAttachments,
    // As the core reads them: from the thread's unsent draft messages, so a
    // draft saved, resumed or discarded here shows in the row like it would.
    has_draft: Boolean(thread.hasDraft) || threadDrafts(thread.id).length > 0,
    draft_snippet: thread.draftSnippet ?? (threadDrafts(thread.id).at(-1)?.bodyText.slice(0, 180) || null),
    priority: thread.priority,
    board_position: thread.boardPosition ?? null,
    assignee: thread.assignee ?? null,
    shared_with: thread.sharedWith ?? [],
    participants: JSON.stringify(thread.participants),
    sent_participants: thread.sentParticipants
      ? JSON.stringify(thread.sentParticipants)
      : undefined,
    mailbox_names: JSON.stringify(thread.mailboxNames ?? []),
    category: thread.category ?? null,
    smart_bucket: classifySmartBucket(thread),
    is_muted: Boolean(thread.isMuted),
    is_starred: Boolean(thread.isStarred),
    snooze_until: thread.snoozeUntil ?? null,
    workflow_changed_at: thread.workflowChangedAt ?? null,
    sender_known: Boolean(thread.senderKnown),
    has_invite: Boolean(thread.hasInvite),
    invite_status: thread.inviteStatus ?? null,
    invite_cancelled: Boolean(thread.inviteCancelled),
    likely_spam: Boolean(thread.likelySpam),
    spam_moved: Boolean(thread.spamMoved),
  };
}

function accountDto(account: Account) {
  return {
    id: account.id,
    display_name: account.senderName ?? account.displayName,
    label: account.label ?? null,
    email: account.email,
    provider: account.provider,
    kind: account.kind,
    color: account.color,
    last_oauth_error: account.lastOauthError ?? null,
    last_oauth_error_at: account.lastOauthErrorAt ?? null,
    last_sync_at: account.lastSyncAt ?? null,
    sync_status: account.syncStatus ?? null,
    last_sync_error: account.lastSyncError ?? null,
    last_sync_error_at: account.lastSyncErrorAt ?? null,
    sync_progress_json: account.syncProgressJson ?? null,
    avatar: account.avatar ?? null,
    oauth_scopes: oauthScopes.get(account.id) ?? null,
    dismissed_permissions: dismissedPermissions.get(account.id) ?? [],
  };
}

function messageDto(message: Message): BackendMessage {
  return {
    id: message.id,
    thread_id: message.threadId,
    subject: message.subject,
    snippet: message.bodyText.slice(0, 180),
    from_address: message.from.email,
    from_name: message.from.name,
    to_addresses: message.to.map((p) => p.email),
    cc_addresses: (message.cc ?? []).map((p) => p.email),
    reply_to: message.replyTo ?? null,
    date: message.timestamp,
    // Like `list_messages_preview`: no body; `list_message_bodies` brings it.
    body_text: message.bodyText.slice(0, 180),
    body_segments: null,
    body_provenance: null,
    body_html: null,
    body_loaded: false,
    is_read: message.isRead,
    is_draft: Boolean(message.isDraft),
    // Like the backend preview: the unsubscribe headers travel with the body.
    list_unsubscribe: null,
    list_unsubscribe_post: null,
    auth_spf: message.authSpf ?? null,
    auth_dkim: message.authDkim ?? null,
    auth_dmarc: message.authDmarc ?? null,
    // Like the backend preview: the payload arrives with the body, only its kind travels here.
    source_payload: null,
    source_kind: message.sourcePayload?.kind ?? null,
  };
}

function hasCachedBody(message: Message): boolean {
  return Boolean(message.bodyText.trim() || message.bodyHtml?.trim());
}

function messageBodyDto(message: Message): BackendMessageBody {
  return {
    id: message.id,
    snippet: message.bodyText.slice(0, 180),
    body_text: message.bodyText,
    body_segments: message.bodySegments ?? null,
    body_provenance: message.bodyProvenance ?? null,
    body_html: message.bodyHtml ?? null,
    body_loaded: hasCachedBody(message),
    list_unsubscribe: message.listUnsubscribe ?? null,
    list_unsubscribe_post: message.listUnsubscribePost ?? null,
    auth_spf: message.authSpf ?? null,
    auth_dkim: message.authDkim ?? null,
    auth_dmarc: message.authDmarc ?? null,
    source_payload: message.sourcePayload ? JSON.stringify(message.sourcePayload) : null,
  };
}

/** Provider fixtures retain their bodies independently of the local cache. */
const serverMessages: Array<{ accountId: string; remoteId: string; message: Message; thread: Thread }> = [];
if (typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mockServerSearch')) {
  const baseThread = threads[0]!;
  const baseMessage = messages[baseThread.id]![0]!;
  accounts[0]!.provider = 'gmail';
  accounts.push({ ...accounts[0]!, id: 'acc-server-other', email: 'other@example.com', provider: 'outlook' });
  for (const accountId of [accounts[0]!.id, 'acc-server-other']) {
    for (const retained of [true, false]) {
      const thread = { ...baseThread, id: `th-server-${accountId}-${retained}`, accountId, messageCount: 1, unreadCount: 0 };
      const message = {
        ...baseMessage, id: `m-server-${accountId}-${retained}`, threadId: thread.id,
        subject: 'Provider fixture', bodyText: 'Server search needle', bodyHtml: undefined, isRead: true,
      };
      serverMessages.push({ accountId, remoteId: retained ? 'shared-remote' : 'server-only', message, thread });
      if (retained) {
        threads.push({ ...thread });
        messages[thread.id] = [{ ...message, bodyText: '' }];
      }
    }
  }
}

function restoreServerBody(message: Message): boolean {
  if (hasCachedBody(message)) return false;
  const remote = serverMessages.find(entry => entry.message.id === message.id);
  if (!remote) throw new Error('message body not available remotely');
  message.bodyText = remote.message.bodyText;
  message.bodyHtml = remote.message.bodyHtml;
  return true;
}


/* OpenPGP keys: the pane's operations work on this list, like the backend's table. */
interface MockPgpKey {
  id: string; label: string; key_type: 'private' | 'public'; fingerprint: string;
  user_ids: string[];
  /** What protects the secret key itself; empty for an unprotected one. */
  protection: string;
  /** The passphrase saved in the profile, if the user chose to keep one. */
  stored: string | null;
  can_encrypt: boolean; is_expired: boolean; created_at: string;
}
const pgpKeys: MockPgpKey[] = [];
const pgpUnlocked = new Set<string>();
const pgpDefaults = new Map<string, string>();

function mockFingerprint(seed: string): string {
  let hash = 0x811c9dc5;
  let out = '';
  for (let round = 0; out.length < 40; round += 1) {
    for (const char of `${seed}:${round}`) hash = Math.imul(hash ^ char.charCodeAt(0), 0x01000193) >>> 0;
    out += hash.toString(16).padStart(8, '0');
  }
  return out.slice(0, 40).toUpperCase();
}

/** Mock addresses are plain ASCII, so the identity is the lowercase address; production parses and applies IDNA. */
function mockIdentity(address: string): string {
  return address.trim().toLowerCase();
}

/** The mock's user IDs are `Name <address>`. */
function mockMailboxes(userIds: string[]): string[] {
  const out: string[] = [];
  for (const userId of userIds) {
    const address = /<([^<>]+)>/.exec(userId)?.[1] ?? (userId.includes('@') ? userId : '');
    const mailbox = address ? mockIdentity(address) : '';
    if (mailbox && !out.includes(mailbox)) out.push(mailbox);
  }
  return out;
}

function pgpKeyDto(key: MockPgpKey) {
  return {
    id: key.id, label: key.label, key_type: key.key_type, fingerprint: key.fingerprint,
    user_ids: key.user_ids, mailboxes: mockMailboxes(key.user_ids), has_passphrase: key.stored !== null, is_unlocked: pgpUnlocked.has(key.id),
    is_expired: key.is_expired, can_encrypt: key.can_encrypt, can_sign: key.key_type === 'private',
    created_at: key.created_at, updated_at: key.created_at,
  };
}

/** `btoa` only takes Latin-1; user IDs are UTF-8. */
function utf8ToBase64(text: string): string {
  return btoa(Array.from(new TextEncoder().encode(text), (byte) => String.fromCharCode(byte)).join(''));
}

function mockPublicBlock(key: Pick<MockPgpKey, 'fingerprint' | 'user_ids'>): string {
  return `-----BEGIN PGP PUBLIC KEY BLOCK-----\n\n${utf8ToBase64(`${key.fingerprint} ${key.user_ids.join(',')}`)}\n-----END PGP PUBLIC KEY BLOCK-----\n`;
}

/** Blocks the mock recognises: `Comment: uid=`, `passphrase=`, `signing-only` and `expired` lines carry what a real key holds inside. */
function parseMockPgpBlocks(bundle: string): Omit<MockPgpKey, 'id' | 'label' | 'created_at' | 'stored'>[] {
  const blocks: Omit<MockPgpKey, 'id' | 'label' | 'created_at' | 'stored'>[] = [];
  const pattern = /-----BEGIN PGP (PUBLIC|PRIVATE) KEY BLOCK-----([\s\S]*?)-----END PGP \1 KEY BLOCK-----/g;
  for (const match of bundle.matchAll(pattern)) {
    const body = match[2] ?? '';
    const uid = /Comment:\s*uid=(.+)/.exec(body)?.[1]?.trim();
    const protection = /Comment:\s*passphrase=(.+)/.exec(body)?.[1]?.trim() ?? '';
    blocks.push({
      key_type: match[1] === 'PRIVATE' ? 'private' : 'public',
      fingerprint: mockFingerprint(match[0]),
      user_ids: uid ? [uid] : [],
      protection,
      can_encrypt: !/Comment:\s*signing-only/.test(body),
      is_expired: /Comment:\s*expired/.test(body),
    });
  }
  return blocks;
}

/* -------------------------------------------------------------------------- */
/* Helpers                                                                    */
/* -------------------------------------------------------------------------- */

function input(payload: Payload): Payload {
  return (payload.input as Payload | undefined) ?? {};
}

function ids(payload: Payload, key = 'thread_ids'): string[] {
  return (input(payload)[key] as string[] | undefined) ?? [];
}

function findThread(threadId: string): Thread | undefined {
  return threads.find((thread) => thread.id === threadId);
}

// Only the latest explicit intent can own Undo, even when it reasserts a flag.
const readTokens = new WeakMap<Message, string>();
let nextReadToken = 0;

function changeRead(thread: Thread, isRead: boolean, receipt?: BackendReadUndoReceipt): BackendThreadReadResult {
  const rows = messages[thread.id] ?? [];
  let undo: BackendReadUndoReceipt | null = null;
  for (const message of rows) {
    if (message.isRead === isRead) {
      if (!receipt) readTokens.delete(message);
      continue;
    }
    if (receipt) {
      if (receipt.account_id !== thread.accountId || readTokens.get(message) !== receipt.token) continue;
      readTokens.delete(message);
    } else {
      undo ??= { thread_id: thread.id, account_id: thread.accountId, token: `read-${++nextReadToken}`, is_read: isRead };
      readTokens.set(message, undo.token);
    }
    message.isRead = isRead;
  }
  thread.unreadCount = rows.filter((message) => !message.isRead).length;
  return { thread_id: thread.id, unread_count: thread.unreadCount, undo };
}

/**
 * Whether a thread is in the list a request names — the contact, workflow
 * state and mailbox of `list_threads`, without account or bucket. The same
 * test narrows `search_message_hits` to a list, as `ThreadListScope` does.
 */
function inThreadList(thread: Thread, scope: Record<string, unknown>): boolean {
  const contact = String(scope.contact_email ?? '').toLowerCase();
  const mailbox = String(scope.mailbox_value ?? '');
  if (scope.workflow_state && !matchesWorkflowFilter(thread.workflowState, scope.workflow_state as WorkflowFilter)) return false;
  if (contact && !thread.participants.some(person => person.email.toLowerCase() === contact)) return false;
  const folders = thread.mailboxNames ?? [];
  if (scope.mailbox_kind === 'chat' && !chatThreads.has(thread.id)) return false;
  if (scope.mailbox_kind === 'folder' && mailbox && !folders.includes(mailbox)) return false;
  if (scope.mailbox_kind === 'section') {
    if (mailbox === 'feeds') {
      // Every feed's items awaiting triage, delivered to the Inbox or not.
      return ['inbox', 'todo'].includes(thread.workflowState)
        && accounts.some((account) => account.id === thread.accountId && account.kind === 'rss');
    }
    if (mailbox === 'inbox' && (!['inbox', 'todo'].includes(thread.workflowState) || !threadInInbox(thread))) return false;
    const patterns: Record<string, RegExp> = {
      archive: /archive|archiv/i, sent: /sent/i, drafts: /draft/i,
      trash: /trash|deleted/i, spam: /spam|junk/i,
      notifications: /notif|updates|forum/i, blocked: /blocked/i,
    };
    const pattern = patterns[mailbox];
    if (pattern && !folders.some(folder => pattern.test(folder))) return false;
  }
  return true;
}

/** What `matchesMockSearch` needs to know about one message. */
function mockSearchContext(message: Message, thread: Thread): MockSearchContext {
  const account = accounts.find(entry => entry.id === thread.accountId);
  // The unsubscribe host stands in for the `List-Id` the real store keeps.
  const listHost = message.listUnsubscribe?.match(/(?:https?:\/\/|mailto:[^@>]*@)([^/>?\s]+)/)?.[1];
  return {
    message, thread, listId: listHost?.toLowerCase(),
    accountText: `${account?.email ?? ''} ${account?.displayName ?? ''} ${account?.label ?? ''}`.toLowerCase(),
    inWorkflowFilter: (state, filter) => matchesWorkflowFilter(state as Thread['workflowState'], filter as WorkflowFilter),
  };
}

function byDateDesc(a: Thread, b: Thread): number {
  return new Date(b.lastMessageAt).getTime() - new Date(a.lastMessageAt).getTime();
}

/* -------------------------------------------------------------------------- */
/* Sender sweep                                                               */
/* -------------------------------------------------------------------------- */

interface MockSweepRule {
  id: string;
  account_id: string;
  sender_email: string;
  action: 'archive' | 'trash' | 'move';
  older_than_days: number | null;
  keep_latest: boolean;
  target_folder_id: string | null;
  target_folder_name: string | null;
  last_run_at: string | null;
  last_swept_count: number;
  created_at: string;
  updated_at: string;
}

const sweepRules: MockSweepRule[] = [];

/* Tasks, as `db::tasks` keeps them: a default local list that needs no
 * account, and one CalDAV VTODO list of the work account. Changes to the
 * remote list are marked pending until `sync_tasks` "pushes" them. */
function mockDay(offset: number): string {
  const date = new Date();
  date.setDate(date.getDate() + offset);
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`;
}
function mockAt(offsetDays: number, hour: number): string {
  const date = new Date();
  date.setDate(date.getDate() + offsetDays);
  date.setHours(hour, 0, 0, 0);
  return date.toISOString();
}
const MOCK_LOCAL_TASK_LIST = 'tasks-local-default';
const MOCK_CALDAV_TASK_LIST = 'tl-mock-caldav';
const taskLists: Array<Omit<BackendTaskList, 'open_count'>> = [
  { id: MOCK_LOCAL_TASK_LIST, account_id: null, provider: 'local', name: '', color: null, read_only: false, gone: false, last_synced_at: null },
  { id: MOCK_CALDAV_TASK_LIST, account_id: 'acc-work', provider: 'caldav', name: 'Work', color: '#2f7de1', read_only: false, gone: false, last_synced_at: null },
];
const mockTaskStamp = new Date(Date.now() - 86_400_000).toISOString();
function mockTask(id: string, list_id: string, title: string, extra: Partial<BackendTask> = {}): BackendTask {
  return {
    id, list_id, title, notes: null, due_at: null, reminder_at: null, priority: 0, completed_at: null,
    recurrence: null, thread_id: null, message_id: null, pending: false, created_at: mockTaskStamp,
    updated_at: mockTaskStamp, ...extra,
  };
}
const tasks: BackendTask[] = [
  mockTask('task-seed-1', MOCK_LOCAL_TASK_LIST, 'Renew passport', { due_at: mockDay(-1), priority: 1 }),
  mockTask('task-seed-2', MOCK_CALDAV_TASK_LIST, 'Reply with the quarterly numbers', { due_at: mockAt(0, 23), thread_id: 'th-1' }),
  mockTask('task-seed-3', MOCK_LOCAL_TASK_LIST, 'Book train to Hamburg', { due_at: mockDay(2), reminder_at: mockAt(1, 9) }),
  mockTask('task-seed-4', MOCK_LOCAL_TASK_LIST, 'Sort out old photos'),
  mockTask('task-seed-5', MOCK_CALDAV_TASK_LIST, 'Send slides to Jonas', { completed_at: mockTaskStamp }),
  // FREQ=WEEKLY: completing moves it a week on, as `tasks::recurrence` does.
  mockTask('task-seed-6', MOCK_CALDAV_TASK_LIST, 'Put the bins out', { due_at: mockDay(3), recurrence: 'simple' }),
  // FREQ=MONTHLY;BYDAY=1FR: Satchel does not step this one, so completing ends the series.
  mockTask('task-seed-7', MOCK_CALDAV_TASK_LIST, 'Prepare the board meeting', { due_at: mockDay(5), recurrence: 'complex' }),
];
/** The step of each simple mock series, in days. */
const mockSeriesStep = new Map<string, number>([['task-seed-6', 7]]);
/** The due date a series moved on from, for `undo_task_advance`. */
const mockAdvancedFrom = new Map<string, string | null>();
const deletedTasks = new Map<string, BackendTask>();

function taskListDto(list: Omit<BackendTaskList, 'open_count'>): BackendTaskList {
  return { ...list, open_count: tasks.filter((task) => task.list_id === list.id && !task.completed_at).length };
}

function mockTaskFields(raw: unknown): Pick<BackendTask, 'title' | 'notes' | 'due_at' | 'reminder_at' | 'priority' | 'completed_at'> {
  const fields = (raw ?? {}) as Record<string, unknown>;
  const title = String(fields.title ?? '').trim();
  if (!title) throw new Error('backend.errors.taskTitleRequired');
  const due = (fields.due_at as string | null | undefined)?.trim() || null;
  if (due && (due.length === 10 ? !/^\d{4}-\d{2}-\d{2}$/.test(due) : Number.isNaN(Date.parse(due)))) {
    throw new Error('backend.errors.taskDueInvalid');
  }
  const reminder = (fields.reminder_at as string | null | undefined)?.trim() || null;
  if (reminder && Number.isNaN(Date.parse(reminder))) throw new Error('backend.errors.taskReminderInvalid');
  const priority = Number(fields.priority ?? 0);
  if (!Number.isInteger(priority) || priority < 0 || priority > 9) throw new Error('backend.errors.taskPriorityInvalid');
  const completed = (fields.completed_at as string | null | undefined)?.trim() || null;
  if (completed && Number.isNaN(Date.parse(completed))) throw new Error('backend.errors.taskCompletedInvalid');
  return {
    title,
    notes: (fields.notes as string | null | undefined)?.trim() || null,
    due_at: due && due.length !== 10 ? new Date(due).toISOString() : due,
    reminder_at: reminder ? new Date(reminder).toISOString() : null,
    priority,
    completed_at: completed ? new Date(completed).toISOString() : null,
  };
}

/** A simple series moves on instead of completing, as `tasks::recurrence` does. */
function mockNextOccurrence(task: BackendTask, due: string | null): string | null {
  const step = mockSeriesStep.get(task.id);
  if (task.recurrence !== 'simple' || !step || due?.length !== 10) return null;
  const [year, month, day] = due.split('-').map(Number);
  const next = new Date(year!, month! - 1, day! + step);
  return `${next.getFullYear()}-${String(next.getMonth() + 1).padStart(2, '0')}-${String(next.getDate()).padStart(2, '0')}`;
}

function mockTaskList(id: string) {
  const list = taskLists.find((item) => item.id === id);
  if (!list) throw new Error('backend.errors.taskListNotFound');
  return list;
}

function mockTaskById(id: unknown): BackendTask {
  const task = tasks.find((item) => item.id === id);
  if (!task) throw new Error('backend.errors.taskNotFound');
  return task;
}

function touchTask(task: BackendTask, changes: Partial<BackendTask>): BackendTask {
  const remote = mockTaskList(task.list_id).provider !== 'local';
  Object.assign(task, changes, { pending: remote, updated_at: new Date().toISOString() });
  return { ...task };
}
let nextSweepRule = 0;

/** The Inbox list's own test, as `sender_sweep.rs` reuses the list predicate. */
function inInboxList(thread: Thread): boolean {
  return inThreadList(thread, { mailbox_kind: 'section', mailbox_value: 'inbox' });
}

function threadMessagesOf(thread: Thread): Array<{ email: string; isDraft: boolean }> {
  const list = messages[thread.id] ?? [];
  if (list.length > 0) return list.map((message) => ({ email: message.from.email.trim().toLowerCase(), isDraft: Boolean(message.isDraft) }));
  // A fixture thread without loaded messages stands for one from its first participant.
  const first = thread.participants[0]?.email.trim().toLowerCase();
  return first ? [{ email: first, isDraft: false }] : [];
}

function ownAddress(accountId: string, email: string): boolean {
  return accounts.find((account) => account.id === accountId)?.email.toLowerCase() === email.trim().toLowerCase();
}

/**
 * Like `SenderSweepRepository::plan`: Inbox threads the sender wrote alone
 * (no other sender, no own reply, no draft), not pinned, newest first;
 * keep-latest before the age cutoff.
 */
function sweepPlan(accountId: string, senderEmail: string, keepLatest: boolean, olderThanDays: number | null) {
  const email = senderEmail.trim().toLowerCase();
  if (ownAddress(accountId, email)) throw new Error('backend.errors.senderSweepOwnAddress');
  const cutoff = olderThanDays && olderThanDays > 0 ? Date.now() - olderThanDays * 86_400_000 : null;
  let skippedShared = 0;
  let skippedStarred = 0;
  const eligible = threads
    .filter((thread) => thread.accountId === accountId && thread.workflowState === 'inbox' && inInboxList(thread))
    .filter((thread) => threadMessagesOf(thread).some((message) => message.email === email))
    .sort(byDateDesc)
    .filter((thread) => {
      if (!threadMessagesOf(thread).every((message) => message.email === email && !message.isDraft)) {
        skippedShared += 1;
        return false;
      }
      if (thread.isStarred) {
        skippedStarred += 1;
        return false;
      }
      return true;
    });
  const targets = eligible
    .slice(keepLatest ? 1 : 0)
    .filter((thread) => cutoff === null || new Date(thread.lastMessageAt).getTime() < cutoff)
    .map((thread) => ({
      thread_id: thread.id,
      workflow_state: thread.workflowState,
      last_message_date: thread.lastMessageAt,
      unread_count: thread.unreadCount,
    }));
  return { targets, skipped_shared: skippedShared, skipped_starred: skippedStarred };
}

function sweepTargets(accountId: string, senderEmail: string, keepLatest: boolean, olderThanDays: number | null) {
  return sweepPlan(accountId, senderEmail, keepLatest, olderThanDays).targets;
}

function selectedSweepTargets(payload: Payload) {
  const scope = input(payload);
  const threadIds = payload.threadIds as string[];
  if (threadIds.length > 200) throw new Error('backend.errors.senderSweepBatchTooLarge');
  const selected = new Set(threadIds);
  return sweepTargets(String(scope.account_id), String(scope.sender_email), Boolean(scope.keep_latest),
    (scope.older_than_days as number | undefined) ?? null).filter((row) => selected.has(row.thread_id));
}

function mockFolderName(folderId: string): string | null {
  const [, name] = folderId.split(/:(.*)/s);
  return name || null;
}

function runMockSweepRule(rule: MockSweepRule): string[] {
  if (rule.action === 'move' && !rule.target_folder_id) return [];
  const targets = sweepTargets(rule.account_id, rule.sender_email, rule.keep_latest, rule.older_than_days);
  for (const target of targets) {
    const thread = findThread(target.thread_id);
    if (!thread) continue;
    if (rule.action === 'move') {
      thread.mailboxNames = [rule.target_folder_name ?? 'INBOX'];
    } else if (rule.action === 'trash') {
      thread.workflowState = 'done';
      thread.mailboxNames = ['Trash'];
    } else {
      thread.workflowState = 'done';
      changeRead(thread, true);
    }
  }
  rule.last_run_at = new Date().toISOString();
  rule.last_swept_count = targets.length;
  return targets.map((target) => target.thread_id);
}

type MockScope = 'this' | 'following' | 'all';

interface MockEventInput {
  id: string | null;
  account_id: string;
  title: string;
  description: string | null;
  location: string | null;
  starts_at: string;
  ends_at: string;
  all_day: boolean;
  attendees: string[];
  send_invites: boolean;
  scope?: MockScope;
  reminders?: number[] | null;
  recurrence?: MockRecurrence | null;
  time_zone?: string | null;
}

function normalizedGuests(guests: string[]): string[] {
  return [...new Set(guests.map((guest) => guest.trim().toLowerCase()).filter((guest) => guest.includes('@')))].sort();
}

function mockReminders(reminders: number[] | null | undefined): string | undefined {
  if (reminders == null) return undefined;
  if (reminders.length > 5 || reminders.some((minutes) => !Number.isInteger(minutes) || minutes < 0 || minutes > 40_320)) {
    throw new Error('backend.errors.calendarReminderInvalid');
  }
  return JSON.stringify([...new Set(reminders)].sort((a, b) => a - b));
}

/** Google refuses a write until the account has granted the events scope. */
/** Mock Google events on a calendar delegated to the account: nothing of its own to answer. */
const mockDelegatedEvents = new Set<string>();

/** A series master row stands for the whole series, as in the backend. */
function assertMockScope(event: BackendCalendarEvent, scope: MockScope) {
  if (event.recurrence_instance === 2 && scope !== 'all') {
    throw new Error('backend.errors.calendarOccurrenceInvalid');
  }
}

function assertMockWritable(event: BackendCalendarEvent) {
  if (event.read_only === 1) throw new Error('backend.errors.calendarEventReadOnly');
  if (event.source === 'google' && !googleWriteGranted(event.account_id)) {
    throw new Error('backend.errors.googleCalendarWriteAccessMissing');
  }
}

/** The rows a change reaches: the occurrence, it and every later one, or the series. */
function mockScopeRows(event: BackendCalendarEvent, scope: MockScope): BackendCalendarEvent[] {
  if (event.recurrence_instance !== 1 || scope === 'this') return [event];
  const allDay = event.all_day === 1;
  const pivot = parseBoundary(event.starts_at, allDay).getTime();
  return calendarEvents
    .filter((row) => row.account_id === event.account_id && row.uid === event.uid && row.recurrence_instance === 1)
    .filter((row) => scope === 'all' || parseBoundary(row.starts_at, allDay).getTime() >= pivot);
}

/** The exclusive end for a start: whole days for all-day events, so DST cannot move the date. */
function mockEndFor(start: Date, durationMs: number, allDay: boolean): Date {
  if (!allDay) return new Date(start.getTime() + durationMs);
  const end = new Date(start);
  end.setDate(end.getDate() + Math.max(1, Math.round(durationMs / 86_400_000)));
  return end;
}

/** Graph keeps one reminder per event; more are refused, not cut. */
function assertMockReminderLimit(outlook: boolean, json: string | undefined) {
  if (outlook && json !== undefined && (JSON.parse(json) as number[]).length > 1) {
    throw new Error('backend.errors.calendarReminderOutlookLimit');
  }
}

function saveMockCalendarEvent(input: MockEventInput): BackendCalendarEvent {
  const title = input.title.trim();
  if (!title) throw new Error('backend.errors.calendarTitleRequired');
  const first = parseBoundary(input.starts_at, input.all_day);
  const last = parseBoundary(input.ends_at, input.all_day);
  if (!(last.getTime() > first.getTime())) throw new Error('backend.errors.calendarEventEndInvalid');
  const reminders = mockReminders(input.reminders);
  const now = new Date().toISOString();
  const fields = { title, description: input.description, location: input.location, all_day: input.all_day ? 1 : 0,
    updated_at: now, ...(reminders === undefined ? {} : { reminders_json: reminders }) };
  if (input.id) {
    const existing = calendarEvents.find((event) => event.id === input.id);
    if (!existing) throw new Error('backend.errors.calendarEventNotFound');
    if (existing.account_id !== input.account_id) throw new Error('backend.errors.calendarEventOwnership');
    const scope = input.scope ?? 'this';
    assertMockScope(existing, scope);
    assertMockWritable(existing);
    assertMockReminderLimit(existing.source === 'outlook', reminders);
    // As the backend: guests of a provider event are not changed from this form.
    if ((existing.source === 'google' || existing.source === 'outlook')
      && JSON.stringify(normalizedGuests(JSON.parse(existing.attendees_json) as string[]))
        !== JSON.stringify(normalizedGuests(input.attendees))) {
      throw new Error('backend.errors.calendarEditUnsupported');
    }
    const rows = mockScopeRows(existing, scope);
    const allDay = input.all_day;
    const oldStart = parseBoundary(existing.starts_at, existing.all_day === 1);
    const duration = last.getTime() - first.getTime();
    // A series moves by the clicked occurrence's shift; whole days stay whole days.
    const shiftMs = first.getTime() - oldStart.getTime();
    const splitUid = scope === 'following' && existing.recurrence_instance === 1
      && rows.length < mockScopeRows(existing, 'all').length ? `${existing.uid}-from-${rows.length}` : null;
    for (const row of rows) {
      Object.assign(row, fields, splitUid ? { uid: splitUid } : {});
      if (row === existing) {
        row.starts_at = input.starts_at;
        row.ends_at = input.ends_at;
        continue;
      }
      const start = parseBoundary(row.starts_at, row.all_day === 1);
      const moved = new Date(start.getTime() + shiftMs);
      if (allDay) moved.setHours(0, 0, 0, 0);
      row.starts_at = formatBoundary(moved, allDay);
      row.ends_at = formatBoundary(mockEndFor(moved, duration, allDay), allDay);
    }
    return { ...existing };
  }
  const outlookCalendar = calendarSources.find((source) => source.source === 'outlook'
    && source.account_id === input.account_id);
  assertMockReminderLimit(Boolean(outlookCalendar), reminders);
  const googleSource = !outlookCalendar
    ? calendarSources.find((source) => source.source === 'google' && source.account_id === input.account_id)
    : undefined;
  // As the backend: a synced Google calendar without the write grant refuses a
  // new event instead of saving it locally behind the user's back.
  if (googleSource && !googleWriteGranted(input.account_id)) {
    throw new Error('backend.errors.googleCalendarWriteAccessMissing');
  }
  const googleCalendar = googleSource;
  const target = outlookCalendar ?? googleCalendar;
  const source = outlookCalendar ? 'outlook' : googleCalendar ? 'google' : 'local';
  // Exchange and Google keep guests only on an event that invites them.
  const attendees = target && !input.send_invites ? [] : input.attendees;
  const rule = input.recurrence ?? null;
  if (rule) validateRecurrence(rule, first);
  const starts = rule ? recurrenceStarts(first, rule) : [first];
  if (!starts.length) throw new Error('backend.errors.calendarRecurrenceInvalid');
  const base = `${outlookCalendar ? 'outlook-event' : googleCalendar ? 'google-event' : 'cal'}-${calendarEvents.length + 1}`;
  const uid = `mock-${calendarEvents.length + 1}@satchel.dev`;
  const duration = last.getTime() - first.getTime();
  const rows = starts.map((start): BackendCalendarEvent => ({
    // Local series carry virtual occurrence ids, provider series one row each.
    id: !rule ? base : source === 'local' ? `${base}#occ:${formatBoundary(start, false)}` : `${base}-${start.getTime()}`,
    account_id: input.account_id, uid, ...fields,
    starts_at: formatBoundary(start, input.all_day),
    ends_at: formatBoundary(mockEndFor(start, duration, input.all_day), input.all_day),
    attendees_json: JSON.stringify(attendees), source, collection_href: target?.remote_id ?? null,
    read_only: 0, recurrence_instance: rule ? 1 : 0, rich_description: 0,
    reminders_json: reminders ?? '[]', response_status: null, created_at: now,
  }));
  calendarEvents.push(...rows);
  return { ...rows[0]! };
}

function deleteMockCalendarEvent(id: string, scope: MockScope | null) {
  const event = calendarEvents.find((item) => item.id === id);
  if (!event) throw new Error('backend.errors.calendarEventNotFound');
  // An omitted scope stays on the one event, as in the backend; only an
  // explicit "all" takes a series.
  scope ??= 'this';
  assertMockScope(event, scope);
  assertMockWritable(event);
  const doomed = new Set(mockScopeRows(event, scope).map((row) => row.id));
  for (let index = calendarEvents.length - 1; index >= 0; index--) {
    if (doomed.has(calendarEvents[index]!.id)) calendarEvents.splice(index, 1);
  }
}

/* -------------------------------------------------------------------------- */
/* Command table                                                              */
/* -------------------------------------------------------------------------- */

const googleMailScope = 'https://www.googleapis.com/auth/gmail.modify';
const outlookMailScopes = ['openid', 'email', 'profile', 'offline_access',
  'https://graph.microsoft.com/Contacts.Read', 'https://graph.microsoft.com/Mail.ReadWrite',
  'https://graph.microsoft.com/Mail.Send'];
const outlookCalendarScope = 'https://graph.microsoft.com/Calendars.ReadWrite';
const googleCalendarReadScope = 'https://www.googleapis.com/auth/calendar.readonly';
const googleCalendarWriteScope = 'https://www.googleapis.com/auth/calendar.events';
const outlookContactsWriteScope = 'https://graph.microsoft.com/Contacts.ReadWrite';
const googleContactsWriteScope = 'https://www.googleapis.com/auth/contacts';
const googleRulesScope = 'https://www.googleapis.com/auth/gmail.settings.basic';
const outlookRulesScope = 'https://graph.microsoft.com/MailboxSettings.ReadWrite';
const oauthScopes = new Map<string, string[]>();
const oauthFlows = new Map<string, { accountId: string; scopes: string[]; offered: string[] }>();
/** Flows a newer attempt for the same account replaced. */
const supersededFlows = new Set<string>();
/** The setup wizard's optional consents, kept until acknowledged (`finish_permission_step`). */
const permissionSteps = new Map<string, { state: string; account_id: string; selected: string[]; offered: string[] }>();
const dismissedPermissions = new Map<string, string[]>();
const googleContactsReadScope = 'https://www.googleapis.com/auth/contacts.readonly';
const googlePurposeScopes: Record<string, string[]> = {
  contacts: [googleContactsReadScope],
  contacts_write: [googleContactsReadScope, googleContactsWriteScope],
  calendar: [googleCalendarReadScope],
  calendar_write: [googleCalendarReadScope, googleCalendarWriteScope],
  rules: [googleRulesScope],
};
const outlookPurposeScopes: Record<string, string[]> = {
  contacts_write: [outlookContactsWriteScope],
  calendar: [outlookCalendarScope],
  calendar_write: [outlookCalendarScope],
  rules: [outlookRulesScope],
};
function defaultScopes(accountId: string): string[] {
  const account = accounts.find((item) => item.id === accountId);
  return account?.provider === 'outlook' ? outlookMailScopes : [googleMailScope];
}
function oauthStatus(accountId: string) {
  const account = accounts.find((item) => item.id === accountId);
  return { account_id: accountId, provider: account?.provider ?? 'gmail', connected: true,
    has_refresh_token: true, expires_at: null, granted_scopes: oauthScopes.get(accountId) ?? defaultScopes(accountId) };
}
const contactCardMock = createContactCardHandlers({
  contacts,
  accounts: () => accounts,
  scopes: (accountId) => oauthScopes.get(accountId) ?? defaultScopes(accountId),
});

/*
 * `?mockOutlookCalendar` adds an Outlook account that signed in for mail
 * only. Its calendar is mirrored once calendar access is connected, the way
 * `sync_outlook_calendar` skips accounts without the grant.
 */
if (typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mockOutlookCalendar')) {
  accounts.push({ ...accounts[0]!, id: 'acc-outlook', displayName: 'Outlook', email: 'tom@outlook.example',
    provider: 'outlook' });
}

/* `?mockApiRuleFolders` gives every provider account folders a rule can move into. */
if (typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mockApiRuleFolders')) {
  for (const account of accounts.filter((entry) => entry.provider === 'gmail' || entry.provider === 'outlook')) {
    for (const name of ['Bills', 'Receipts', 'Newsletters', 'Archive']) {
      threads.push({
        id: `th-folder-${account.id}-${name}`, accountId: account.id, subject: name, participants: [],
        snippet: '', lastMessageAt: new Date(0).toISOString(), lastMessageAtMs: 0, messageCount: 1,
        unreadCount: 0, hasAttachments: false, workflowState: 'done', priority: 1, mailboxNames: [name],
      });
    }
  }
}

/* `?mockSeriesSplit` shows a series change that could not be confirmed. */
const mockSeriesSplits =
  typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mockSeriesSplit')
    ? [
        {
          id: 'split-1',
          title: 'Design review',
          progress: 'attention',
          original: 'cut_elsewhere',
          continuation: 'present',
          original_seen_at: new Date(Date.now() - 5 * 60_000).toISOString(),
          continuation_seen_at: new Date(Date.now() - 5 * 60_000).toISOString(),
          calendar: 'Work',
          split_at: '2026-12-16T09:00:00Z',
        },
      ]
    : [];

/*
 * `?mockGoogleCalendar` adds a Google account signed in for calendar
 * reading only: its events are mirrored, and changing them asks for the write
 * grant, as `google::connect` does.
 */
if (typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mockGoogleCalendar')) {
  accounts.push({ ...accounts[0]!, id: 'acc-google', displayName: 'Google', email: 'tom@gmail.example',
    provider: 'gmail' });
  oauthScopes.set('acc-google', [googleMailScope, googleCalendarReadScope]);
}

function googleScopes(accountId: string): string[] {
  return oauthScopes.get(accountId) ?? defaultScopes(accountId);
}

/** Writing needs the events grant and the read grant the mirror shows the result with. */
function googleWriteGranted(accountId: string): boolean {
  const scopes = googleScopes(accountId);
  return scopes.includes(googleCalendarWriteScope) && scopes.includes(googleCalendarReadScope);
}

function mirrorGoogleCalendar(accountId: string): number {
  if (!calendarSources.some((source) => source.source === 'google' && source.account_id === accountId)) {
    calendarSources.push({ account_id: accountId, source: 'google', remote_id: 'primary', name: 'Google Calendar' });
  }
  const today = new Date();
  today.setHours(0, 0, 0, 0);
  const at = (days: number, hours: number) => {
    const date = new Date(today);
    date.setDate(date.getDate() + days);
    date.setHours(Math.floor(hours), Math.round((hours % 1) * 60));
    return formatBoundary(date, false);
  };
  // As Google reports them: a series arrives as instances sharing an id
  // prefix, an invitation carries the account's own answer.
  interface GoogleFixture {
    id: string; uid: string; title: string; start: string; end: string; series: boolean; reminders: number[];
    response: string | null; attendees: string[]; readOnly?: number; delegated?: boolean;
  }
  const fixtures: GoogleFixture[] = [
    ...[1, 8, 15].map((day) => ({ id: `design-${day}`, uid: 'design-series@google.example', title: 'Design review',
      start: at(day, 14), end: at(day, 15), series: true, reminders: [10], response: 'accepted' as string | null,
      attendees: ['lena@example.com'] })),
    { id: 'dentist', uid: 'dentist@google.example', title: 'Dentist', start: at(2, 10), end: at(2, 11), series: false,
      reminders: [60], response: null, attendees: [] as string[] },
    { id: 'offsite', uid: 'offsite@google.example', title: 'Team offsite planning', start: at(3, 16), end: at(3, 17),
      series: false, reminders: [] as number[], response: 'needsAction', attendees: ['lena@example.com'] },
    // Organised by somebody else, guests may not modify: still answerable.
    { id: 'guest', uid: 'guest@google.example', title: 'Planning (guest)', start: at(4, 9), end: at(4, 10),
      series: false, reminders: [] as number[], response: 'needsAction', attendees: ['lena@example.com'], readOnly: 1 },
    // The invitation went to an alias of the account.
    { id: 'alias', uid: 'alias@google.example', title: 'Invoice sync (alias)', start: at(5, 9), end: at(5, 10),
      series: false, reminders: [] as number[], response: 'needsAction', attendees: ['me+work@example.com'], readOnly: 1 },
    // On somebody else's delegated calendar the owner is the guest, not the account: no answer of its own.
    { id: 'delegated', uid: 'delegated@google.example', title: 'Board (delegated)', start: at(6, 9), end: at(6, 10),
      series: false, reminders: [] as number[], response: null, attendees: [] as string[], readOnly: 1,
      delegated: true },
  ];
  for (const fixture of fixtures) {
    const id = `google-event-${accountId}-${fixture.id}`;
    if (calendarEvents.some((event) => event.id === id)) continue;
    calendarEvents.push({
      id, account_id: accountId, uid: fixture.uid, title: fixture.title, description: null, location: null,
      starts_at: fixture.start, ends_at: fixture.end, all_day: 0, attendees_json: JSON.stringify(fixture.attendees),
      source: 'google', collection_href: 'primary', read_only: fixture.readOnly ?? 0, recurrence_instance: fixture.series ? 1 : 0,
      rich_description: 0, reminders_json: JSON.stringify(fixture.reminders), response_status: fixture.response,
      created_at: today.toISOString(), updated_at: today.toISOString(),
    });
    if (fixture.delegated) mockDelegatedEvents.add(id);
  }
  return calendarEvents.filter((event) => event.account_id === accountId && event.source === 'google').length;
}

function mirrorOutlookCalendar(accountId: string): number {
  const calendarId = `outlook-calendar-${accountId}`;
  if (!calendarSources.some((source) => source.source === 'outlook' && source.remote_id === calendarId)) {
    calendarSources.push({ account_id: accountId, source: 'outlook', remote_id: calendarId, name: 'Calendar' });
  }
  const today = new Date();
  today.setHours(0, 0, 0, 0);
  const at = (hours: number) => new Date(today.getTime() + hours * 3_600_000).toISOString().replace(/\.\d{3}Z$/, 'Z');
  // As Graph reports them: a series arrives as occurrences, a meeting the
  // account only attends is read-only, a Teams invite has a formatted body.
  const fixtures = [
    { id: 'standup-1', title: 'Team standup', start: 9, end: 9.25, occurrence: true, readOnly: false, rich: false,
      attendees: ['lena@example.com'] },
    { id: 'standup-2', title: 'Team standup', start: 33, end: 33.25, occurrence: true, readOnly: false, rich: false,
      attendees: ['lena@example.com'] },
    { id: 'planning', title: 'Quarterly planning', start: 15, end: 16, occurrence: false, readOnly: true, rich: true,
      attendees: [] as string[] },
  ];
  for (const fixture of fixtures) {
    const id = `outlook-event-${accountId}-${fixture.id}`;
    if (calendarEvents.some((event) => event.id === id)) continue;
    calendarEvents.push({
      id, account_id: accountId, uid: fixture.id.startsWith('standup') ? 'standup-series@outlook.example' : `${fixture.id}@outlook.example`,
      title: fixture.title, description: fixture.rich ? 'Join: Microsoft Teams meeting' : null, location: null,
      starts_at: at(fixture.start), ends_at: at(fixture.end),
      all_day: 0, attendees_json: JSON.stringify(fixture.attendees), source: 'outlook', collection_href: calendarId,
      read_only: fixture.readOnly ? 1 : 0, recurrence_instance: fixture.occurrence ? 1 : 0,
      rich_description: fixture.rich ? 1 : 0,
      created_at: today.toISOString(), updated_at: today.toISOString(),
    });
  }
  return calendarEvents.filter((event) => event.account_id === accountId && event.source === 'outlook').length;
}

/*
 * Free/busy as `free_busy::query` reports it. The owner's time comes from the
 * mock calendar, minus whatever calendars are switched off for availability;
 * everyone else's from their address: two or three meetings a weekday, the
 * same ones on every load. Addresses on reserved `.example`/`.test` domains
 * stand for people outside the account's organisation, whom no provider
 * answers for, so they are unknown.
 */
function mockSourceKey(event: BackendCalendarEvent): string {
  if (event.source === 'google') return `google:${event.collection_href ?? 'primary'}`;
  if (event.source === 'outlook') return `outlook:${event.collection_href ?? 'default'}`;
  return event.source;
}

function utcText(time: number): string {
  return new Date(time).toISOString().replace(/\.\d{3}Z$/, 'Z');
}

function mockOwnBusy(from: number, to: number, excluded: string[], editingId?: string | null): BackendBusyBlock[] {
  return calendarEvents
    .filter((event) => !excluded.includes(mockSourceKey(event)) && event.id !== editingId)
    .map((event) => {
      const allDay = event.all_day === 1;
      const start = allDay ? new Date(`${event.starts_at.slice(0, 10)}T00:00`).getTime() : Date.parse(event.starts_at);
      const end = allDay ? new Date(`${event.ends_at.slice(0, 10)}T00:00`).getTime() : Date.parse(event.ends_at);
      return { start, end, allDay };
    })
    // Without TRANSP an event is busy, whole-day ones too (RFC 5545 OPAQUE).
    .filter((event) => event.end > from && event.start < to)
    .map((event) => ({ starts_at: utcText(event.start), ends_at: utcText(event.end), tentative: false }))
    .sort((a, b) => a.starts_at.localeCompare(b.starts_at));
}

function mockKnowsFreeBusy(address: string): boolean {
  const domain = address.split('@')[1] ?? '';
  return domain !== '' && !/\.(example|test)$/i.test(domain);
}

function mockPersonBusy(address: string, from: number, to: number): BackendBusyBlock[] {
  let seed = 0;
  for (const char of address) seed = (seed * 31 + char.charCodeAt(0)) >>> 0;
  const blocks: BackendBusyBlock[] = [];
  const day = new Date(from);
  day.setHours(0, 0, 0, 0);
  for (; day.getTime() < to; day.setDate(day.getDate() + 1)) {
    if (day.getDay() === 0 || day.getDay() === 6) continue;
    const daySeed = (seed + day.getDate() * 7) >>> 0;
    // Half-hour starts between 08:30 and 16:30, an hour or less each.
    for (const [index, length] of [[0, 60], [1, 30], [2, 90]] as const) {
      if (index === 2 && daySeed % 3 === 0) continue;
      const slot = 17 + ((daySeed >>> (index * 4)) % 16);
      const start = new Date(day);
      start.setHours(0, slot * 30, 0, 0);
      const end = start.getTime() + length * 60_000;
      if (end > from && start.getTime() < to) {
        blocks.push({ starts_at: utcText(start.getTime()), ends_at: utcText(end), tentative: index === 1 && daySeed % 2 === 1 });
      }
    }
  }
  return blocks.sort((a, b) => a.starts_at.localeCompare(b.starts_at));
}

/** `a@b.c` or `Name <a@b.c>`; anything else is not asked about, as in `free_busy::parse_address`. */
function mockAddress(value: string): string | null {
  const trimmed = value.trim();
  const open = trimmed.lastIndexOf('<');
  const address = open >= 0 && trimmed.endsWith('>') ? trimmed.slice(open + 1, -1).trim() : trimmed;
  return /^[^\s<>@",;:\\()[\]]+@[^\s<>@",;:\\()[\]]+\.[^\s<>@",;:\\()[\]]+$/.test(address) ? address.toLowerCase() : null;
}

function mockAttendees(input: { attendees: string[] }): string[] {
  const own = accounts.map((account) => account.email.toLowerCase());
  return [...new Set(input.attendees.map(mockAddress).filter((address): address is string => address !== null))]
    .filter((address) => !own.includes(address));
}

/** Busy time that is exactly the edited event's saved slot is that event. */
function withoutEditedSlot(blocks: BackendBusyBlock[], editing: BackendFreeBusyInput['editing']): BackendBusyBlock[] {
  if (!editing?.starts_at || !editing.ends_at) return blocks;
  const start = Date.parse(editing.starts_at);
  const end = Date.parse(editing.ends_at);
  return blocks.filter((block) => Date.parse(block.starts_at) !== start || Date.parse(block.ends_at) !== end);
}

function mockFreeSlots(input: BackendFreeSlotsInput) {
  const hours = input.working_hours;
  if (hours.start_minute >= hours.end_minute || hours.end_minute > 1440 || hours.weekdays.length === 0) {
    throw new Error('backend.errors.availabilityWorkingHoursInvalid');
  }
  if (input.duration_minutes < 5 || input.duration_minutes > 1440) throw new Error('backend.errors.availabilityDurationInvalid');
  if (input.working_days < 1 || input.working_days > 20) throw new Error('backend.errors.availabilityRangeInvalid');
  const from = Date.parse(input.from);
  const to = from + (Math.ceil(input.working_days / 5) * 7 + 3) * 86_400_000;
  const unknown: string[] = [];
  const busy = mockOwnBusy(from, to, input.excluded_calendars, input.editing?.event_id)
    .map((block) => [Date.parse(block.starts_at), Date.parse(block.ends_at)]);
  for (const address of mockAttendees(input)) {
    if (!mockKnowsFreeBusy(address)) unknown.push(address);
    else busy.push(...withoutEditedSlot(mockPersonBusy(address, from, to), input.editing)
      .map((block) => [Date.parse(block.starts_at), Date.parse(block.ends_at)]));
  }
  busy.sort((a, b) => a[0]! - b[0]!);
  const grid = 15 * 60_000;
  const duration = input.duration_minutes * 60_000;
  const days: Array<{ date: string; windows: Array<{ starts_at: string; ends_at: string }> }> = [];
  const day = new Date(from);
  day.setHours(0, 0, 0, 0);
  for (let scanned = 0; scanned < 62 && days.length < input.working_days; scanned += 1, day.setDate(day.getDate() + 1)) {
    if (!hours.weekdays.includes(((day.getDay() + 6) % 7) + 1)) continue;
    const dayStart = new Date(day.getFullYear(), day.getMonth(), day.getDate(), 0, hours.start_minute).getTime();
    const dayEnd = new Date(day.getFullYear(), day.getMonth(), day.getDate(), 0, hours.end_minute).getTime();
    let cursor = Math.max(dayStart, Math.ceil(from / grid) * grid);
    if (dayEnd - cursor < duration) continue;
    const windows: Array<{ starts_at: string; ends_at: string }> = [];
    const push = (start: number, end: number) => {
      const snappedStart = Math.ceil(start / grid) * grid;
      const snappedEnd = Math.floor(end / grid) * grid;
      if (snappedEnd - snappedStart >= duration) windows.push({ starts_at: utcText(snappedStart), ends_at: utcText(snappedEnd) });
    };
    for (const [start, end] of busy) {
      if (end! <= cursor) continue;
      if (start! >= dayEnd) break;
      if (start! > cursor) push(cursor, Math.min(start!, dayEnd));
      cursor = Math.max(cursor, end!);
    }
    if (cursor < dayEnd) push(cursor, dayEnd);
    const date = `${day.getFullYear()}-${String(day.getMonth() + 1).padStart(2, '0')}-${String(day.getDate()).padStart(2, '0')}`;
    days.push({ date, windows });
  }
  return { time_zone: input.time_zone, days, unknown };
}

let appUpdateChannel: 'stable' | 'nightly' = 'stable';
let notificationPreferences = {
  enabled: true,
  scope: 'inbox' as 'all' | 'inbox' | 'vip' | 'off',
  sound: true,
  undo_send_seconds: 5,
  trash_auto_delete_days: 30,
  send_read_receipts: false,
  body_window_days: 0,
  otp_auto_copy: false,
  otp_archive_on_copy: true,
};

const notificationOverrides = new Map<string, { subject_id: string; enabled: boolean | null; scope: string | null; sound: boolean | null }>();
const vipSenders = new Set<string>();

/** Expired-certificate exceptions granted in this session. */
const certificateExceptions: Array<{ account_id: string; host: string; fingerprint: string; expires_at: string; created_at: string }> = [];

const mockPushDevices: { id: string; name: string; state: string }[] = [];
let pushScanStarted = 0;
let relayPhase = 'idle';
let relayChanged = 0;
const relayPeers = new Map<string, string>();
const setupOffers = new Map<string, 'waiting' | 'searching' | 'sent'>();
const dismissedTrayThreads = new Set<string>();

function mockTraySnapshot(): BackendTraySnapshot {
  const now = Date.now();
  const nextStart = new Date(now);
  nextStart.setDate(nextStart.getDate() + 3);
  nextStart.setHours(10, 0, 0, 0);
  const nextEnd = new Date(nextStart.getTime() + 60 * 60_000);
  return {
    new_threads: [
      {
        id: 'tray-demo-1',
        sender_name: 'Mara Hoffmann',
        sender_address: 'mara@example.com',
        subject: t('tray.demo.releaseApproval'),
        received_at: new Date(now - 4 * 60_000).toISOString(),
        is_unread: true,
      },
      {
        id: 'tray-demo-2',
        sender_name: 'Jonas Weber',
        sender_address: 'jonas@example.com',
        subject: t('tray.demo.workshopNotes'),
        received_at: new Date(now - 18 * 60_000).toISOString(),
        is_unread: true,
      },
    ].filter((thread) => !dismissedTrayThreads.has(thread.id)),
    upcoming_events: [
      {
        title: t('tray.demo.projectMeeting'),
        starts_at: nextStart.toISOString(),
        ends_at: nextEnd.toISOString(),
        all_day: false,
        location: 'Google Meet',
      },
    ],
    otp_archive_on_copy: notificationPreferences.otp_archive_on_copy,
  };
}

/** Mirrors `WorkflowState::can_transition_to`. */
function canTransition(from: WorkflowState, to: WorkflowState): boolean {
  if (from === to || to === 'inbox' || to === 'aside' || from === 'aside') return true;
  const allowed: Partial<Record<WorkflowState, WorkflowState[]>> = {
    inbox: ['todo', 'done', 'waiting', 'snoozed'],
    todo: ['waiting', 'done', 'snoozed'],
    waiting: ['todo', 'done', 'snoozed'],
    snoozed: ['todo', 'done'],
    done: ['todo', 'snoozed'],
  };
  return allowed[from]?.includes(to) ?? false;
}

const handlers: Record<string, Handler> = {
  account_transfer: ({ action, session }) => {
    const id = String(session);
    if (action === 'receive') setupOffers.set(id, 'waiting');
    if (action === 'discover') setupOffers.set(id, 'searching');
    if (action === 'send') setupOffers.set(id, 'sent');
    if (action === 'cancel') setupOffers.delete(id);
    const phase = setupOffers.get(id) ?? 'expired';
    return { phase, code: phase === 'waiting' ? '105283' : null,
      address: phase === 'waiting' ? '192.0.2.1:4321' : null,
      nearby: phase === 'searching' ? [{ name: /Android/.test(navigator.userAgent) ? 'Mac mini' : 'Pixel', address: '192.0.2.1:4321' }] : [],
      emails: [], sign_in: [], created: 0 };
  },
  background_sync_status: () => ({ enabled: true, running: true, batteryOptimizationExempt: true }),
  open_background_sync_settings: () => undefined,
  relay_push: ({ action, id }) => {
    const phone = /Android/.test(navigator.userAgent);
    const peer = phone ? 'Mac mini' : 'Pixel';
    if (action === 'start') relayPhase = phone ? 'searching' : 'visible';
    if (action === 'select') relayPhase = 'requested';
    if (action === 'approve') relayPhase = 'verifying';
    if (action === 'cancel') relayPhase = 'idle';
    if (action === 'remove') relayPeers.delete(String(id));
    if (action !== 'status') relayChanged = Date.now();
    if (Date.now() - relayChanged > 3500 && action === 'status') {
      if (relayPhase === 'visible') relayPhase = 'requested';
      else if (relayPhase === 'verifying' || (phone && relayPhase === 'requested')) {
        relayPeers.set('example', peer);
        relayPhase = 'idle';
      }
    }
    const device = { id: 'example', name: peer, state: 'visible' };
    return { phase: relayPhase, devices: Array.from(relayPeers, ([id, name]) => ({ id, name, state: 'verified' })),
      nearby: relayPhase === 'searching' ? [device] : [], code: relayPhase === 'requested' ? '325091' : null,
      request: 'example', name: peer };
  },
  push_devices: ({ action, id }) => {
    if (action === 'start') pushScanStarted = Date.now();
    if (action === 'cancel') pushScanStarted = 0;
    if (action === 'confirm' && pushScanStarted) {
      mockPushDevices.push({ id: String(pushScanStarted), name: 'Mac mini', state: 'verified' });
      pushScanStarted = 0;
    }
    if (action === 'remove') {
      const index = mockPushDevices.findIndex((device) => device.id === id);
      if (index >= 0) mockPushDevices.splice(index, 1);
    }
    const found = pushScanStarted > 0 && Date.now() - pushScanStarted > 4000;
    return {
      phase: pushScanStarted ? (found ? 'found' : 'searching') : 'idle',
      devices: [...mockPushDevices], command: pushScanStarted ? 'satchel-push pair example' : null,
      candidate: found ? 'Mac mini' : null,
    };
  },
  oauth_status: (payload) => oauthStatus(String(payload.accountId)),
  start_oauth_flow: (payload) => {
    const input = payload.input as {
      account_id: string; purpose?: string | null; purposes?: string[] | null; offered?: string[] | null;
      wizard_step?: boolean | null;
    };
    const scopes = [...(oauthScopes.get(input.account_id) ?? defaultScopes(input.account_id))];
    const outlook = accounts.find((account) => account.id === input.account_id)?.provider === 'outlook';
    const set = input.purposes ?? [];
    const wanted = input.purpose ? [input.purpose, ...set] : set;
    // `requested_purposes`: Outlook's sign-in reads contacts already, and a set takes no required purpose.
    if ((outlook && wanted.includes('contacts')) || (set.length && input.purpose && input.purpose !== 'mail')) {
      throw new Error('backend.errors.oauthConfigurationInvalid');
    }
    // `?mockDeclinePermission=rules` unticks that box on the provider's consent screen.
    const declined = new URLSearchParams(typeof window === 'undefined' ? '' : window.location.search)
      .get('mockDeclinePermission')?.split(',') ?? [];
    for (const purpose of wanted.filter((entry) => !set.length || !declined.includes(entry))) {
      for (const scope of (outlook ? outlookPurposeScopes : googlePurposeScopes)[purpose] ?? []) {
        if (!scopes.includes(scope)) scopes.push(scope);
      }
    }
    const state = `flow-${oauthFlows.size + 1}`;
    const offered = set.length ? [...new Set([...(input.offered ?? []), ...set])] : [];
    // A newer attempt replaces the open ones of its account, and their wizard step.
    for (const [older, flow] of oauthFlows) {
      if (flow.accountId !== input.account_id) continue;
      supersededFlows.add(older);
      permissionSteps.delete(older);
    }
    oauthFlows.set(state, { accountId: input.account_id, scopes, offered });
    if (input.wizard_step && set.length) {
      permissionSteps.set(state, { state, account_id: input.account_id, selected: [...set], offered });
    }
    return { state, authorization_url: 'https://accounts.google.com/o/oauth2/v2/auth',
      expires_at: new Date(Date.now() + 900_000).toISOString(), browser_opened: true, browser_error: null };
  },
  poll_oauth_flow: (payload) => {
    const input = payload.input as { state: string };
    const flow = oauthFlows.get(input.state);
    if (!flow) return { status: 'failed', result: null, error: 'backend.errors.oauthFlowNotFound' };
    if (supersededFlows.has(input.state)) {
      return { status: 'failed', result: null, error: 'backend.errors.oauthFlowSuperseded' };
    }
    oauthScopes.set(flow.accountId, flow.scopes);
    const provider = accounts.find((account) => account.id === flow.accountId)?.provider;
    const needed = provider === 'outlook' ? outlookPurposeScopes : googlePurposeScopes;
    const left = flow.offered.filter((purpose) => !needed[purpose]?.every((scope) => flow.scopes.includes(scope)));
    dismissedPermissions.set(flow.accountId, [...new Set([...(dismissedPermissions.get(flow.accountId) ?? []), ...left])]);
    mockResumeApiRules(flow.accountId);
    return { status: 'completed', result: oauthStatus(flow.accountId), error: null };
  },
  sync_google_calendar: () => {
    const google = accounts.filter((account) => account.provider === 'gmail');
    let synced = 0;
    for (const account of google) {
      const scopes = googleScopes(account.id);
      if (scopes.includes(googleCalendarReadScope) || scopes.includes(googleCalendarWriteScope)) {
        synced += mirrorGoogleCalendar(account.id);
      }
    }
    return { accounts_checked: google.length, events_synced: synced, errors: [] };
  },
  sync_outlook_calendar: (payload) => {
    const outlook = accounts.filter((account) => account.provider === 'outlook'
      && (payload.accountId == null || account.id === payload.accountId));
    let synced = 0;
    for (const account of outlook) {
      if ((oauthScopes.get(account.id) ?? defaultScopes(account.id)).includes(outlookCalendarScope)) {
        synced += mirrorOutlookCalendar(account.id);
      }
    }
    return { accounts_checked: outlook.length, events_synced: synced, errors: [] };
  },
  // No mock account carries a CalDAV/CardDAV service, so the real command
  // would skip every one of them and report an empty pass.
  sync_groupware: () => ({
    accounts_checked: 0,
    calendars_found: 0,
    events_synced: 0,
    address_books_found: 0,
    contacts_synced: 0,
    task_lists_found: 0,
    tasks_synced: 0,
    task_summary: {
      lists: 0, pulled: 0, pushed: 0, removed: 0, conflicts: 0, restored: 0, failed: 0,
      read_only_dropped: 0, read_only_kept: 0, kept_local: 0, lists_gone: 0,
    },
    errors: [],
  }),
  inline_image_cache_status: () => ({
    missing: 0, missing_bytes: 0, cached: 0, estimated_seconds: 0,
    progress: { total: 0, done: 0, failed: 0, running: false, eta_seconds: null, paused_seconds: null, last_error: null, finished_reason: null },
  }),
  start_inline_image_backfill: () => null,
  stop_inline_image_backfill: () => null,
  get_notification_preferences: () => ({ ...notificationPreferences }),
  set_notification_preferences: ({ preferences }) => {
    notificationPreferences = { ...notificationPreferences, ...preferences as Partial<typeof notificationPreferences> };
    return null;
  },
  get_notification_overrides: () => [...notificationOverrides.values()],
  set_notification_override: ({ value }) => {
    const next = value as { subject_id: string; enabled: boolean | null; scope: string | null; sound: boolean | null };
    // Same validation as `save_override`: a subject, and no per-account "all".
    if (!String(next.subject_id ?? '').trim()) throw new Error('notification override subject must not be empty');
    if (next.scope !== null) {
      const scope = String(next.scope).trim().toLowerCase();
      if (!['inbox', 'vip', 'off'].includes(scope)) throw new Error(`unknown notification scope: ${next.scope}`);
      next.scope = scope;
    }
    // Like the backend, an override that inherits everything is not kept.
    if (next.enabled === null && next.scope === null && next.sound === null) notificationOverrides.delete(next.subject_id);
    else notificationOverrides.set(next.subject_id, { ...next });
    return null;
  },
  list_vip_senders: () => [...vipSenders].sort(),
  set_vip_sender: ({ email, isVip }) => {
    const address = normalizeVipAddress(String(email));
    if (!address.includes('@')) throw new Error('vip sender address is invalid');
    if (isVip) vipSenders.add(address);
    else vipSenders.delete(address);
    return null;
  },
  set_background_sync: () => null,
  tray_snapshot: mockTraySnapshot,
  open_tray_thread: () => null,
  open_tray_destination: () => null,
  act_on_tray_thread: ({ input }) => {
    const { thread_id: threadId, action } = input as { thread_id: string; action: string };
    if (action !== 'copy_otp' || notificationPreferences.otp_archive_on_copy) {
      dismissedTrayThreads.add(threadId);
    }
  },
  // The shell answers for itself; the mock answers for the device it runs on,
  // so a phone-sized run hides the tray and keyboard settings as a phone does.
  runtime_capabilities: () => {
    const agent = typeof navigator === 'undefined' ? '' : navigator.userAgent;
    const platform = /Android/.test(agent) ? 'android' : /iPhone|iPad/.test(agent) ? 'ios' : 'macos';
    const mobile = platform !== 'macos';
    // Production default: the plugin runtime is a Cargo feature that is off.
    return {
      platform, mobile, tray: !mobile, autostart: !mobile, single_instance: !mobile, plugins: false,
      native_crypto: !mobile, background_sync: mobile, contacts: true, file_associations: !mobile,
      deep_links: mobile, push: mobile, directory_backup: false, document_backup: false,
    };
  },
  get_app_update_preferences: () => ({ channel: appUpdateChannel, supported: true }),
  set_app_update_channel: (payload) => { appUpdateChannel = payload.channel as 'stable' | 'nightly'; },
  check_app_update: () => ({ channel: appUpdateChannel, version: null }),
  download_app_update: () => null,
  app_update_progress: () => 100,
  install_app_update: () => null,
  acknowledge_app_update_flush: () => null,
  /* --- accounts ------------------------------------------------------- */
  list_accounts: () => accounts.map(accountDto),
  add_account: ({ input }) => {
    const next = input as {
      display_name: string; label: string | null; email: string; provider: Account['provider'];
      config?: Record<string, unknown>; setup_id?: string | null;
    };
    const account: Account = {
      id: nextId('acc'), displayName: next.label ?? next.display_name, label: next.label,
      senderName: next.display_name, email: next.email, provider: next.provider, kind: 'email', color: '#4cd68a',
    };
    accounts.push(account);
    mockAdoptCertificatePins(next.setup_id, account.id, mockMailServers(next.config ?? {}));
    return accountDto(account);
  },
  deactivate_account: ({ accountId }) => {
    const index = accounts.findIndex((account) => account.id === accountId);
    if (index >= 0) accounts.splice(index, 1);
  },
  dismiss_permission_hint: ({ accountId, purposes }) => {
    const id = String(accountId);
    if (!accounts.some((account) => account.id === id)) throw new Error('backend.errors.accountNotFound');
    dismissedPermissions.set(id, [...new Set([...(dismissedPermissions.get(id) ?? []), ...(purposes as string[])])]);
  },
  // The mock completes a flow on its first poll, so none is ever left open.
  list_open_oauth_flows: () => [],
  pending_permission_step: () => [...permissionSteps.values()].at(-1) ?? null,
  finish_permission_step: (payload) => {
    const step = permissionSteps.get(String(payload.state));
    if (step && step.account_id === payload.accountId) permissionSteps.delete(step.state);
  },
  discover_account: ({ input }) => mockDiscoverAccount(input as Parameters<typeof mockDiscoverAccount>[0]),
  upsert_signature: ({ input }) => {
    const next = input as Omit<BackendSignature, 'id' | 'assets' | 'is_default'> & { id: string | null; is_default: boolean };
    const signature: BackendSignature = { ...next, id: next.id ?? nextId('sig'), assets: [],
      is_default: next.is_default ? 1 : 0, created_at: '', updated_at: '' };
    const index = signatures.findIndex((item) => item.id === signature.id);
    if (index >= 0) signatures[index] = signature;
    else signatures.push(signature);
    return signature;
  },
  // Like the Rust query: removed accounts take their quota with them.
  list_account_quotas: () => accounts.flatMap(account => {
    const quota = quotas.get(account.id);
    return quota ? [{ ...quota }] : [];
  }),
  // Like the Rust query: only accounts that still exist.
  list_local_only_workflow_accounts: () => accounts.flatMap(account => {
    const reason = localOnlyWorkflowAccounts.get(account.id);
    return reason ? [{ account_id: account.id, reason }] : [];
  }),
  get_account_visibility: () => accounts.map(account => ({
    account_id: account.id, policy: visibilityPolicies[account.id] ?? defaultVisibilityPolicy(),
    visible: accountVisible(account.id), local_date: localDate(new Date()),
  })),
  // The same refusals as AccountRepository::set_color / set_avatar.
  set_account_color: ({ accountId, color }) => {
    const account = accounts.find((item) => item.id === accountId);
    if (!account) throw new Error('backend.errors.accountNotFound');
    if (!/^#[0-9a-f]{6}$/i.test(String(color))) throw new Error('backend.errors.accountColorInvalid');
    account.color = String(color).toLowerCase();
  },
  set_account_avatar: ({ accountId, avatar }) => {
    const account = accounts.find((item) => item.id === accountId);
    if (!account) throw new Error('backend.errors.accountNotFound');
    if (avatar != null && (!/^data:image\/(png|jpeg|webp);base64,[A-Za-z0-9+/]+=*$/.test(String(avatar))
      || String(avatar).length > 96 * 1024)) throw new Error('backend.errors.accountAvatarInvalid');
    account.avatar = (avatar as string | null | undefined) ?? null;
  },
  // The same refusals as AccountRepository::set_names.
  set_account_names: ({ accountId, label, senderName }) => {
    const account = accounts.find((item) => item.id === accountId);
    if (!account) throw new Error('backend.errors.accountNotFound');
    const nextLabel = String(label ?? '').trim() || null;
    const nextSender = String(senderName ?? '').trim();
    const control = (char: string) => { const code = char.codePointAt(0)!; return code < 0x20 || (code >= 0x7f && code <= 0x9f); };
    const invalid = (value: string) => [...value].length > 120 || [...value].some(control);
    if ((nextLabel && invalid(nextLabel)) || invalid(nextSender)) throw new Error('backend.errors.accountNameInvalid');
    account.label = nextLabel;
    account.senderName = nextSender;
    account.displayName = nextLabel || nextSender || account.email;
  },
  get_account_sent_copy_mode: ({ accountId }) => sentCopyModes[accountId as string] ?? 'auto',
  set_account_sent_copy_mode: ({ accountId, mode }) => {
    sentCopyModes[accountId as string] = mode as 'auto' | 'append' | 'skip';
    persistence.write(sentCopySlot, sentCopyModes);
  },
  set_account_visibility: (payload) => {
    visibilityPolicies[payload.accountId as string] = JSON.parse(JSON.stringify(payload.policy)) as BackendAccountVisibilityPolicy;
    persistence.write(visibilitySlot, visibilityPolicies);
  },
  // MX answers for the onboarding preselection; every other domain has none.
  detect_mail_provider: ({ domain }) => ({
    'acme-workspace.test': 'gmail',
    'contoso.test': 'outlook',
  } as Record<string, string>)[String(domain).toLowerCase()] ?? null,
  update_account_password: ({ accountId }) => {
    if (!accounts.some((account) => account.id === accountId)) throw new Error('backend.errors.accountNotFound');
    return undefined;
  },
  get_account_connection_security: ({ accountId }) => {
    if (!accounts.some((account) => account.id === accountId)) throw new Error('backend.errors.accountNotFound');
    return {
      incoming: connectionSecurity[String(accountId)]?.incoming ?? null,
      smtp: connectionSecurity[String(accountId)]?.smtp ?? null,
      incoming_plaintext: false,
      smtp_plaintext: false,
    };
  },
  update_account_connection_security: ({ accountId, incoming, smtp }) => {
    if (!accounts.some((account) => account.id === accountId)) throw new Error('backend.errors.accountNotFound');
    try {
      mockConnectAccount(String(accountId));
    } catch (refusal) {
      throw { key: 'backend.errors.connectionSecurityCheckFailed', params: { reason: JSON.stringify(refusal) } };
    }
    connectionSecurity[String(accountId)] = { incoming: (incoming as string | null) ?? null, smtp: (smtp as string | null) ?? null };
    return undefined;
  },
  test_imap_connection: ({ input: raw }) => {
    const input = raw as { config: Record<string, unknown>; setup_id?: string | null };
    for (const server of mockMailServers(input.config)) {
      mockHandshake(input.setup_id ? `setup:${input.setup_id}` : null, server);
    }
    return { ok: true, folders: 3, folder_sample: ['INBOX', 'Sent', 'Archive'] };
  },
  // Keyed by kind (and "pop3"), like `capabilities_for`: feeds read and triage locally only.
  get_source_capabilities: () => {
    const email = { can_reply: true, can_forward: true, can_compose: true, has_folders: true, remote_flags: true,
      remote_archive: true, remote_delete: true, has_recipients: true, default_notify: true };
    const local = { can_reply: false, can_forward: false, can_compose: false, has_folders: false, remote_flags: false,
      remote_archive: false, remote_delete: false, has_recipients: false };
    return {
      email,
      pop3: { ...email, has_folders: false, remote_flags: false, remote_archive: false, remote_delete: false },
      webhook: { ...local, default_notify: true },
      script: { ...local, default_notify: false },
      rss: { ...local, default_notify: false },
    };
  },

  /* --- labs ----------------------------------------------------------- */
  list_labs_flags: () => LABS_FLAG_IDS.map((id) => ({ id, enabled: Boolean(labsFlags[id]) })),
  set_labs_flag: (payload) => {
    const { id, enabled } = input(payload) as { id: string; enabled: boolean };
    if (!(LABS_FLAG_IDS as readonly string[]).includes(id)) throw new Error('backend.errors.unexpected');
    labsFlags[id] = enabled;
    persistence.write(labsSlot, labsFlags);
    if (id === 'chats' && enabled) seedChats();
    return { id, enabled };
  },

  /* --- chats (Labs) --------------------------------------------------- */
  get_chat_meta: (payload) => {
    const threadId = payload.threadId as string;
    const thread = findThread(threadId);
    if (!thread) throw new Error('backend.errors.threadNotFound');
    const chat = chatThreads.get(threadId);
    if (!chat) throw new Error('backend.errors.threadNotFound');
    const own = accounts.find((account) => account.id === thread.accountId)?.email ?? '';
    const names = new Map((messages[threadId] ?? []).flatMap((message) => [message.from, ...message.to])
      .map((person) => [person.email.toLowerCase(), person.name] as const));
    const { recipients, baseline, untrusted, firstReply } = chatRecipients(threadId, own);
    return {
      thread_id: threadId,
      account_id: thread.accountId,
      own_address: own,
      group_id: chat.groupId,
      group_name: chat.groupName,
      members: recipients.map((address) => ({
        address,
        name: names.get(address) ?? null,
        encryption: chat.encrypted ? 'encrypt' : 'disable',
      })),
      own_key: chat.encrypted,
      own_key_id: chat.encrypted ? MOCK_CHAT_KEY_ID : null,
      own_key_unlocked: chat.encrypted && chatKeyUnlocked,
      encrypts: chat.encrypted,
      baseline_recipients: baseline,
      untrusted_message_ids: untrusted,
      recipients_changed: !sameSet(baseline, recipients),
      first_reply: firstReply,
      encryption_downgrade: chat.encryptedBefore && !chat.encrypted,
      reply_drafts: [],
    };
  },
  // The mock has no notifications to reply from, so nothing is ever kept.
  discard_chat_reply_drafts: () => undefined,
  send_chat_message: (payload) => {
    const scope = input(payload) as { thread_id: string; text: string; allow_unsigned?: boolean;
      expected_recipients: string[]; confirm_recipients?: boolean; allow_plaintext?: boolean };
    const { thread_id: threadId, text, allow_unsigned: allowUnsigned } = scope;
    if (!text.trim()) throw new Error('backend.errors.unexpected');
    const thread = findThread(threadId);
    const chat = chatThreads.get(threadId);
    if (!thread || !chat) throw new Error('backend.errors.threadNotFound');
    const account = accounts.find((entry) => entry.id === thread.accountId);
    const own = account?.email ?? '';
    // Like `confirmation_decision`: only to the recipients shown, and changes or plain text only when confirmed.
    const { recipients, baseline, firstReply } = chatRecipients(threadId, own);
    const changed = !sameSet(baseline, recipients) || firstReply;
    if (!sameSet(scope.expected_recipients ?? [], recipients)
      || (changed && !scope.confirm_recipients)
      || (chat.encryptedBefore && !chat.encrypted && !scope.allow_plaintext)) {
      throw new Error('backend.errors.chatConfirmationNeeded');
    }
    // Like `signing_decision`: an encrypted reply waits for the key or an explicit unsigned send.
    if (chat.encrypted && !chatKeyUnlocked && !allowUnsigned) throw new Error('backend.errors.pgpSigningKeyUnavailable');
    const now = new Date().toISOString();
    const messageId = nextId('msg');
    const sent: Message = {
      id: messageId,
      threadId,
      from: { name: account?.displayName ?? '', email: own },
      to: recipients.map((email) => ({ name: email, email })),
      subject: chat.groupName ? `Chat: ${chat.groupName}` : `Message from ${account?.displayName ?? own}`,
      bodyText: text.trimEnd(),
      bodyLoaded: true,
      timestamp: now,
      isRead: true,
      attachments: [],
    };
    messages[threadId] = [...(messages[threadId] ?? []), sent];
    thread.lastMessageAt = now;
    thread.lastMessageAtMs = Date.parse(now);
    thread.messageCount += 1;
    thread.snippet = sent.bodyText.slice(0, 180);
    return { status: 'sent', thread_id: threadId, message_id: messageId, queued_id: null, undo_until: null };
  },

  /* --- threads -------------------------------------------------------- */
  list_threads: (payload) => {
    const scope = input(payload);
    const accountId = scope.account_id as string | undefined;
    const rows = threads.filter(thread => {
      if (accountId ? thread.accountId !== accountId : !accountVisible(thread.accountId)) return false;
      if (scope.smart_bucket && (scope.smart_bucket === 'pinned'
        ? !thread.isStarred : classifySmartBucket(thread) !== scope.smart_bucket)) return false;
      return inThreadList(thread, scope);
    }).sort((a, b) => Date.parse(b.sortDate ?? b.lastMessageAt) - Date.parse(a.sortDate ?? a.lastMessageAt)
      || b.id.localeCompare(a.id));
    const backwards = !!scope.before_cursor;
    const cursor = (scope.before_cursor ?? scope.cursor) as { id: string; last_message_date: string } | undefined;
    const date = cursor?.last_message_date;
    const eligible = cursor ? rows.filter(row => {
      const comparison = (row.sortDate ?? row.lastMessageAt).localeCompare(date!) || row.id.localeCompare(cursor.id);
      return backwards ? comparison > 0 : comparison < 0;
    }) : rows;
    if (backwards) eligible.reverse();
    const limit = Math.min(1000, Math.max(1, Math.trunc(Number(scope.limit ?? 200))));
    const page = eligible.slice(0, limit);
    const hasMore = eligible.length > limit;
    const last = page.at(-1);
    const nextCursor = hasMore && last ? { id: last.id, last_message_date: last.sortDate ?? last.lastMessageAt } : null;
    if (backwards) page.reverse();
    return { threads: page.map(threadDto), next_cursor: nextCursor, has_more: hasMore };
  },
  // No second-tier cache in the fixture: the fresh page is the only truth.
  list_cached_threads: () => null,
  get_threads: (payload) => [...new Set(payload.threadIds as string[])]
    .flatMap(id => { const thread = findThread(id); return thread ? [threadDto(thread)] : []; }),
  get_thread: (payload) => {
    const thread = findThread(payload.threadId as string);
    if (!thread) throw new Error('backend.errors.threadNotFound');
    return threadDto(thread);
  },
  // The fixture has no Message-ID header; one per thread is enough to link to.
  message_link_target: (payload) => {
    const thread = findThread(payload.threadId as string);
    if (!thread) throw new Error('thread not found');
    return { thread_id: thread.id, subject: thread.subject, message_id: `${thread.id}@mock.satchel.test` };
  },
  resolve_message_link: (payload) => {
    const match = /^<?(.+)@mock\.satchel\.test>?$/.exec(String(payload.messageId ?? '').trim());
    return match && findThread(match[1]!) ? match[1] : null;
  },
  list_smart_inbox_summary: (payload) => {
    const accountId = payload.accountId as string | null | undefined;
    const inbox = threads
      .filter((thread) => thread.workflowState === 'inbox' && (accountId ? thread.accountId === accountId : accountVisible(thread.accountId))
        // A feed's items stay out of the Inbox unless the feed delivers there.
        && !(feedAccount(thread.accountId) && !threadInInbox(thread)))
      .sort(byDateDesc);
    const keys = ['priority', 'pinned', 'invitations', 'notifications', 'newsletter'] as const;
    const buckets = keys.flatMap((key) => {
      // Like the core's summary: a starred thread counts as Pinned as well as
      // in its own bucket, the same rows `list_threads` returns for 'pinned'.
      const rows = inbox.filter((thread) => key === 'pinned' ? thread.isStarred : classifySmartBucket(thread) === key);
      if (rows.length === 0) return [];
      return [{
        key,
        count: rows.length,
        unread_count: rows.reduce((sum, thread) => sum + thread.unreadCount, 0),
        preview_items: rows.slice(0, 4).map((thread) => ({
          id: thread.id,
          sender_name: thread.participants[0]?.name || thread.participants[0]?.email || '',
          sender_email: thread.participants[0]?.email ?? '',
          subject: thread.subject,
          unread_count: thread.unreadCount,
        })),
      }];
    });
    return { total_count: inbox.length, buckets };
  },
  transition_threads: (payload) => {
    const scope = input(payload);
    const receipts = new Map(((payload.readUndo as BackendReadUndoReceipt[] | null) ?? []).map((r) => [r.thread_id, r]));
    const read: BackendThreadReadResult[] = [];
    const rows = (scope.threads as Array<{ thread_id: string; from: WorkflowState }>) ?? [];
    const applied: string[] = [];
    const failed: Array<{ thread_id: string; code: string; found: WorkflowState | null; error: string }> = [];
    for (const row of rows) {
      // The core validates the edge before it looks at the thread.
      if (!canTransition(row.from, scope.to as WorkflowState)) {
        failed.push({
          thread_id: row.thread_id,
          code: 'invalid_transition',
          found: null,
          error: 'backend.errors.workflowInvalidTransition',
        });
        continue;
      }
      const thread = findThread(row.thread_id);
      if (!thread) {
        failed.push({ thread_id: row.thread_id, code: 'not_found', found: null, error: 'backend.errors.threadNotFound' });
        continue;
      }
      // Compare-and-swap on `from`, like the core.
      if (thread.workflowState !== row.from) {
        failed.push({
          thread_id: row.thread_id,
          code: 'state_changed',
          found: thread.workflowState,
          error: JSON.stringify({
            key: 'backend.errors.workflowStateChanged',
            params: { expected: row.from, found: thread.workflowState },
          }),
        });
        continue;
      }
      thread.workflowState = scope.to as WorkflowState;
      thread.workflowChangedAt = new Date().toISOString();
      thread.snoozeUntil = (scope.snooze_until as string | null) ?? undefined;
      // Done includes Read, committed with the transition like the backend does.
      const receipt = receipts.get(thread.id);
      if (scope.to === 'done') read.push(changeRead(thread, true));
      else if (receipt) read.push(changeRead(thread, !receipt.is_read, receipt));
      // A transition changes the stamp, which ends the Undo of a folder move.
      supersedeFolderReceipts([thread.id]);
      applied.push(thread.id);
    }
    return { applied, failed, ...(read.length ? { read } : {}) };
  },
  set_threads_read: (payload) => {
    const isRead = input(payload).is_read as boolean;
    return ids(payload).flatMap((id) => {
      const thread = findThread(id);
      return thread ? [changeRead(thread, isRead)] : [];
    });
  },
  undo_threads_read: ({ receipts }) => (receipts as BackendReadUndoReceipt[]).flatMap((receipt) => {
    const thread = findThread(receipt.thread_id);
    return thread?.accountId === receipt.account_id ? [changeRead(thread, !receipt.is_read, receipt)] : [];
  }),
  set_threads_starred: (payload) => {
    const starred = input(payload).starred as boolean;
    for (const id of ids(payload)) {
      const thread = findThread(id);
      if (thread) thread.isStarred = starred;
    }
  },
  set_thread_category: (payload) => {
    const thread = findThread(payload.threadId as string);
    if (thread) thread.category = (payload.category ?? null) as Thread['category'];
  },
  set_threads_muted: (payload) => {
    const muted = input(payload).muted as boolean;
    for (const id of ids(payload)) {
      const thread = findThread(id);
      if (!thread) continue;
      thread.isMuted = muted;
      // Muting reads the thread, like the backend's single transaction.
      if (muted) changeRead(thread, true);
    }
  },
  set_thread_priority: (payload) => {
    const scope = input(payload);
    const thread = findThread(scope.thread_id as string);
    if (thread) thread.priority = scope.priority as Thread['priority'];
  },
  update_thread_organization: (payload) => {
    const scope = input(payload);
    const thread = findThread(scope.thread_id as string);
    if (!thread) return;
    thread.boardPosition = (scope.board_position as number | null) ?? undefined;
    thread.assignee = (scope.assignee as string | null) ?? undefined;
    thread.sharedWith = (scope.shared_with as string[] | undefined) ?? [];
  },
  trash_threads: (payload) => {
    supersedeFolderReceipts(ids(payload));
    const removed: Thread[] = [];
    for (const id of ids(payload)) {
      const index = threads.findIndex((thread) => thread.id === id);
      if (index >= 0) removed.push(...threads.splice(index, 1));
    }
    if (!removed.length) return { undo_token: null, undo_thread_ids: [], permanently_deleted: [] };
    const token = `trash-${++nextTrashReceipt}`;
    trashReceipts.set(token, removed);
    return { undo_token: token, undo_thread_ids: removed.map((thread) => thread.id), permanently_deleted: [] };
  },
  undo_trash: (payload) => {
    const token = payload.receiptId as string;
    if (supersededReceipts.has(token)) throw new Error('backend.errors.mailUndoUnavailable');
    // A folder move puts the mail back where it was and leaves the workflow alone.
    for (const entry of folderMoveReceipts.get(token) ?? []) entry.thread.mailboxNames = entry.folders;
    folderMoveReceipts.delete(token);
    const restored = trashReceipts.get(token) ?? [];
    for (const thread of restored) if (!findThread(thread.id)) threads.push(thread);
    trashReceipts.delete(token);
    // Undoing Spam unlearns what it taught, as the backend's ledger does.
    for (const id of spamReceiptThreads.get(token) ?? []) spamTraining.delete(id);
    spamReceiptThreads.delete(token);
  },
  mark_threads_spam: (payload) => {
    supersedeFolderReceipts(ids(payload));
    const removed: Thread[] = [];
    for (const id of ids(payload)) {
      const index = threads.findIndex((thread) => thread.id === id);
      if (index >= 0) removed.push(...threads.splice(index, 1));
    }
    // Same receipt shape and Undo path as the backend, which reuses trash receipts.
    const token = `spam-${++nextTrashReceipt}`;
    trashReceipts.set(token, removed);
    const learned = removed.map((thread) => thread.id).filter((id) => spamTraining.get(id) !== 'spam');
    for (const id of learned) spamTraining.set(id, 'spam');
    spamReceiptThreads.set(token, learned);
    return { undo_token: token, undo_thread_ids: removed.map((thread) => thread.id), permanently_deleted: [] };
  },
  mark_threads_not_spam: (payload) => {
    const threadIds = [...new Set(ids(payload).map((id) => id.trim()).filter(Boolean))];
    const moved: string[] = [];
    const restored: string[] = [];
    const token = `not-spam-${++nextNotSpamReceipt}`;
    const before: NonNullable<ReturnType<typeof notSpamReceipts.get>> = [];
    for (const id of threadIds) {
      const thread = findThread(id);
      if (!thread) continue;
      before.push({
        thread, label: spamTraining.get(id), folders: [...thread.mailboxNames], state: thread.workflowState,
        likely: Boolean(thread.likelySpam), moved: Boolean(thread.spamMoved),
      });
      spamTraining.set(id, 'ham');
      thread.likelySpam = false;
      if (thread.spamMoved) restored.push(id);
      thread.spamMoved = false;
      const folders = thread.mailboxNames ?? [];
      if (folders.some((name) => SPAM_FOLDER_NAME.test(name.split('/').at(-1)?.trim() ?? ''))) {
        thread.mailboxNames = ['INBOX'];
        thread.workflowState = 'inbox';
        thread.workflowChangedAt = new Date().toISOString();
        moved.push(id);
      }
    }
    notSpamReceipts.set(token, before);
    return {
      thread_ids: threadIds,
      moved_thread_ids: moved,
      undo_token: token,
      move_receipts: [],
      restored_thread_ids: restored,
    };
  },
  undo_not_spam: (payload) => {
    const receipt = input(payload).receipt as { undo_token?: string | null } | undefined;
    const token = receipt?.undo_token ?? '';
    for (const entry of notSpamReceipts.get(token) ?? []) {
      if (entry.label) spamTraining.set(entry.thread.id, entry.label);
      else spamTraining.delete(entry.thread.id);
      entry.thread.mailboxNames = entry.folders;
      entry.thread.workflowState = entry.state;
      entry.thread.likelySpam = entry.likely;
      entry.thread.spamMoved = entry.moved;
    }
    notSpamReceipts.delete(token);
  },
  get_spam_filter_status: () => spamFilterStatus(),
  set_spam_filter_mode: (payload) => {
    const mode = input(payload).mode as string;
    if (mode !== 'off' && mode !== 'mark' && mode !== 'move') throw new Error('backend.errors.spamFilterUnavailable');
    spamFilterMode = mode;
  },
  move_threads_to_folder: (payload) => {
    const scope = input(payload);
    const target = String(scope.target_folder_id ?? '');
    const name = mockFolderName(target) ?? target;
    supersedeFolderReceipts(ids(payload));
    const before: Array<{ thread: Thread; folders: string[] }> = [];
    for (const id of ids(payload)) {
      const thread = findThread(id);
      if (!thread) continue;
      before.push({ thread, folders: [...(thread.mailboxNames ?? [])] });
      thread.mailboxNames = [name];
    }
    const token = `move-${++nextTrashReceipt}`;
    folderMoveReceipts.set(token, before);
    return {
      undo_token: before.length ? token : null,
      undo_thread_ids: before.map((entry) => entry.thread.id),
      permanently_deleted: [],
    };
  },
  dismiss_mobile_notifications: () => undefined,
  get_sender_preference: (payload) => {
    const email = (payload.senderEmail as string) ?? '';
    const stored = senderPreferences.get(email);
    return {
      sender_email: email,
      category: (stored?.category ?? null) as null,
      is_priority: stored?.isPriority ?? false,
    };
  },
  set_sender_preference: (payload) => {
    const scope = input(payload);
    const email = scope.sender_email as string;
    const previous = senderPreferences.get(email) ?? { category: null, isPriority: false };
    senderPreferences.set(email, {
      category: (scope.category as string | null | undefined) ?? previous.category,
      isPriority: (scope.is_priority as boolean | undefined) ?? previous.isPriority,
    });
  },
  run_rules_for_thread: () => [],
  run_rules_for_threads: () => [],

  /* --- messages ------------------------------------------------------- */
  list_messages_preview: (payload) =>
    (messages[payload.threadId as string] ?? []).map(messageDto),
  load_thread_messages: (payload) => {
    const scope = input(payload);
    const list = messages[scope.thread_id as string] ?? [];
    const count = Number(scope.body_count ?? 1);
    const latest = list.filter((message) => !message.isDraft).slice(-count);
    const drafts = list.filter((message) => message.isDraft);
    return {
      messages: list.map(messageDto),
      bodies: [...latest, ...drafts].map(messageBodyDto),
    };
  },
  list_message_bodies: (payload) => {
    const wanted = new Set((input(payload).message_ids as string[] | undefined) ?? []);
    return Object.values(messages)
      .flat()
      .filter((message) => wanted.has(message.id))
      .map(messageBodyDto);
  },
  load_message_body: (payload) => {
    const id = input(payload).message_id as string;
    const message = Object.values(messages).flat().find((entry) => entry.id === id);
    if (!message) throw new Error('message not found');
    const fetched = restoreServerBody(message);
    return { body_text: message.bodyText, body_html: message.bodyHtml ?? null, fetched };
  },
  /*
   * The seeded messages carry attachments, and returning none left the
   * attachment card — preview, open, save — unreachable in the mock, so
   * nothing exercised it and nobody saw it while building.
   */
  list_attachments_for_messages: (payload) => {
    const ids = new Set((payload.messageIds as string[] | undefined) ?? []);
    return Object.values(messages)
      .flat()
      .filter((message) => ids.has(message.id))
      .flatMap((message) => message.attachments.map((attachment) => ({
        id: attachment.id,
        message_id: message.id,
        filename: attachment.filename,
        content_type: attachment.contentType,
        size: attachment.size,
        content_id: null,
        is_inline: attachment.isInline ? 1 : 0,
        cached_path: null,
      })));
  },
  /*
   * A 2x2 PNG is enough: the card only has to receive bytes it can decode.
   * PDFs use a valid two-page fixture; other files answer with their name,
   * which is enough for a plain `.txt` or an unknown type.
   */
  download_attachment: (payload) => {
    const id = (input(payload).attachment_id as string | undefined) ?? '';
    const attachment = Object.values(messages)
      .flat()
      .flatMap((message) => message.attachments)
      .find((entry) => entry.id === id);
    const filename = attachment?.filename ?? 'attachment.bin';
    const isImage = attachment?.contentType.startsWith('image/') ?? false;
    return {
      filename,
      mime_type: attachment?.contentType ?? 'application/octet-stream',
      data_base64: isImage ? MOCK_PNG_BASE64 : attachment?.contentType === 'application/pdf' ? MOCK_PDF_BASE64 : btoa(MOCK_FILE_TEXT[id] ?? filename),
      cached_path: null,
    };
  },
  /*
   * The browser has no file clipboard; the words go where it lets them (a
   * test without a gesture is refused, and that is fine), and the answer is
   * the desktop's: one file per picture.
   */
  write_rich_clipboard: (payload) => {
    const request = input(payload) as { text?: string; images?: unknown[] };
    void globalThis.navigator?.clipboard?.writeText?.(request.text ?? '').catch(() => undefined);
    const images = request.images?.length ?? 0;
    return { image_mode: images ? 'files' : 'none', images, skipped: 0 };
  },
  // The mock keeps nothing local, so every file counts as a download.
  download_attachment_within: (payload) => {
    const id = (input(payload).attachment_id as string | undefined) ?? '';
    const size = Object.values(messages).flat().flatMap((message) => message.attachments)
      .find((entry) => entry.id === id)?.size;
    return size === undefined || size > (payload.maxRemoteBytes as number)
      ? null
      : handlers.download_attachment!(payload);
  },
  list_attachment_archive: () => ({
    entries: MOCK_ARCHIVE_ENTRIES.map(({ content: _content, ...entry }) => entry),
    total_entries: MOCK_ARCHIVE_ENTRIES.length,
    preview_limit_bytes: 8 * 1024 * 1024,
  }),
  read_attachment_archive_entry: (payload) => {
    const index = input(payload).index as number;
    const entry = MOCK_ARCHIVE_ENTRIES.find((candidate) => candidate.index === index);
    if (!entry || entry.is_dir) throw new Error('backend.errors.archiveUnreadable');
    if (entry.encrypted) throw new Error('backend.errors.archiveEntryEncrypted');
    return { name: entry.name, data_base64: entry.name.endsWith('.png') ? MOCK_PNG_BASE64 : entry.content };
  },
  export_message: () => null,
  // Two fixed mail files, HTML and (`-plain.eml`) text, each with a link that asks before opening.
  open_message_file: ({ path }) => ({
    path: String(path),
    subject: 'Statement attached',
    from_address: 'billing@example.net',
    from_name: 'Billing',
    to_addresses: ['you@example.com'],
    cc_addresses: [],
    date_rfc3339: '2026-01-15T09:30:00Z',
    body_html: String(path).endsWith('-plain.eml') ? null
      : '<p>Your statement is ready.</p><p><a href="https://login.example.net/statement">https://bank.example.com</a></p>',
    body_text: String(path).endsWith('-plain.eml') ? 'Your statement is ready: http://192.0.2.7:8080/statement' : null,
    attachments: [],
  }),
  get_message_source: (payload) => {
    const id = payload.messageId as string;
    const message = Object.values(messages).flat().find((entry) => entry.id === id);
    return {
      message_id: id,
      raw: `Subject: ${message?.subject ?? ''}\r\n\r\n${message?.bodyText ?? ''}`,
      truncated: false,
    };
  },
  thread_eml_attachments: (payload) => [...new Set(payload.threadIds as string[])].flatMap((threadId) => {
    const message = (messages[threadId] ?? [])
      .filter((entry) => !entry.isDraft)
      .sort((a, b) => b.timestamp.localeCompare(a.timestamp))[0];
    return message ? [mockEmlAttachment(message)] : [];
  }),
  message_eml_attachments: (payload) => [...new Set(payload.messageIds as string[])].flatMap((messageId) => {
    const message = Object.values(messages).flat().find((entry) => entry.id === messageId && !entry.isDraft);
    return message ? [mockEmlAttachment(message)] : [];
  }),
  server_search: (payload) => {
    const request = input(payload);
    const accountId = String(request.account_id);
    const account = accounts.find(account => account.id === accountId);
    if (!account) throw new Error('account not found');
    if (!['gmail', 'outlook'].includes(account.provider)) return { hits: [], unsupported: [] };
    const query = String(request.query ?? '').trim();
    // Eligibility comes first, as in the backend: no request, so no failure either.
    const { plan, unsupported } = planMockRemoteSearch(planMockSearch(query), {
      accountText: `${account.email} ${account.displayName ?? ''} ${account.label ?? ''}`.toLowerCase(),
      provider: account.provider as 'gmail' | 'outlook',
      workflowLabels: account.provider === 'gmail' && !localOnlyWorkflowAccounts.has(account.id),
    });
    if (!plan || planIsEmpty(plan)) return { hits: [], unsupported };
    if (typeof window !== 'undefined' && new URLSearchParams(window.location.search).get('mockServerSearchFailure') === accountId) {
      throw new Error('network is unreachable');
    }
    const local = handlers.search_message_hits!({ input: { query: String(request.query ?? '').trim(), account_id: accountId, limit: 500 } }) as { hits: Array<{ id: string }> };
    const known = new Set(local.hits.map(hit => hit.id));
    const hits = serverMessages.filter(entry => entry.accountId === accountId
      && !known.has(entry.message.id)
      && matchesMockSearch(plan, mockSearchContext(entry.message, entry.thread))).map(({ remoteId, message }) => ({
      remote_id: remoteId, subject: message.subject, snippet: message.bodyText,
      from: message.from.email, date: message.timestamp,
    }));
    return { hits, unsupported };
  },
  // The mock answers at once, so there is never a search left to stop.
  cancel_server_search: () => undefined,
  fetch_server_search_hit: (payload) => {
    const request = input(payload);
    const entry = serverMessages.find(entry => entry.accountId === request.account_id && entry.remoteId === request.remote_id);
    if (!entry) throw new Error('message not found on server');
    const local = messages[entry.thread.id]?.find(message => message.id === entry.message.id);
    if (local) {
      restoreServerBody(local);
    } else {
      threads.push({ ...entry.thread });
      messages[entry.thread.id] = [{ ...entry.message }];
    }
    return { message_id: entry.message.id, thread_id: entry.thread.id };
  },
  search_message_hits: (payload) => {
    const request = input(payload);
    const query = String(request.query ?? '').trim();
    const plan = planMockSearch(query);
    const notes = plan.warnings;
    const accountId = request.account_id;
    const listScope = (request.list_scope ?? null) as Record<string, unknown> | null;
    const cursor = request.cursor as { date: string; id: string } | null;
    const limit = Math.max(1, Math.min(500, Number(request.limit ?? 50)));
    const seen = new Set<string>();
    const hits = Object.values(messages).flat().filter((message) => {
      const thread = findThread(message.threadId);
      if (!query || planIsEmpty(plan) || !thread || (accountId ? thread.accountId !== accountId : !accountVisible(thread.accountId))) return false;
      if (listScope && !inThreadList(thread, listScope)) return false;
      return matchesMockSearch(plan, mockSearchContext(message, thread));
    }).sort((left, right) => right.timestamp.localeCompare(left.timestamp) || right.threadId.localeCompare(left.threadId) || right.id.localeCompare(left.id))
      .filter((message) => {
        if (seen.has(message.threadId)) return false;
        seen.add(message.threadId);
        return true;
      }).filter((message) => !cursor || message.timestamp < cursor.date || (message.timestamp === cursor.date && message.threadId < cursor.id))
      .slice(0, limit + 1)
      .map((message) => ({
        id: message.id,
        thread_id: message.threadId,
        subject: message.subject,
        snippet: message.bodyText.slice(0, 180),
        from_name: message.from.name,
        from_address: message.from.email,
        date: message.timestamp,
        is_read: message.isRead,
        is_draft: Boolean(message.isDraft),
        workflow_state: findThread(message.threadId)?.workflowState ?? 'inbox',
        folder_type: '',
      }));
    const has_more = hits.length > limit;
    hits.length = Math.min(hits.length, limit);
    const last = hits.at(-1);
    return { hits, warnings: notes, has_more, next_cursor: has_more && last ? { rank_cost: 0, date: last.date, id: last.thread_id } : null };
  },

  /* --- outbox --------------------------------------------------------- */
  list_outbox: () => outbox.filter((item) => item.action_type === 'send_message').map((item) => ({ ...item })),
  list_failed_sync_actions: () => outbox.filter((item) => item.action_type !== 'send_message' && item.status === 'failed').map((item) => ({ ...item })),
  discard_failed_sync_action: (payload) => {
    const index = outbox.findIndex((item) => item.id === payload.id && item.action_type !== 'send_message'
      && item.status === 'failed' && (item.mutation_kind !== 'append_sent'
        || item.last_error === 'backend.errors.sentCopyHeldAfterRestore'
        || item.last_error === 'backend.errors.sentCopyUnverified'));
    if (index < 0) throw new Error('backend.errors.outboxActionCannotBeDiscarded');
    outbox.splice(index, 1);
  },
  retry_outbox_action: (payload) => {
    const index = outbox.findIndex((item) => item.id === payload.id);
    if (index >= 0) outbox.splice(index, 1);
  },
  cancel_outbox_action: (payload) => {
    const index = outbox.findIndex((item) => item.id === payload.id);
    if (index < 0) throw new Error('outbox action not found');
    outbox.splice(index, 1);
    const draft = queuedDrafts.get(payload.id as string);
    if (draft) putDraft({ ...draft, scheduled_for: null });
    queuedDrafts.delete(payload.id as string);
  },
  retry_failed_sync_actions: () => {
    const failed = outbox.filter((item) =>
      item.action_type !== 'send_message'
      && item.status === 'failed'
      && item.last_error !== 'backend.errors.sentCopyHeldAfterRestore'
      && item.last_error !== 'backend.errors.sentCopyUnverified');
    for (const item of failed) {
      item.status = 'pending';
      item.retry_count = 0;
      item.next_retry_at = null;
      item.last_error = null;
    }
    return failed.length;
  },
  undo_outbox_send: (payload) => takeQueuedDraft(payload.id as string),

  /* --- drafts --------------------------------------------------------- */
  list_drafts: () => drafts.map((draft) => ({ ...draft })),
  load_draft: (payload) => {
    const queued = [...queuedDrafts].find(([, draft]) => draft.id === payload.id);
    if (queued) return payload.forDiscardUndo ? null : { ...takeQueuedDraft(queued[0]), send_cancelled: true };
    return drafts.find((draft) => draft.id === payload.id) ?? null;
  },
  save_draft: (payload) => {
    const scope = input(payload);
    assertDraftRevision(scope.id, scope.expected_revision);
    assertDraftNotQueued(scope.id);
    const { expected_revision: _expected, ...fields } = scope;
    return putDraft(draftFromInput(fields));
  },
  // One window in the browser: every claim succeeds and nothing else holds a draft.
  claim_draft_editor: () => true,
  release_draft_editor: () => undefined,
  focus_draft_editor: () => false,
  delete_draft: (payload) => {
    for (const [id, draft] of queuedDrafts) {
      if (draft.id === payload.id) takeQueuedDraft(id);
    }
    const index = drafts.findIndex((draft) => draft.id === payload.id);
    const threadId = index >= 0 ? drafts[index]!.thread_id : null;
    if (index >= 0) drafts.splice(index, 1);
    removeDraftMessage(payload.id as string);
    dropOwnDraftThread(threadId);
    return false;
  },

  stage_recovery_attachment: ({ key, id, contentBase64 }) => updateRecoveryFiles((files) => {
    (files[key as string] ??= {})[id as string] = contentBase64 as string;
  }),
  missing_recovery_attachments: ({ key, files }) => {
    const staged = persistence.read(recoveryFilesSlot)[key as string] ?? {};
    return (files as { id: string; size: number }[])
      .filter(({ id, size }) => !(id in staged) || base64ByteLength(staged[id]!) !== size)
      .map(({ id }) => id);
  },
  read_recovery_attachment: ({ key, id }) => {
    const content = persistence.read(recoveryFilesSlot)[key as string]?.[id as string];
    if (content === undefined) throw new Error('recovery file not found');
    return content;
  },
  release_recovery_attachments: ({ key }) => updateRecoveryFiles((files) => {
    delete files[key as string];
  }),
  // No grace period: one window, so nothing is staged behind a sweep's back.
  sweep_recovery_attachments: ({ keys }) => updateRecoveryFiles((files) => {
    for (const key of Object.keys(files)) {
      if (!(keys as string[]).includes(key)) delete files[key];
    }
  }),

  /* --- topics --------------------------------------------------------- */
  list_topics: () => topics.map((topic) => {
    const timeline = topicTimeline[topic.id] ?? [];
    const hidden = timeline.filter(item => {
      const thread = item.thread_id ? findThread(item.thread_id) : undefined;
      return thread && !accountVisible(thread.accountId);
    });
    return hidden.length ? { ...topic,
      item_count: Math.max(0, topic.item_count - hidden.length),
      unread_count: Math.max(0, topic.unread_count - hidden.reduce((sum, item) => sum + item.unread_count, 0)),
      last_sender_name: null, last_sender_email: null,
    } : { ...topic };
  }),
  get_topic_timeline: (payload) => (topicTimeline[payload.topicId as string] ?? []).filter(item => {
    if (!item.thread_id) return true;
    const thread = findThread(item.thread_id);
    return thread ? accountVisible(thread.accountId) : true;
  }),
  list_topic_memberships: (payload) => {
    const scope = input(payload);
    return topicLinks.filter((link) => link.item_type === scope.item_type
      && (scope.item_ids as string[]).includes(link.item_id)).map(({ topic_id, item_id }) => ({ topic_id, item_id }));
  },
  add_topic_items: (payload) => {
    const scope = input(payload);
    return (scope.item_ids as string[]).flatMap((id) => {
      const receipt = changeTopicLink(scope.topic_id as string, scope.item_type as string, id, true, String(scope.added_by ?? 'user'));
      return receipt ? [receipt] : [];
    });
  },
  remove_topic_item: (payload) => {
    const scope = input(payload);
    return changeTopicLink(scope.topic_id as string, scope.item_type as string, scope.item_id as string, false);
  },
  undo_topic_memberships: (payload) => {
    const scope = input(payload);
    const topicId = scope.topic_id as string;
    const itemType = scope.item_type as string;
    if (!topics.some((topic) => topic.id === topicId)) return [];
    return (scope.receipts as { item_id: string; revision: string }[]).flatMap((receipt) => {
      if (topicVersions.get(topicLinkKey(topicId, itemType, receipt.item_id)) !== receipt.revision) return [];
      const changed = changeTopicLink(topicId, itemType, receipt.item_id, scope.restore as boolean, 'user', scope.restore as boolean);
      return changed ? [receipt.item_id] : [];
    });
  },
  delete_topic: ({ id }) => {
    const index = topics.findIndex((topic) => topic.id === id);
    if (index >= 0) topics.splice(index, 1);
    delete topicTimeline[id as string];
    for (let i = topicLinks.length - 1; i >= 0; i--) {
      const link = topicLinks[i]!;
      if (link.topic_id !== id) continue;
      topicLinks.splice(i, 1);
    }
    for (const key of topicVersions.keys()) {
      if (JSON.parse(key)[0] !== id) continue;
      topicVersions.delete(key);
      removedTopicItems.delete(key);
    }
  },
  list_topic_files: () => [],

  /* --- composer ------------------------------------------------------- */
  send_message: (payload) => {
    const scope = input(payload);
    const accountId = payload.accountId as string;
    const recipients = (scope.to as string[] | undefined) ?? [];
    // Like the backend: Cc or Bcc alone is enough.
    const copies = [...((scope.cc as string[] | undefined) ?? []), ...((scope.bcc as string[] | undefined) ?? [])];
    if (recipients.length === 0 && copies.length === 0) throw new Error('missing recipient');

    if ((typeof scope.draft_id === 'string') !== (typeof payload.expectedRevision === 'number')) {
      throw new Error('backend.errors.draftChangedElsewhere');
    }
    assertDraftRevision(scope.draft_id, payload.expectedRevision);
    assertDraftNotQueued(scope.draft_id);
    const scheduledFor = (scope.scheduled_for as string | null) ?? null;
    const messageId = nextId('msg');
    if (scheduledFor) {
      const queuedId = nextId('outbox');
      const draft = putDraft(draftFromInput({ ...scope, account_id: accountId, id: scope.draft_id ?? nextId('draft') }));
      queuedDrafts.set(queuedId, draft);
      outbox.unshift({
        id: queuedId,
        account_id: accountId,
        action_type: 'send_message',
        status: 'scheduled',
        retry_count: 0,
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
        recipients,
        subject: (scope.subject as string) ?? '',
        last_error: null,
        next_retry_at: null,
        scheduled_for: scheduledFor,
      });
      return {
        status: 'scheduled',
        thread_id: (scope.thread_id as string) ?? '',
        message_id: messageId,
        queued_id: queuedId,
      };
    }

    // Like the backend without a network: the SMTP attempt fails with a
    // transient error, the send stays queued for a retry (`Outcome::Retry`).
    if (typeof navigator !== 'undefined' && navigator.onLine === false) {
      const queuedId = nextId('outbox');
      const draft = putDraft(draftFromInput({ ...scope, account_id: accountId, id: scope.draft_id ?? nextId('draft') }));
      queuedDrafts.set(queuedId, draft);
      outbox.unshift({
        id: queuedId,
        account_id: accountId,
        action_type: 'send_message',
        status: 'pending',
        retry_count: 1,
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
        recipients,
        subject: (scope.subject as string) ?? '',
        last_error: 'network is unreachable',
        next_retry_at: new Date(Date.now() + 60_000).toISOString(),
        scheduled_for: null,
      });
      return { status: 'queued', thread_id: (scope.thread_id as string) ?? '', message_id: messageId, queued_id: queuedId };
    }
    const account = accounts.find((entry) => entry.id === accountId);
    const threadId = (scope.thread_id as string | null) || nextId('th');
    const now = new Date().toISOString();
    const signed = mockSignedBody(scope);
    const sent: Message = {
      id: messageId,
      threadId,
      from: {
        name: (scope.from_name as string) || account?.displayName || '',
        email: (scope.from_address as string) || account?.email || '',
      },
      to: recipients.map((email) => ({ name: email, email })),
      subject: (scope.subject as string) ?? '',
      bodyText: signed.body,
      bodyHtml: signed.bodyHtml ?? undefined,
      bodyLoaded: true,
      timestamp: now,
      isRead: true,
      attachments: [],
    };
    messages[threadId] = [...(messages[threadId] ?? []), sent];

    // Like the backend: sending leaves an existing thread alone unless the
    // sender explicitly requested a follow-up in Later.
    const awaitsReply = Boolean(scope.follow_up_at);
    const thread = findThread(threadId);
    if (thread) {
      thread.lastMessageAt = now;
      thread.messageCount += 1;
      thread.snippet = sent.bodyText.slice(0, 180);
      // A new mail sent from its draft's own thread starts the conversation there.
      if (ownDraftThreads.delete(threadId)) {
        thread.workflowState = awaitsReply ? 'waiting' : 'done';
        thread.mailboxNames = [...thread.mailboxNames, 'Sent'];
      } else if (awaitsReply) thread.workflowState = 'waiting';
    } else {
      threads.unshift({
        id: threadId,
        accountId,
        subject: sent.subject,
        participants: [sent.from, ...sent.to],
        snippet: sent.bodyText.slice(0, 180),
        lastMessageAt: now,
        lastMessageAtMs: Date.parse(now),
        messageCount: 1,
        unreadCount: 0,
        hasAttachments: false,
        workflowState: awaitsReply ? 'waiting' : 'done',
        priority: 1,
        mailboxNames: ['Sent'],
      });
    }

    // A sent draft is gone, from the drafts list and from its thread.
    const draftId = scope.draft_id as string | null;
    if (draftId) {
      const index = drafts.findIndex((draft) => draft.id === draftId);
      const draftThread = index >= 0 ? drafts[index]!.thread_id : null;
      if (index >= 0) drafts.splice(index, 1);
      removeDraftMessage(draftId);
      removedDraftMessages.delete(draftId);
      dropOwnDraftThread(draftThread);
    }

    return { status: 'sent', thread_id: threadId, message_id: messageId, queued_id: null };
  },
  resolve_signature: (payload) => resolveMockSignature(input(payload)),
  list_signatures: (payload) => signatures.filter((signature) => !payload.accountId || signature.account_id === payload.accountId),
  list_signature_assignments: () => [],
  list_signature_suggestions: () => [],
  discover_signature_suggestions: () => [],
  list_templates: () => [],
  list_aliases: () => [],
  list_smime_certificates: () => [],
  list_pgp_keys: () => pgpKeys.map((key) => pgpKeyDto(key)),
  // The chat fixture's own key keeps its fixed passphrase; stored keys use theirs.
  unlock_pgp_keys: (payload) => {
    const { key_id: keyId, passphrase } = input(payload) as { key_id: string | null; passphrase: string | null };
    if (keyId === MOCK_CHAT_KEY_ID && passphrase === MOCK_CHAT_KEY_PASSPHRASE) {
      chatKeyUnlocked = true;
      return { unlocked: 1, key_ids: [MOCK_CHAT_KEY_ID] };
    }
    const targets = pgpKeys.filter((key) => key.key_type === 'private' && (keyId ? key.id === keyId : true));
    const opened: string[] = [];
    for (const key of targets) {
      if (key.protection !== (passphrase ?? key.stored ?? '')) continue;
      pgpUnlocked.add(key.id);
      opened.push(key.id);
    }
    if (opened.length === 0) {
      if (passphrase) throw new Error('backend.errors.pgpPassphraseMismatch');
      throw new Error(targets.length === 0 ? 'backend.errors.pgpNoPrivateKeys' : 'backend.errors.pgpStoredPassphraseRejected');
    }
    return { unlocked: opened.length, key_ids: opened };
  },
  pgp_engine_status: () => ({
    available: true, engine: 'rpgp', can_decrypt: true, can_sign: true, can_encrypt: true,
  }),
  reset_stored_credentials: () => {
    // The mock's key never goes missing, and production refuses a reset then too.
    throw new Error('backend.errors.credentialsResetNotNeeded');
  },
  validate_pgp_bundle_passphrase: (payload) => {
    const { armored_bundle: bundle, passphrase } = input(payload) as { armored_bundle: string; passphrase: string };
    const blocks = parseMockPgpBlocks(bundle).filter((block) => block.key_type === 'private');
    const matching = blocks.filter((block) => block.protection === passphrase).length;
    return { private_keys: blocks.length, matching_keys: matching, failing_keys: blocks.length - matching };
  },
  import_pgp_keys: (payload) => {
    const { armored_bundle: bundle, label_prefix: prefix, passphrase } = input(payload) as {
      armored_bundle: string; label_prefix: string | null; passphrase: string | null;
    };
    const blocks = parseMockPgpBlocks(bundle);
    const imported: ReturnType<typeof pgpKeyDto>[] = [];
    let skipped = 0;
    for (const block of blocks) {
      if (pgpKeys.some((key) => key.fingerprint === block.fingerprint && key.key_type === block.key_type)) {
        skipped += 1;
        continue;
      }
      const key = {
        ...block,
        id: `pgp-${pgpKeys.length + 1}-${block.fingerprint.slice(0, 8)}`,
        label: `${prefix ? `${prefix} ` : ''}${block.user_ids[0] ?? block.fingerprint.slice(-8)}`,
        stored: block.key_type === 'private' && passphrase ? passphrase : null,
        created_at: new Date().toISOString(),
      };
      pgpKeys.push(key);
      imported.push(pgpKeyDto(key));
    }
    const failed = blocks.length === 0 ? 1 : 0;
    return {
      imported, skipped, failed, detected: blocks.length,
      failures: failed ? [{ index: 1, key: 'backend.errors.pgpKeyBlockInvalid' }] : [],
    };
  },
  generate_pgp_key: (payload) => {
    const { name, email, label, passphrase } = input(payload) as {
      name: string; email: string; label: string | null; passphrase: string | null;
    };
    if (!name.trim()) throw new Error('backend.errors.pgpNameRequired');
    if (!email.includes('@')) throw new Error('backend.errors.pgpEmailInvalid');
    const userId = `${name.trim()} <${email.trim()}>`;
    const fingerprint = mockFingerprint(`${userId}#${pgpKeys.length}`);
    const secret = passphrase?.trim() ?? '';
    const key: MockPgpKey = {
      id: `pgp-${pgpKeys.length + 1}-${fingerprint.slice(0, 8)}`,
      label: label?.trim() || userId,
      key_type: 'private',
      fingerprint,
      user_ids: [userId],
      protection: secret,
      stored: secret || null,
      can_encrypt: true,
      is_expired: false,
      created_at: new Date().toISOString(),
    };
    // Encode first: a failure must not leave a half-created key behind.
    const publicKey = mockPublicBlock(key);
    pgpKeys.push(key);
    return { key: pgpKeyDto(key), public_key: publicKey, fingerprint };
  },
  delete_pgp_key: (payload) => {
    const index = pgpKeys.findIndex((key) => key.id === payload.keyId);
    if (index < 0) throw new Error('backend.errors.pgpKeyNotFound');
    pgpKeys.splice(index, 1);
    pgpUnlocked.delete(String(payload.keyId));
    for (const [address, keyId] of Array.from(pgpDefaults)) if (keyId === payload.keyId) pgpDefaults.delete(address);
    return null;
  },
  export_pgp_public_key: (payload) => {
    const key = pgpKeys.find((candidate) => candidate.id === payload.keyId);
    if (!key) throw new Error('backend.errors.pgpKeyNotFound');
    return mockPublicBlock(key);
  },
  resolve_pgp_identities: (payload) => (payload.addresses as string[]).map((address) => ({
    address: address.trim(), identity: mockIdentity(address),
  })),
  list_pgp_sender_identities: () => accounts
    .filter((account) => account.kind === 'email')
    .map((account) => ({ address: account.email, identity: mockIdentity(account.email) })),
  list_default_pgp_keys: () => [...pgpDefaults].map(([address, key_id]) => ({ address, key_id })),
  set_default_pgp_key: (payload) => {
    const address = mockIdentity(String(payload.address ?? ''));
    if (payload.keyId == null) {
      pgpDefaults.delete(address);
      return null;
    }
    const key = pgpKeys.find((candidate) => candidate.id === payload.keyId && candidate.key_type === 'private');
    if (!key) throw new Error('backend.errors.pgpKeyNotFound');
    if (key.is_expired || !mockMailboxes(key.user_ids).includes(address)) {
      throw new Error('backend.errors.pgpKeyNotForAddress');
    }
    pgpDefaults.set(address, key.id);
    return null;
  },
  credentials_status: () => ({
    total_accounts: accounts.length,
    encrypted_accounts: accounts.length,
    plaintext_accounts: 0,
    master_key_present: true,
    master_key_lost: false,
    keychain_prompt_pending: false,
    keychain_access_denied: false,
    database_bytes: 0,
    restore_pending: false,
  }),
  unlock_credential_key: () => null,

  /* --- odds and ends the bootstrap asks for --------------------------- */
  run_imap_sync: () => ({
    accounts_synced: accounts.filter((account) => account.kind === 'email').length,
    accounts_failed: 0,
    folders_synced: 0,
    messages_synced: 0,
    backfill_pending_accounts: 0,
    backfill_remaining_messages: 0,
    backfill_total_messages: 0,
    failures: [],
  }),
  current_connection_state: () => ({
    sync_progress: importPhase === 'folder' || importPhase === 'waiting' ? [{
      account_id: 'work', account_name: 'Work', email: 'alex@example.test',
      phase: importPhase, folder: 'Archive', folder_index: 4, folder_total: 12,
      backfill_remaining: 20000, backfill_total: 40000, updated_at: new Date().toISOString(),
    }] : [],
    unread_count: threads.filter(thread => accountVisible(thread.accountId) && thread.workflowState === 'inbox' && thread.unreadCount > 0 && !thread.isMuted && thread.mailboxNames?.some(name => name.toLowerCase() === 'inbox')).length,
    online: true,
    syncing: importPhase === 'folder',
    last_sync_at: null,
    pending_outbox: outbox.length,
    pending_sends: outbox.filter((item) => item.action_type === 'send_message').length,
    failed_outbox: outbox.filter((item) => item.status === 'failed').length,
    failed_sends: outbox.filter((item) => item.action_type === 'send_message' && item.status === 'failed').length,
    failed_remote_mutations: outbox.filter((item) => item.action_type !== 'send_message' && item.status === 'failed').length,
  }),
  record_frontend_diagnostic: () => undefined,
  app_build_info: () => ({ version: '0.1.0', commit: '44689dd', os: 'macos', arch: 'aarch64', debug: true }),
  open_logs_folder: () => undefined,
  open_plugins_folder: () => undefined,
  diagnostics_overview: () => {
    const now = new Date().toISOString();
    const statuses = new Map<string, number>();
    for (const item of outbox) statuses.set(item.status, (statuses.get(item.status) ?? 0) + 1);
    return {
      generated_at: now,
      storage: { database_bytes: 0, reusable_bytes: 0, wal_bytes: 0, target_bytes: null },
      accounts: accounts.map((account) => ({
        id: account.id,
        email: account.email,
        display_name: account.displayName,
        provider: account.provider,
        sync_status: account.syncStatus ?? 'idle',
        last_sync_at: account.lastSyncAt ?? now,
        last_sync_error: account.lastSyncError ?? null,
        last_sync_error_at: account.lastSyncErrorAt ?? null,
        last_oauth_error: account.lastOauthError ?? null,
        last_oauth_error_at: account.lastOauthErrorAt ?? null,
      })),
      queue: {
        by_status: [...statuses].map(([status, entries]) => ({
          status, entries, total_retries: 0, max_retries: 0,
        })),
        recent_failures: outbox.filter((item) => item.status === 'failed').map((item) => ({
          id: item.id,
          account_id: item.account_id,
          action_type: item.action_type,
          status: item.status,
          error: item.last_error ?? null,
          attempts: item.retry_count,
          next_due: item.next_retry_at ?? null,
          updated_at: item.updated_at,
        })),
      },
      notifications: { by_status: [], recent: [] },
      notification_outbox: { by_state: [], reasons_24h: [], recent: [] },
      sync_leases: [],
      rate_limits: [],
    };
  },
  diagnostics_report: () => [
    'Satchel diagnostics (redacted)',
    'version: 0.1.0',
    'commit: 44689dd',
    `generated: ${new Date().toISOString()}`,
  ].join('\n'),
  take_pending_notification_thread: () => null,
  consume_pending_mobile_notification: () => ({ threadId: null, actionId: null, messageId: null, chat: false }),
  notification_reply_target: (payload) => ({
    thread_id: payload.threadId as string,
    message_id: (payload.messageId as string | null) ?? null,
    action: payload.chat ? 'chat' : 'reply',
  }),
  take_pending_share: () => null,
  ack_pending_share: () => undefined,
  // No native notification gate retains responses here.
  mobile_notification_response_handled: () => undefined,
  list_sources: () => accounts.filter((account) => account.kind !== 'email').map(sourceDto),
  create_source: ({ input }) => {
    const fields = input as { name?: string; kind?: string; identity?: string; color?: string; config?: unknown;
      local_network_origin?: string | null };
    const name = String(fields.name ?? '').trim();
    const identity = String(fields.identity ?? '').trim();
    if (!name || name.length > 160) throw new Error('invalid name');
    if (!identity || identity.length > 2048) throw new Error('invalid identity');
    if (!['webhook', 'script', 'rss'].includes(String(fields.kind))) throw new Error('unsupported source kind');
    const localOrigin = fields.kind === 'rss' ? mockConfirmedOrigin(identity, fields.local_network_origin) : null;
    if (fields.kind === 'rss') {
      // Only literal addresses are refused here; a name is checked when it is fetched.
      const address = checkFeedAddress(identity);
      if (address === 'rejected') throw new Error('backend.errors.feedTargetRejected');
      if (address === 'local' && !localOrigin) throw new Error('backend.errors.feedLocalNetworkRequired');
    }
    const config = (fields.config && typeof fields.config === 'object' && !Array.isArray(fields.config) ? fields.config : {}) as Record<string, unknown>;
    const id = `src-${++sequence}`;
    accounts.push({
      id, displayName: name, email: identity, provider: String(fields.kind), kind: fields.kind as Account['kind'],
      color: fields.color ?? '#4cd68a',
    });
    feedStates.set(id, {
      poll_minutes: Math.min(1440, Math.max(5, Number(config.poll_minutes ?? 30))),
      notify: Boolean(config.notify), deliver_to_inbox: Boolean(config.deliver_to_inbox),
      local_origin: localOrigin,
      paused: false, last_sync_at: null, last_sync_error: null, taken: 0,
    });
    if (fields.kind === 'rss') {
      // The first poll of a new feed never fails the subscription; the error stays on the row.
      try { mockPollFeed(id); } catch { /* recorded on the feed */ }
    }
    return sourceDto(accounts.find((account) => account.id === id)!);
  },
  update_source: ({ input }) => {
    const fields = input as { id: string; name?: string | null; color?: string | null; poll_minutes?: number | null;
      notify?: boolean | null; deliver_to_inbox?: boolean | null; paused?: boolean | null;
      allow_local_network?: boolean | null; local_network_origin?: string | null };
    const account = accounts.find((entry) => entry.id === fields.id && entry.kind !== 'email');
    const state = feedStates.get(fields.id);
    if (!account || !state) throw new Error('source not found');
    const granted = mockConfirmedOrigin(account.email, fields.local_network_origin);
    if (fields.allow_local_network && account.kind === 'rss' && !granted) {
      throw new Error('backend.errors.feedLocalNetworkRequired');
    }
    if (fields.name != null) {
      const name = fields.name.trim();
      if (!name || name.length > 160) throw new Error('invalid name');
      account.displayName = name;
    }
    if (fields.color != null) account.color = fields.color;
    if (fields.poll_minutes != null) state.poll_minutes = Math.min(1440, Math.max(5, fields.poll_minutes));
    if (fields.notify != null) state.notify = fields.notify;
    if (fields.paused != null) state.paused = fields.paused;
    if (fields.allow_local_network != null && account.kind === 'rss') {
      state.local_origin = fields.allow_local_network ? granted : null;
    }
    if (fields.deliver_to_inbox != null) {
      state.deliver_to_inbox = fields.deliver_to_inbox;
    }
    return sourceDto(account);
  },
  delete_source: ({ sourceId }) => {
    const index = accounts.findIndex((account) => account.id === sourceId && account.kind !== 'email');
    if (index < 0) return;
    accounts.splice(index, 1);
    feedStates.delete(sourceId as string);
    for (let i = threads.length - 1; i >= 0; i--) {
      if (threads[i]!.accountId === sourceId) { delete messages[threads[i]!.id]; threads.splice(i, 1); }
    }
  },
  // Fetching on demand, like the "Fetch now" button.
  poll_source: ({ sourceId }) => mockPollFeed(String(sourceId)),
  preview_feed: ({ url, localNetworkOrigin }) => mockFeedPreview(String(url).trim(), (localNetworkOrigin ?? null) as string | null),
  export_opml: () => accounts.filter((account) => account.kind === 'rss').length,
  import_opml: ({ input }) => {
    const fields = input as { opml: string; poll_minutes?: number; notify?: boolean; deliver_to_inbox?: boolean };
    // A real XML parser, like the backend: entities decode, a DTD is refused.
    const document = /<!DOCTYPE/i.test(fields.opml) ? null : new DOMParser().parseFromString(fields.opml, 'application/xml');
    const outlines = [...(document?.querySelectorAll('outline') ?? [])].flatMap((outline) => {
      const url = outline.getAttribute('xmlUrl')?.trim();
      return url && /^https?:\/\//i.test(url)
        ? [{ url, name: outline.getAttribute('title') || outline.getAttribute('text') || url }]
        : [];
    });
    if (outlines.length === 0) throw new Error('OPML contains no feed outlines');
    const summary = { created: 0, skipped: 0, errors: [] as string[] };
    for (const outline of outlines) {
      if (accounts.some((account) => account.kind === 'rss' && account.email.toLowerCase() === outline.url.toLowerCase())) {
        summary.skipped++;
        continue;
      }
      try {
        handlers.create_source!({ input: { name: outline.name, kind: 'rss', identity: outline.url, config: {
          poll_minutes: fields.poll_minutes ?? 30, notify: fields.notify ?? false, deliver_to_inbox: fields.deliver_to_inbox ?? false,
        } } });
        summary.created++;
      } catch (error) {
        summary.errors.push(`${outline.name}: ${String(error)}`);
      }
    }
    return summary;
  },
  list_webhooks: () => webhooks.map((webhook) => ({ ...webhook })),
  upsert_webhook: ({ input }) => {
    const fields = input as { id?: string | null; name?: string | null; url: string; events: string[]; enabled: boolean;
      secret?: string | null; clear_secret?: boolean; filter?: { account_ids: string[]; senders: string[]; folders: string[] } | null;
      include_preview?: boolean | null };
    if (!webhookUrlValid(fields.url)) throw new Error('backend.errors.webhookUrlInvalid');
    if ((fields.events ?? []).some((event) => !['message.received', 'thread.updated'].includes(event))) {
      throw new Error('backend.errors.webhookEventInvalid');
    }
    const listsOf = fields.filter ? [fields.filter.account_ids, fields.filter.senders, fields.filter.folders] : [];
    if (listsOf.some((list) => list.some((entry) => entry.trim() === ''))) {
      throw new Error('backend.errors.webhookFilterInvalid');
    }
    const now = new Date().toISOString();
    const existing = fields.id ? webhooks.find((webhook) => webhook.id === fields.id) : undefined;
    const webhook: BackendWebhook = {
      id: existing?.id ?? fields.id ?? `wh-${++sequence}`,
      name: fields.name?.trim() ?? existing?.name ?? '',
      url: fields.url,
      events_json: JSON.stringify(fields.events ?? []),
      enabled: fields.enabled ? 1 : 0,
      filter: fields.filter ?? existing?.filter ?? { account_ids: [], senders: [], folders: [] },
      filter_unreadable: fields.filter ? false : existing?.filter_unreadable ?? false,
      include_preview: fields.include_preview == null ? existing?.include_preview ?? 0 : fields.include_preview ? 1 : 0,
      has_secret: fields.clear_secret ? false : Boolean(fields.secret?.trim()) || (existing?.has_secret ?? false),
      last_delivery_at: existing?.last_delivery_at ?? null,
      last_delivery_status: existing?.last_delivery_status ?? null,
      last_error: existing?.last_error ?? null,
      failed_count: existing?.failed_count ?? 0,
      pending_count: existing?.pending_count ?? 0,
      created_at: existing?.created_at ?? now,
      updated_at: now,
    };
    if (existing) Object.assign(existing, webhook);
    else webhooks.push(webhook);
    return { ...webhook };
  },
  delete_webhook: ({ id }) => {
    const index = webhooks.findIndex((webhook) => webhook.id === id);
    if (index >= 0) webhooks.splice(index, 1);
    webhookDeliveries.delete(String(id));
  },
  list_webhook_deliveries: ({ id }) => [...(webhookDeliveries.get(String(id)) ?? [])],
  // An address with "down" in its host stands for an endpoint that answers 500.
  test_webhook: ({ id }) => {
    const webhook = webhooks.find((entry) => entry.id === id);
    if (!webhook) throw new Error('webhook not found');
    const failed = new URL(webhook.url).hostname.includes('down');
    const now = new Date().toISOString();
    const row: BackendWebhookDelivery = {
      id: `wd-${++sequence}`, event_name: 'webhook.test', status: failed ? 'failed' : 'delivered', attempt_count: 1,
      last_error: failed ? 'http 500' : null, created_at: now, updated_at: now,
    };
    webhookDeliveries.set(webhook.id, [row, ...(webhookDeliveries.get(webhook.id) ?? [])]);
    Object.assign(webhook, {
      last_delivery_at: now, last_delivery_status: row.status, last_error: row.last_error,
      failed_count: webhook.failed_count + (failed ? 1 : 0),
    });
    if (failed) throw new Error('backend.errors.webhookTestRejected');
  },
  list_plugins: () => [],
  list_plugin_metrics: () => [],
  list_plugin_audit_log: () => [],
  list_mailboxes: () => accounts.filter(account => account.kind === 'email').flatMap(account => {
    const rows = threads.filter(thread => thread.accountId === account.id);
    // POP3 has the one INBOX; its local Drafts folder appears with the first saved draft.
    const folders = account.provider === 'pop3'
      ? ['INBOX', ...(drafts.some(draft => draft.account_id === account.id) ? ['Drafts'] : [])]
      : [...new Set(rows.flatMap(thread => thread.mailboxNames ?? []))];
    return folders.map(name => {
      const type = /^inbox$/i.test(name) ? 'inbox' : /^sent$/i.test(name) ? 'sent'
        : /^drafts?$/i.test(name) ? 'drafts' : /^trash$/i.test(name) ? 'trash'
          : /^archive$/i.test(name) ? 'archive' : /^(spam|junk)$/i.test(name) ? 'spam' : 'custom';
      const included = rows.filter(thread => thread.mailboxNames?.includes(name)
        && !(type === 'inbox' && ['aside', 'done', 'snoozed'].includes(thread.workflowState)));
      return { id: `${account.id}:${name}`, account_id: account.id, account_email: account.email,
        name, mailbox_type: type, thread_count: included.length,
        unread_count: included.filter(thread => thread.unreadCount > 0).length };
    });
  }),
  list_smart_folders: () => [],
  list_follow_ups: () => [],
  // The backend leaves answers to invitations (METHOD:REPLY, …) out of the list.
  list_invites: () => calendarInvites.filter(isInvitation),
  list_calendar_events: () => {
    if (typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mockCalendarReadFailure')) {
      throw new Error('Calendar read unavailable');
    }
    return calendarEvents;
  },
  list_calendar_sources: () => calendarSources,
  query_free_busy: ({ input: raw }) => {
    const input = raw as BackendFreeBusyInput;
    const from = Date.parse(input.starts_at);
    const to = Date.parse(input.ends_at);
    if (!(to > from) || to - from > 62 * 86_400_000) throw new Error('backend.errors.availabilityRangeInvalid');
    if (to - from > 60 * 86_400_000) throw new Error('backend.errors.availabilityRangeInvalid');
    return {
      own: mockOwnBusy(from, to, input.excluded_calendars, input.editing?.event_id),
      attendees: mockAttendees(input).map((address) => mockKnowsFreeBusy(address)
        ? { address, known: true, busy: withoutEditedSlot(mockPersonBusy(address, from, to), input.editing) }
        : { address, known: false, busy: [] }),
    };
  },
  find_free_slots: ({ input }) => mockFreeSlots(input as BackendFreeSlotsInput),
  // Like `calendar::save_event`: an edit of an event the provider marked
  // read-only is refused before anything changes; a new event of a connected
  // Outlook account goes to its calendar, one of a Google account with write
  // access to Google, every other one stays local.
  create_calendar_event: ({ input: raw }) => saveMockCalendarEvent(raw as MockEventInput),
  take_calendar_split_notices: () => [],
  list_calendar_series_splits: ({ includeDismissed }) =>
    mockSeriesSplits.filter((split) => includeDismissed || split.progress !== 'dismissed').map((split) => ({ ...split })),
  stop_calendar_series_split: ({ id }) => {
    const split = mockSeriesSplits.find((own) => own.id === id);
    if (split) split.progress = 'stopped';
  },
  dismiss_calendar_series_split: ({ id }) => {
    const split = mockSeriesSplits.find((own) => own.id === id && own.progress === 'stopped');
    if (split) split.progress = 'dismissed';
  },
  delete_calendar_event: ({ id, scope }) => deleteMockCalendarEvent(String(id), (scope as MockScope | null) ?? null),
  // A browser has no system permission to read, like Linux and Windows.
  notification_permission_status: () => ({ state: 'unknown', exactAlarms: true }),
  open_notification_settings: () => { throw new Error('backend.errors.notificationSettingsUnavailable'); },
  open_exact_alarm_settings: () => { throw new Error('backend.errors.exactAlarmSettingsUnavailable'); },
  confirm_calendar_reminder_shown: () => null,
  calendar_reminder_limit: ({ accountId }) => (calendarSources.some(
    (source) => source.source === 'outlook' && source.account_id === accountId) ? 1 : 5),
  respond_to_calendar_event: ({ id, response }) => {
    const event = calendarEvents.find((item) => item.id === id);
    if (!event) throw new Error('backend.errors.calendarEventNotFound');
    if (event.source !== 'google') throw new Error('backend.errors.calendarEditUnsupported');
    if (!['accepted', 'declined', 'tentative'].includes(String(response))) {
      throw new Error('backend.errors.calendarEditUnsupported');
    }
    if (!googleWriteGranted(event.account_id)) {
      throw new Error('backend.errors.googleCalendarWriteAccessMissing');
    }
    // A guest answers whatever the event lets guests modify; somebody else's
    // delegated calendar has no entry of the account's own.
    if (!event.response_status || mockDelegatedEvents.has(event.id)) {
      throw new Error('backend.errors.calendarEventReadOnly');
    }
    event.response_status = String(response);
    event.updated_at = new Date().toISOString();
    return { ...event };
  },
  ...contactCardMock.handlers,
  list_contacts: () => sortedContacts().slice(0, 500),
  search_contacts: ({ query, limit }) => {
    const term = String(query ?? '').trim().toLowerCase();
    if (!term) return [];
    return sortedContacts().filter((contact) => `${contact.email} ${contact.display_name ?? ''}`.toLowerCase().includes(term))
      .slice(0, Math.min(50, Math.max(1, Number(limit ?? 12))));
  },
  upsert_contact: ({ input: raw }) => {
    const input = raw as { id: string | null; email: string; display_name: string | null; notes: string | null; avatar_url: string | null };
    const email = input.email.trim().toLowerCase();
    if (!isContactEmail(email)) throw new Error('backend.errors.contactEmailInvalid');
    const previous = contacts.find((contact) => contact.email === email);
    const now = new Date().toISOString();
    // A card's name is edited through the card; the row keeps only the personal note, as in Rust.
    if (previous?.card_id) {
      previous.notes = input.notes?.trim() || previous.notes;
      previous.updated_at = now;
      return { ...previous };
    }
    if (previous) {
      previous.display_name = input.display_name?.trim() || previous.display_name;
      previous.notes = input.notes?.trim() || previous.notes;
      previous.frequency += 1;
      previous.last_contacted = now;
      previous.updated_at = now;
      return { ...previous };
    }
    const contact: BackendContact = {
      id: input.id ?? `contact-${email}`, email, display_name: input.display_name?.trim() || null,
      notes: input.notes?.trim() || null, avatar_url: input.avatar_url, avatar_source: 'manual',
      avatar_locked: input.avatar_url ? 1 : 0, avatar_updated_at: input.avatar_url ? now : null, frequency: 1, last_contacted: now,
      created_at: now, updated_at: now,
    };
    contacts.push(contact);
    return { ...contact };
  },
  delete_contact: ({ id }) => {
    const index = contacts.findIndex((contact) => contact.id === id);
    // A card's address goes with its card, through the card's delete.
    if (index >= 0 && contacts[index]!.card_id) throw new Error('backend.errors.contactBelongsToCard');
    if (index >= 0) contacts.splice(index, 1);
  },
  sync_local_contact_avatars: () => 0,
  list_cleanup_senders: (payload) => {
    const scope = input(payload);
    const days = Math.min(Math.max(Number(scope.days ?? 90), 1), 3650);
    const since = Date.now() - days * 86_400_000;
    const limit = Math.min(Math.max(Number(scope.limit ?? 50), 1), 200);
    const accountId = String(scope.account_id ?? '');
    const groups = new Map<string, {
      account_id: string; sender_email: string; sender_name: string | null; message_count: number;
      unread_count: number; newest: number; unsubscribe: { id: string; at: number } | null; threads: Set<string>;
    }>();
    for (const thread of threads) {
      if (!inInboxList(thread) || thread.workflowState !== 'inbox' || (accountId && thread.accountId !== accountId)) continue;
      const own = accounts.find((account) => account.id === thread.accountId)?.email.toLowerCase() ?? '';
      for (const message of messages[thread.id] ?? []) {
        const email = message.from.email.trim().toLowerCase();
        const at = new Date(message.timestamp).getTime();
        if (!email.includes('@') || email === own || message.isDraft || at < since) continue;
        const key = `${thread.accountId}\u0000${email}`;
        const group = groups.get(key) ?? {
          account_id: thread.accountId, sender_email: email, sender_name: null, message_count: 0,
          unread_count: 0, newest: 0, unsubscribe: null, threads: new Set<string>(),
        };
        group.message_count += 1;
        group.threads.add(thread.id);
        if (!message.isRead) group.unread_count += 1;
        if (at >= group.newest) {
          group.newest = at;
          group.sender_name = message.from.name?.trim() || null;
        }
        if (message.listUnsubscribe?.trim() && (!group.unsubscribe || at > group.unsubscribe.at)) {
          group.unsubscribe = { id: message.id, at };
        }
        groups.set(key, group);
      }
    }
    return [...groups.values()]
      .sort((a, b) => b.message_count - a.message_count || b.newest - a.newest || a.sender_email.localeCompare(b.sender_email))
      .slice(0, limit)
      .map((group) => ({
        account_id: group.account_id,
        sender_email: group.sender_email,
        sender_name: group.sender_name,
        message_count: group.message_count,
        unread_count: group.unread_count,
        thread_count: group.threads.size,
        newest_date: new Date(group.newest).toISOString(),
        unsubscribe_message_id: group.unsubscribe?.id ?? null,
        rule_id: sweepRules.find((rule) => rule.account_id === group.account_id && rule.sender_email === group.sender_email)?.id ?? null,
      }));
  },
  list_sender_sweep_targets: (payload) => {
    const scope = input(payload);
    return sweepTargets(
      String(scope.account_id ?? ''),
      String(scope.sender_email ?? ''),
      Boolean(scope.keep_latest),
      (scope.older_than_days as number | null | undefined) ?? null,
    );
  },
  archive_sender_sweep_batch: (payload) => {
    const threads = selectedSweepTargets(payload).map(({ thread_id }) => ({ thread_id, from: 'inbox' }));
    return handlers.transition_threads!({ input: { threads, to: 'done' } });
  },
  trash_sender_sweep_batch: (payload) => {
    const thread_ids = selectedSweepTargets(payload).map((row) => row.thread_id);
    return handlers.trash_threads!({ input: { thread_ids } });
  },
  sender_sweep_summary: (payload) => {
    const scope = input(payload);
    const plan = sweepPlan(
      String(scope.account_id ?? ''),
      String(scope.sender_email ?? ''),
      Boolean(scope.keep_latest),
      (scope.older_than_days as number | null | undefined) ?? null,
    );
    return { count: plan.targets.length, skipped_shared: plan.skipped_shared, skipped_starred: plan.skipped_starred };
  },
  thread_sweep_sender: (payload) => {
    const thread = findThread(String(payload.threadId ?? ''));
    if (!thread) return null;
    const list = [...(messages[thread.id] ?? [])]
      .sort((a, b) => new Date(a.timestamp).getTime() - new Date(b.timestamp).getTime());
    const first = list.find((message) => !message.isDraft && !ownAddress(thread.accountId, message.from.email))?.from
      ?? (list.length === 0 ? thread.participants.find((person) => !ownAddress(thread.accountId, person.email)) : undefined);
    return first ? { account_id: thread.accountId, email: first.email.trim().toLowerCase(), name: first.name?.trim() || null } : null;
  },
  list_task_lists: () => {
    if (!taskLists.some((list) => list.provider === 'local')) {
      taskLists.unshift({ id: MOCK_LOCAL_TASK_LIST, account_id: null, provider: 'local', name: '', color: null, read_only: false, gone: false, last_synced_at: null });
    }
    return taskLists.map(taskListDto);
  },
  list_tasks: (payload) => {
    const open = tasks.filter((task) => !task.completed_at);
    const done = payload.includeCompleted ? tasks.filter((task) => task.completed_at) : [];
    return [...open, ...done].map((task) => ({ ...task }));
  },
  create_task: (payload) => {
    const scope = input(payload);
    const list = mockTaskList(String(scope.list_id ?? ''));
    if (list.read_only) throw new Error('backend.errors.taskListReadOnly');
    const now = new Date().toISOString();
    const task = mockTask(nextId('task'), list.id, '', {
      ...mockTaskFields(scope.fields),
      thread_id: (scope.thread_id as string | null | undefined) ?? null,
      pending: list.provider !== 'local',
      created_at: now,
      updated_at: now,
    });
    tasks.push(task);
    return { ...task };
  },
  update_task: (payload) => {
    const scope = input(payload);
    const task = mockTaskById(scope.id);
    if (scope.expected_updated_at && scope.expected_updated_at !== task.updated_at) {
      throw new Error('backend.errors.taskChanged');
    }
    const fields = mockTaskFields(scope.fields);
    const next = fields.completed_at && !task.completed_at ? mockNextOccurrence(task, fields.due_at) : null;
    mockAdvancedFrom.delete(task.id);
    if (next) mockAdvancedFrom.set(task.id, fields.due_at);
    return touchTask(task, next ? { ...fields, due_at: next, completed_at: null } : fields);
  },
  set_task_completed: (payload) => {
    const task = mockTaskById(payload.id);
    const next = payload.completed && !task.completed_at ? mockNextOccurrence(task, task.due_at) : null;
    mockAdvancedFrom.delete(task.id);
    if (next) {
      mockAdvancedFrom.set(task.id, task.due_at);
      return touchTask(task, { due_at: next });
    }
    return touchTask(task, { completed_at: payload.completed ? new Date().toISOString() : null });
  },
  delete_task: (payload) => {
    const task = mockTaskById(payload.id);
    tasks.splice(tasks.indexOf(task), 1);
    deletedTasks.set(task.id, task);
  },
  undo_task_advance: (payload) => {
    const task = mockTaskById(payload.id);
    if (!mockAdvancedFrom.has(task.id)) throw new Error('backend.errors.taskChanged');
    const due = mockAdvancedFrom.get(task.id) ?? null;
    mockAdvancedFrom.delete(task.id);
    return touchTask(task, { due_at: due });
  },
  restore_task: (payload) => {
    const task = deletedTasks.get(String(payload.id));
    if (!task) throw new Error('backend.errors.taskNotFound');
    deletedTasks.delete(task.id);
    tasks.push(task);
    return touchTask(task, {});
  },
  create_task_list: (payload) => {
    const name = String(payload.name ?? '').trim();
    if (!name) throw new Error('backend.errors.taskListNameRequired');
    const list = { id: nextId('tl'), account_id: null, provider: 'local', name, color: null, read_only: false, gone: false, last_synced_at: null };
    taskLists.push(list);
    return taskListDto(list);
  },
  rename_task_list: (payload) => {
    const list = mockTaskList(String(payload.id ?? ''));
    if (list.provider !== 'local') throw new Error('backend.errors.taskListNotLocal');
    const name = String(payload.name ?? '').trim();
    if (!name) throw new Error('backend.errors.taskListNameRequired');
    list.name = name;
    return taskListDto(list);
  },
  delete_task_list: (payload) => {
    const list = mockTaskList(String(payload.id ?? ''));
    if (list.provider !== 'local' && !list.gone) throw new Error('backend.errors.taskListNotLocal');
    taskLists.splice(taskLists.indexOf(list), 1);
    for (let index = tasks.length - 1; index >= 0; index -= 1) {
      if (tasks[index]!.list_id === list.id) tasks.splice(index, 1);
    }
  },
  sync_tasks: () => {
    const pushed = tasks.filter((task) => task.pending).length + deletedTasks.size;
    for (const task of tasks) task.pending = false;
    deletedTasks.clear();
    const lists = taskLists.filter((list) => list.provider !== 'local');
    for (const list of lists) list.last_synced_at = new Date().toISOString();
    return {
      summary: {
        lists: lists.length, pulled: 0, pushed, removed: 0, conflicts: 0, restored: 0, failed: 0,
        read_only_dropped: 0, read_only_kept: 0, kept_local: 0, lists_gone: 0,
      },
      errors: [],
    };
  },
  list_sweep_rules: () => sweepRules.map((rule) => ({ ...rule })),
  upsert_sweep_rule: (payload) => {
    const scope = input(payload);
    const action = scope.action as MockSweepRule['action'];
    if (!['archive', 'trash', 'move'].includes(action)) throw new Error('backend.errors.senderSweepActionInvalid');
    const email = String(scope.sender_email ?? '').trim().toLowerCase();
    if (!/^[^@\s]+@[^@\s]+$/.test(email)) throw new Error('backend.errors.senderSweepSenderInvalid');
    const days = (scope.older_than_days as number | null | undefined) ?? null;
    if (days !== null && (days < 0 || days > 3650)) throw new Error('backend.errors.senderSweepDaysInvalid');
    if (action === 'trash' && (days ?? 0) < 1) throw new Error('backend.errors.senderSweepTrashNeedsAge');
    if (ownAddress(String(scope.account_id), email)) throw new Error('backend.errors.senderSweepOwnAddress');
    const folder = action === 'move' ? String(scope.target_folder_id ?? '') : '';
    if (action === 'move' && !folder.startsWith(`${String(scope.account_id)}:`)) throw new Error('backend.errors.senderSweepFolderInvalid');
    const now = new Date().toISOString();
    const existing = sweepRules.find((rule) => rule.account_id === scope.account_id && rule.sender_email === email);
    const rule: MockSweepRule = existing ?? {
      id: `sweep-${++nextSweepRule}`, account_id: String(scope.account_id), sender_email: email, action,
      older_than_days: null, keep_latest: false, target_folder_id: null, target_folder_name: null,
      last_run_at: null, last_swept_count: 0, created_at: now, updated_at: now,
    };
    Object.assign(rule, {
      action, older_than_days: days, keep_latest: Boolean(scope.keep_latest),
      target_folder_id: folder || null, target_folder_name: folder ? mockFolderName(folder) : null, updated_at: now,
    });
    if (!existing) sweepRules.push(rule);
    // The backend runs a new rule once right away, too.
    runMockSweepRule(rule);
    return { ...rule };
  },
  delete_sweep_rule: (payload) => {
    const index = sweepRules.findIndex((rule) => rule.id === payload.ruleId);
    if (index < 0) throw new Error('backend.errors.senderSweepRuleNotFound');
    sweepRules.splice(index, 1);
  },
  unsubscribe: (payload) => {
    const messageId = String(input(payload).message_id ?? '');
    const message = Object.values(messages).flat().find((entry) => entry.id === messageId);
    if (!message) throw new Error('backend.errors.unsubscribeMessageNotFound');
    if (!message.listUnsubscribe?.trim()) throw new Error('backend.errors.unsubscribeHeaderMissing');
    const header = message.listUnsubscribe;
    const url = /<(https?:[^>]+)>/i.exec(header)?.[1];
    const confirmed = (input(payload).confirmed_mail ?? null) as BackendUnsubscribeMail | null;
    if (url && !confirmed && message.listUnsubscribePost?.includes('List-Unsubscribe=One-Click')) {
      return { method: 'http-one-click', target: url, confirm_mail: null };
    }
    // Like the backend: a mailto route sends only the exact mail the user confirmed.
    const mailto = /<mailto:([^>]+)>/i.exec(header)?.[1];
    if (mailto) {
      const [address = '', query = ''] = mailto.split('?');
      const params = new URLSearchParams(query);
      const mail: BackendUnsubscribeMail = {
        to: decodeURIComponent(address),
        subject: params.get('subject')?.trim() || 'unsubscribe',
        body: params.get('body')?.trim() || 'unsubscribe',
      };
      if (!/^[^@\s,;<>]+@[^@\s,;<>]+\.[^@\s,;<>]+$/.test(mail.to)) {
        throw new Error('backend.errors.unsubscribeMailtoInvalid');
      }
      if (!confirmed) return { method: 'mailto', target: mail.to, confirm_mail: mail };
      if (confirmed.to !== mail.to || confirmed.subject !== mail.subject || confirmed.body !== mail.body) {
        throw new Error('backend.errors.unsubscribeConfirmationStale');
      }
      return { method: 'mailto', target: mail.to, confirm_mail: null };
    }
    if (confirmed) throw new Error('backend.errors.unsubscribeConfirmationStale');
    if (!url) throw new Error('backend.errors.unsubscribeNoTarget');
    return { method: 'browser', target: url, confirm_mail: null };
  },
  get_vacation: ({ accountId }) => {
    const saved = vacations.get(String(accountId));
    return saved ? { ...saved } : null;
  },
  set_vacation: ({ input }) => {
    const value = input as VacationInput;
    const saved = {
      ...value, enabled: Number(value.enabled), only_contacts: Number(value.only_contacts),
      updated_at: new Date().toISOString(), remote_confirmed: true,
    };
    vacations.set(saved.account_id, saved);
    return { ...saved };
  },
  list_blocked_senders: () => [...blockedSenders.values()]
    .sort((a, b) => a.pattern.localeCompare(b.pattern) || (a.account_id ?? '').localeCompare(b.account_id ?? ''))
    .map((row) => ({ ...row })),
  block_sender: (payload) => {
    const { pattern: raw, account_id: accountId = null } = input(payload) as { pattern: string; account_id?: string | null };
    const pattern = raw.trim().toLowerCase();
    if (!pattern) throw new Error('backend.errors.blockedSenderPatternEmpty');
    const domain = /^[*@]/.test(pattern) || (!pattern.includes('@') && pattern.includes('.'));
    const bare = pattern.replace(/^\**@*/, '');
    if (accounts.some(({ email }) => domain
      ? email.toLowerCase().split('@')[1] === bare
      : email.toLowerCase() === pattern)) throw new Error('backend.errors.blockedSenderOwnAddress');
    for (const row of blockedSenders.values()) {
      if (row.pattern === pattern && row.account_id === accountId) return { ...row };
    }
    const row = {
      id: `blk-${++nextBlockedSender}`, pattern, account_id: accountId,
      pattern_type: domain ? 'domain' : 'address', created_at: new Date().toISOString(),
    };
    blockedSenders.set(row.id, row);
    return { ...row };
  },
  unblock_sender: ({ id }) => {
    blockedSenders.delete(String(id));
    return null;
  },
  list_rules: () => mockRules.map(mockRuleDto),
  upsert_rule: ({ input: raw }) => {
    const rule = mockUpsertRule(raw as MockRuleInput);
    mockQueueAllApiSyncs();
    return mockRuleDto(rule);
  },
  delete_rule: ({ ruleId }) => {
    const index = mockRules.findIndex((rule) => rule.id === String(ruleId));
    if (index < 0) throw new Error('rule not found');
    mockRules.splice(index, 1);
    mockQueueAllApiSyncs();
    return null;
  },
  resume_rule_forwarding: ({ ruleId }) => {
    const rule = mockRules.find((entry) => entry.id === String(ruleId));
    if (!rule) throw new Error('rule not found');
    rule.forward_paused_at = null;
    return null;
  },
  get_server_rules_overview: () => mockServerRulesOverview(),
  detect_server_rules: ({ accountId }) => {
    const sieve = mockSieve(String(accountId));
    sieve.availability = 'available';
    sieve.detected = true;
    // Found on the mail domain itself, as the real detection clears it then.
    sieve.suggested = null;
    return mockServerRulesOverview();
  },
  set_server_rules_endpoint: ({ input: raw }) => {
    const input = raw as { account_id: string; host?: string | null; port?: number | null; tls?: string | null };
    const sieve = mockSieve(input.account_id);
    const host = input.host?.trim().replace(/\.+$/, '').toLowerCase() || null;
    if (sieve.enabled) {
      // Only confirming the very server on record changes none.
      const confirms = sieve.hostOverride === null && sieve.detected
        && host === mockSieveHost(input.account_id)
        && (input.port ?? 4190) === 4190
        && (input.tls ?? 'starttls') === 'starttls';
      if (!confirms) throw new Error('backend.errors.serverRules.turnOffFirst');
      Object.assign(sieve, { hostOverride: host, portOverride: input.port ?? null, tlsOverride: input.tls ?? null, suggested: null });
      return mockServerRulesOverview();
    }
    // What was learned about the old server no longer applies.
    Object.assign(sieve, {
      hostOverride: host,
      portOverride: host ? input.port ?? null : null,
      tlsOverride: host ? input.tls ?? null : null,
      availability: 'unknown',
      detected: false,
      suggested: null,
    });
    return mockServerRulesOverview();
  },
  enable_server_rules: ({ input: raw }) => {
    const input = raw as { account_id: string; choice: string; expected_active?: string | null };
    return mockEnableServerRules(input.account_id, input.choice, input.expected_active ?? null);
  },
  disable_server_rules: ({ accountId, force }) => mockDisableServerRules(String(accountId), force === true),
  enable_api_server_rules: ({ accountId }) => mockSetApiRules(String(accountId), true),
  disable_api_server_rules: ({ accountId }) => mockSetApiRules(String(accountId), false),
  sync_api_server_rules: ({ accountId }) => mockSetApiRules(String(accountId), null),
  acknowledge_gmail_matching: ({ accountId }) => {
    if (!apiAccounts().some((account) => account.id === String(accountId))) {
      throw new Error('backend.errors.serverRules.unsupported');
    }
    apiState(String(accountId)).gmailAcknowledged = true;
    return mockServerRulesOverview();
  },
  confirm_server_forward: ({ ruleId, forward }) => mockConfirmServerForward(String(ruleId), String(forward)),
  resolve_api_server_rule: ({ accountId, ruleId, resolution }) =>
    mockResolveApiRule(String(accountId), String(ruleId), String(resolution)),
  list_certificate_exceptions: () => certificateExceptions.filter((exception) => Date.parse(exception.expires_at) > Date.now()),
  trust_expired_certificate: ({ input: raw }) => {
    const input = raw as { account_id: string; host: string; fingerprint: string };
    const now = new Date();
    const exception = {
      account_id: input.account_id,
      host: input.host.toLowerCase(),
      fingerprint: input.fingerprint,
      expires_at: new Date(now.getTime() + 7 * 86_400_000).toISOString().replace(/\.\d{3}Z$/, 'Z'),
      created_at: now.toISOString().replace(/\.\d{3}Z$/, 'Z'),
    };
    const index = certificateExceptions.findIndex((entry) => entry.account_id === exception.account_id && entry.host === exception.host);
    if (index >= 0) certificateExceptions.splice(index, 1, exception);
    else certificateExceptions.push(exception);
    return exception;
  },
  list_certificate_pins: () => mockListCertificatePins(),
  trust_local_certificate: ({ input }) => mockTrustLocalCertificate(input as BackendLocalCertificate),
  undo_certificate_pin: ({ input }) => mockUndoCertificatePin(input as BackendLocalCertificate),
  discard_certificate_setup: ({ setupId }) => mockDiscardCertificateSetup(String(setupId)),
  remove_certificate_pin: ({ accountId, protocol, host, port }) => mockRemoveCertificatePin(String(accountId), {
    protocol: protocol as BackendLocalCertificate['protocol'], host: String(host), port: Number(port),
  }),
  revoke_certificate_exception: ({ accountId, host }) => {
    const index = certificateExceptions.findIndex((entry) => entry.account_id === accountId && entry.host === String(host).toLowerCase());
    if (index < 0) return false;
    certificateExceptions.splice(index, 1);
    return true;
  },
};

/* -------------------------------------------------------------------------- */
/* Server rules (ManageSieve)                                                 */
/* -------------------------------------------------------------------------- */

/**
 * One pretend Sieve server per IMAP account. It starts with a script of the
 * person's own active, so the consent question the real push asks shows up in
 * the mock too.
 */
interface MockSieveAccount {
  server: { scripts: Record<string, string>; active: string | null; extensions: string[] };
  availability: 'unknown' | 'available' | 'unavailable';
  hostOverride: string | null;
  portOverride: number | null;
  tlsOverride: string | null;
  detected: boolean;
  enabled: boolean;
  serverActive: boolean;
  mode: 'direct' | 'wrapper' | null;
  previous: string | null;
  consent: string | null;
  lastPushAt: string | null;
  /** A server autoconfig named on another domain, waiting for a yes. */
  suggested: string | null;
}

const mockSieveAccounts: Record<string, MockSieveAccount> = {};

/** The server detection finds: the IMAP host. */
function mockSieveHost(accountId: string): string {
  return `imap.${accounts.find((entry) => entry.id === accountId)?.email.split('@')[1]}`;
}

function mockSieve(accountId: string): MockSieveAccount {
  const account = accounts.find((entry) => entry.id === accountId && entry.provider === 'imap');
  if (!account) throw new Error('backend.errors.accountNotImap');
  mockSieveAccounts[accountId] ??= {
    server: {
      scripts: { roundcube: 'require ["fileinto"];\nif header :contains "subject" "invoice" {\n    fileinto "Invoices";\n}\n' },
      active: 'roundcube',
      extensions: ['fileinto', 'imap4flags', 'vacation', 'body', 'include', 'date', 'relational'],
    },
    availability: 'unknown',
    hostOverride: null,
    portOverride: null,
    tlsOverride: null,
    detected: false,
    enabled: false,
    serverActive: false,
    mode: null,
    previous: null,
    consent: null,
    lastPushAt: null,
    suggested: `sieve.${account.email.split('@')[1]}-hosting.net`,
  };
  return mockSieveAccounts[accountId]!;
}

interface MockRule {
  id: string; name: string; description: string | null; trigger_type: string;
  trigger_config: Record<string, unknown>; actions: string[]; is_active: boolean; priority: number;
  account_id: string | null;
  run_on_server: boolean;
  forward_paused_at: string | null;
  server_forward_skips: number;
  /** The forward the person confirmed may run at the provider. */
  server_forward_ack?: string | null;
}
type MockRuleInput = Omit<MockRule, 'id' | 'forward_paused_at' | 'server_forward_skips' | 'run_on_server' | 'server_forward_ack'>
  & { id?: string | null; run_on_server?: boolean };
/** Rules saved in this session; the mock starts with none. */
const mockRules: MockRule[] = [];

/** A rule as the commands return it: the forward confirmation stays inside. */
function mockRuleDto({ server_forward_ack: _ack, ...rule }: MockRule) {
  return { ...rule, actions: [...rule.actions] };
}

/** The checks of `upsert_rule` that the editor can run into. */
function mockUpsertRule(input: MockRuleInput): MockRule {
  const moves = input.actions.filter((action) => action.startsWith('move_to_folder:'));
  if (moves.length > 1) throw new Error('backend.errors.rules.actionsInvalid');
  if (input.actions.filter((action) => /^forward(_no_copy)?:/.test(action)).length > 1) {
    throw new Error('backend.errors.rules.actionsInvalid');
  }
  if (moves.length > 0 && !input.account_id) throw new Error('backend.errors.rules.actionsInvalid');
  const own = new Set(accounts.map((account) => account.email.toLowerCase()));
  for (const action of input.actions) {
    const address = /^forward(?:_no_copy)?:(.*)$/.exec(action)?.[1]?.trim().toLowerCase();
    if (address && own.has(address)) throw new Error('backend.errors.rules.actionsInvalid');
  }
  const rule: MockRule = {
    ...input,
    id: input.id ?? `rule-${mockRules.length + 1}-${Date.now()}`,
    description: input.description ?? null,
    account_id: input.account_id ?? null,
    run_on_server: input.run_on_server ?? false,
    actions: [...input.actions],
    // Saving keeps a paused forward paused, as the backend does.
    forward_paused_at: mockRules.find((entry) => entry.id === input.id)?.forward_paused_at ?? null,
    server_forward_skips: mockRules.find((entry) => entry.id === input.id)?.server_forward_skips ?? 0,
    // Taking the rule off the provider ends the confirmation of its forward.
    server_forward_ack: input.run_on_server
      ? mockRules.find((entry) => entry.id === input.id)?.server_forward_ack ?? null : null,
  };
  const index = mockRules.findIndex((entry) => entry.id === rule.id);
  // Choosing the rule anew lifts a "stop managing" given earlier.
  if (rule.run_on_server && !(index >= 0 && mockRules[index]!.run_on_server)) {
    for (const state of Object.values(mockApiRules)) {
      if (state.links[rule.id]?.conflict === 'released') delete state.links[rule.id];
    }
  }
  if (index >= 0) mockRules.splice(index, 1, rule);
  else mockRules.push(rule);
  mockRules.sort((a, b) => b.priority - a.priority);
  return rule;
}

/**
 * Why one action of a rule could not run on a server with `extensions`, or
 * null — the same requirements the Sieve compiler has.
 */
function mockActionPlacement(action: string, extensions: string[]): { kind: string; detail: string | null } | null {
  const kind = action.split(':')[0] ?? action;
  const needs: Record<string, string[]> = {
    mark_read: ['imap4flags'],
    star: ['imap4flags'],
    move_to_folder: ['fileinto', 'imap4flags'],
    forward: ['imap4flags', 'copy'],
    forward_no_copy: ['imap4flags'],
  };
  const required = needs[kind];
  if (!required) return { kind: 'action', detail: kind };
  const missing = required.find((extension) => !extensions.includes(extension));
  return missing ? { kind: 'extension', detail: missing } : null;
}

function mockSieveOverview() {
  const imapAccounts = accounts.filter((account) => account.provider === 'imap');
  return {
    accounts: imapAccounts.map((account) => {
      const sieve = mockSieve(account.id);
      const known = sieve.detected || sieve.hostOverride !== null;
      const extensions = sieve.availability === 'available' ? sieve.server.extensions : [];
      return {
        account_id: account.id,
        display_name: account.displayName,
        email: account.email,
        availability: sieve.availability,
        host: sieve.hostOverride ?? (sieve.detected ? mockSieveHost(account.id) : null),
        port: known ? sieve.portOverride ?? 4190 : null,
        tls: known ? sieve.tlsOverride ?? 'starttls' : null,
        source: sieve.hostOverride ? 'override' : sieve.detected ? 'imap_host' : null,
        host_override: sieve.hostOverride,
        port_override: sieve.portOverride,
        tls_override: sieve.tlsOverride,
        suggested_host: sieve.suggested,
        suggested_port: sieve.suggested ? 4190 : null,
        suggested_tls: sieve.suggested ? 'starttls' : null,
        implementation: sieve.availability === 'available' ? 'Mock Sieve' : null,
        extensions,
        checked_at: sieve.availability === 'unknown' ? null : new Date().toISOString(),
        enabled: sieve.enabled,
        server_active: sieve.serverActive,
        activation_mode: sieve.mode,
        previous_active_script: sieve.previous,
        consent_script: sieve.consent,
        // Listed whenever the server answered, the person's own only.
        scripts: sieve.availability !== 'available' ? [] : Object.entries(sieve.server.scripts)
          .filter(([name]) => name !== 'satchel' && name !== 'satchel-main')
          .map(([name, content]) => ({
            name,
            active: sieve.server.active === name,
            content,
            truncated: false,
            after_satchel: sieve.server.active === 'satchel-main' && sieve.previous === name,
          }))
          .sort((a, b) => Number(b.active) - Number(a.active)),
        include_available: extensions.includes('include'),
        vacation_available: extensions.includes('vacation'),
        vacation_window_available: extensions.includes('date') && extensions.includes('relational'),
        pushed_vacation: false,
        pushed_rule_count: 0,
        last_push_at: sieve.lastPushAt,
        last_error: null,
      };
    }),
    // Nothing is pushed in the mock: a rule the server could run is pending.
    rules: mockRules.filter((rule) => rule.is_active).map((rule) => {
      const enabled = imapAccounts
        .filter((account) => mockSieve(account.id).enabled)
        .filter((account) => !rule.account_id || rule.account_id === account.id);
      const extensions = enabled[0] ? mockSieve(enabled[0].id).server.extensions : [];
      const reasons = enabled.length > 0
        ? rule.actions.map((action) => mockActionPlacement(action, extensions))
        : [];
      const local = reasons.find((reason) => reason !== null) ?? null;
      return {
        rule_id: rule.id,
        server_account_ids: [],
        local_reason: local,
        pending: enabled.length > 0 && local === null,
        // A rule stays local whole; nothing is pushed, so the rest is pending.
        actions: reasons.map((reason) => ({
          state: reason || local ? 'local' : 'pending',
          reason: reason ?? local,
        })),
      };
    }),
  };
}

/* ---- Gmail filters and Outlook inbox rules (ADR 0026) ---- */

/** A copy at the provider: what Satchel last wrote, and whether it needs the person. */
interface MockApiLink { fingerprint: string; conflict: 'drifted' | 'unresolved' | 'restore' | 'released' | null }
interface MockApiRules {
  enabled: boolean;
  lastSyncAt: string | null;
  error: string | null;
  /** True from the request until the worker's answer, like a queued sync. */
  syncing: boolean;
  /** Turned off, but the provider has not confirmed that every copy is gone. */
  cleanupPending: boolean;
  /** Gmail: the person confirmed Gmail's own matching for this account. */
  gmailAcknowledged: boolean;
  /** Rule id -> the copy the provider holds. */
  links: Record<string, MockApiLink>;
  /** Ids of provider rules taken into Satchel. */
  /** Rule id -> the address a rule let go of may still forward to. */
  held: Record<string, string>;
}
const mockApiRules: Record<string, MockApiRules> = {};
const mockApiDrifted = new Set<string>();

interface MockReason { kind: string; detail: string | null }
type MockPlacement = { state: string; reason: MockReason | null };
type MockMapped = { body: Record<string, unknown> } | { reason: MockReason };

interface MockApiFolder { type: string; name: string }

function apiAccounts() {
  return accounts.filter((account) => account.provider === 'gmail' || account.provider === 'outlook');
}

function apiState(accountId: string): MockApiRules {
  mockApiRules[accountId] ??= {
    enabled: false, lastSyncAt: null, error: null, syncing: false, cleanupPending: false,
    gmailAcknowledged: false, links: {}, held: {},
  };
  return mockApiRules[accountId]!;
}

function apiFolders(accountId: string): Map<string, MockApiFolder> {
  const rows = (handlers.list_mailboxes?.({}) ?? []) as Array<{ id: string; account_id: string; name: string; mailbox_type: string }>;
  return new Map(rows
    .filter((row) => row.account_id === accountId)
    .map((row) => [row.id, { type: row.mailbox_type, name: row.name }]));
}

interface MockConditions { from: string | null; to: string | null; subject: string | null; body: string | null; any: boolean }

/** The same reading of a rule's trigger as the backend's `read_conditions`. */
function apiConditions(rule: MockRule): MockConditions | MockReason {
  if (rule.trigger_type !== 'on_receive') return { kind: 'trigger', detail: null };
  const out: MockConditions = { from: null, to: null, subject: null, body: null, any: false };
  const keys: Record<string, 'from' | 'to' | 'subject' | 'body'> = {
    from_contains: 'from', to_contains: 'to', subject_contains: 'subject', body_contains: 'body',
  };
  for (const [key, value] of Object.entries(rule.trigger_config)) {
    const field = keys[key];
    if (field) out[field] = String(value ?? '').trim() || null;
    else if (key === 'match') out.any = value === 'any';
    else return { kind: 'condition', detail: key };
  }
  if (!out.from && !out.to && !out.subject && !out.body) return { kind: 'invalid', detail: null };
  return out;
}

const apiConditionCount = (c: MockConditions) => [c.from, c.to, c.subject, c.body].filter((v) => v !== null).length;
function apiIsAddress(value: string): boolean {
  const parts = value.split('@');
  const [local, domain] = parts;
  return parts.length === 2 && !!local && !!domain && domain.includes('.') && !domain.startsWith('.')
    && !domain.endsWith('.') && !/\s/.test(value);
}
const apiPlain = (value: string) => ![...value].some((ch) => ch === '"' || ch === '\\' || ch.charCodeAt(0) < 32 || ch.charCodeAt(0) === 127);

/* `?mockForwardingVerified=a@b,c@d`: Gmail's verified forwarding addresses. */
function mockForwardingVerified(): string[] {
  if (typeof window === 'undefined') return [];
  const listed = new URLSearchParams(window.location.search).get('mockForwardingVerified') ?? '';
  return listed.split(',').map((address) => address.trim().toLowerCase()).filter(Boolean);
}

const apiForward = (rule: MockRule) => rule.actions.find((action) => /^forward(_no_copy)?:/.test(action)) ?? null;
const apiForwardAddress = (rule: MockRule) => apiForward(rule)?.replace(/^[^:]*:/, '') ?? null;
/** What a confirmation is about: the kind and the address, however typed. */
const apiForwardKey = (action: string | null | undefined) => action?.replace(/:(.*)$/s, (_, to: string) => `:${to.trim().toLowerCase()}`) ?? null;
/** Its forward waits for the person's confirmation. */
const apiUnconfirmed = (rule: MockRule) => apiForward(rule) !== null
  && apiForwardKey(rule.server_forward_ack) !== apiForwardKey(apiForward(rule));
const apiMailbox = (address: string) => address.toLowerCase().replace(/\+[^@]*@/, '@');

/** Why the provider cannot run the whole rule, or the body it would be given; the backend's `map_rule`. */
function apiMapRule(provider: string, rule: MockRule, accountId: string): MockMapped {
  const parsed = apiConditions(rule);
  if ('kind' in parsed) return { reason: parsed };
  const c = parsed;
  const actions = rule.actions;
  if (actions.length === 0) return { reason: { kind: 'invalid', detail: null } };
  const gmail = provider === 'gmail';
  if (!gmail && c.any && apiConditionCount(c) > 1) return { reason: { kind: 'condition', detail: 'any' } };
  for (const value of [c.from, c.to, c.subject, c.body]) {
    if (value !== null && !apiPlain(value)) return { reason: { kind: 'condition', detail: 'characters' } };
  }
  if (gmail) {
    if (c.to !== null) return { reason: { kind: 'condition', detail: 'recipient' } };
    if (c.body !== null) return { reason: { kind: 'condition', detail: 'body' } };
    if (c.from === null || !apiIsAddress(c.from) || c.subject !== null) {
      return { reason: { kind: 'condition', detail: 'substring' } };
    }
  } else {
    if (c.body !== null) return { reason: { kind: 'condition', detail: 'body' } };
    if ([c.from, c.to].some((value) => value !== null && !value.includes('@'))) {
      return { reason: { kind: 'condition', detail: 'substring' } };
    }
  }
  const folders = apiFolders(accountId);
  const add = new Set<string>();
  const remove = new Set<string>();
  const act: Record<string, unknown> = {};
  let forward: string | null = null;
  for (const action of actions) {
    const [kind = action, value = ''] = action.split(/:(.*)/s);
    if (kind === 'mark_read') {
      remove.add('UNREAD');
      act.markAsRead = true;
    } else if (kind === 'star' && gmail) {
      add.add('STARRED');
    } else if (kind === 'move_to_folder') {
      const folder = folders.get(value);
      if (!folder || ['inbox', 'sent', 'drafts'].includes(folder.type)) return { reason: { kind: 'folder', detail: null } };
      // Archive is "not in the Inbox": nothing to add.
      if (!(gmail && folder.type === 'archive')) add.add(folder.name);
      remove.add('INBOX');
      act.moveToFolder = folder.name;
    } else if (kind === 'forward' || kind === 'forward_no_copy') {
      // Both providers keep the message.
      if (kind === 'forward_no_copy') return { reason: { kind: 'action', detail: kind } };
      if (c.from?.includes('@') && apiMailbox(c.from) === apiMailbox(value)) {
        return { reason: { kind: 'condition', detail: 'forwardLoop' } };
      }
      if (gmail && !mockForwardingVerified().includes(value.toLowerCase())) {
        return { reason: { kind: 'condition', detail: 'forwardUnverified' } };
      }
      forward = value;
      act.forwardTo = value;
    } else {
      return { reason: { kind: 'action', detail: kind } };
    }
  }
  const body = gmail
    ? { criteria: { from: c.from }, action: { add: [...add].sort(), remove: [...remove].sort(), forward } }
    : {
      conditions: { sender: c.from, recipient: c.to, subject: c.subject },
      actions: act,
    };
  // A forward runs at a provider only for a rule of that one account.
  if (forward && !rule.account_id) return { reason: { kind: 'condition', detail: 'forwardAllAccounts' } };
  return { body };
}

/** Gmail matches a sender by its own words, so other mail can match than in Satchel. */
function apiInexact(provider: string, rule: MockRule, accountId: string): boolean {
  return provider === 'gmail' && 'body' in apiMapRule(provider, rule, accountId);
}

const apiMoves = (rule: MockRule) => rule.actions.some((action) => action.startsWith('move_to_folder:'));
const apiOnlyMoves = (rule: MockRule) => rule.actions.length === 1 && apiMoves(rule);

/** Whether one message can match both rules (the backend's `may_overlap`). */
function apiMayOverlap(a: MockRule, b: MockRule): boolean {
  const x = apiConditions(a);
  const y = apiConditions(b);
  if ('kind' in x || 'kind' in y) return true;
  if ((x.any && apiConditionCount(x) > 1) || (y.any && apiConditionCount(y) > 1)) return true;
  if (!x.from || !y.from) return true;
  const [lx, dx, ...restX] = x.from.toLowerCase().split('@');
  const [ly, dy, ...restY] = y.from.toLowerCase().split('@');
  if (dx === undefined || dy === undefined || restX.length > 0 || restY.length > 0) return true;
  return (lx!.endsWith(ly!) || ly!.endsWith(lx!)) && (dx.startsWith(dy) || dy.startsWith(dx));
}

/**
 * What an account's rules run as on the provider, in the order Satchel
 * applies them (the backend's `plan`): a lower rule that moves while a higher
 * one may too stays local unless the order can be said (Outlook, rules that
 * only move).
 */
function apiPlan(provider: string, accountId: string, entries: Array<{ rule: MockRule; chosen: boolean }>) {
  const graph = provider === 'outlook';
  const mapped: MockMapped[] = entries.map(({ rule }) => apiMapRule(provider, rule, accountId));
  const run = entries.map(() => false);
  const stop = entries.map(() => false);
  entries.forEach((entry, j) => {
    if (!entry.chosen || 'reason' in mapped[j]!) return;
    if (apiMoves(entry.rule)) {
      const higher = entries.map((_, i) => i).filter((i) => i < j && apiMoves(entries[i]!.rule)
        && apiMayOverlap(entries[i]!.rule, entry.rule));
      if (higher.length > 0) {
        if (!(graph && apiOnlyMoves(entry.rule) && higher.every((i) => run[i]))) {
          mapped[j] = { reason: { kind: 'condition', detail: 'overlap' } };
          return;
        }
        for (const i of higher) stop[i] = true;
      }
    }
    run[j] = true;
  });
  if (graph) {
    entries.forEach((entry, j) => {
      if (run[j] && !apiMoves(entry.rule)
        && entries.some((other, i) => i < j && stop[i] && run[i] && apiMayOverlap(other.rule, entry.rule))) {
        mapped[j] = { reason: { kind: 'condition', detail: 'overlap' } };
        run[j] = false;
      }
    });
    entries.forEach((_, i) => {
      const body = mapped[i]!;
      if (run[i] && stop[i] && 'body' in body) body.body = { ...body.body, stopProcessingRules: true };
    });
  }
  return new Map(entries.flatMap((entry, i) => (entry.chosen ? [[entry.rule.id, mapped[i]!] as const] : [])));
}

function apiInScope(accountId: string, rule: MockRule): boolean {
  return rule.is_active && (!rule.account_id || rule.account_id === accountId);
}

const apiFingerprint = (body: Record<string, unknown>) => JSON.stringify(body);

function apiPlanFor(account: { id: string; provider: string }) {
  const links = apiState(account.id).links;
  const entries = mockRules.filter((rule) => apiInScope(account.id, rule))
    .map((rule) => ({
      rule, chosen: rule.run_on_server && links[rule.id]?.conflict !== 'released' && !apiUnconfirmed(rule),
    }));
  return apiPlan(account.provider, account.id, entries);
}

function apiScopeGranted(accountId: string): boolean {
  const scopes = oauthScopes.get(accountId) ?? defaultScopes(accountId);
  return scopes.includes(googleRulesScope) || scopes.includes(outlookRulesScope);
}

/** The worker's answer: copies of the chosen, mappable rules, or none when off. */
function mockFinishApiSync(accountId: string) {
  mockSettleApiSync(accountId);
  // The worker announces it, as the backend does.
  emitLocalBackendEvent('server-rules:changed');
}

function mockSettleApiSync(accountId: string) {
  const state = apiState(accountId);
  const account = accounts.find((entry) => entry.id === accountId);
  state.syncing = false;
  if (!account) return;
  if (!apiScopeGranted(accountId)) {
    state.error = 'backend.errors.serverRules.scopeMissing';
    return;
  }
  state.error = null;
  if (!state.enabled) {
    // A copy the person asked to restore is removed with the rest; the ones
    // that need a decision stay, as does the memory of a release.
    state.links = Object.fromEntries(Object.entries(state.links)
      .filter(([, link]) => link.conflict !== null && link.conflict !== 'restore'));
    state.cleanupPending = mockHoldsCopy(state);
    return;
  }
  // Nothing goes to Gmail before the person confirmed its matching.
  const plan = account.provider === 'gmail' && !state.gmailAcknowledged ? new Map() : apiPlanFor(account);
  const next: Record<string, MockApiLink> = {};
  for (const [ruleId, link] of Object.entries(state.links)) {
    // A release ends only when the rule is deleted, not when its scope changes.
    if (link.conflict === 'drifted' || link.conflict === 'unresolved') next[ruleId] = link;
    else if (link.conflict === 'released' && mockRules.some((rule) => rule.id === ruleId)) next[ruleId] = link;
  }
  for (const [ruleId, mapped] of plan) {
    if (!('body' in mapped)) continue;
    const held = next[ruleId];
    if (held && held.conflict !== 'restore') continue;
    const rule = mockRules.find((entry) => entry.id === ruleId);
    if (rule && state.held[ruleId] && state.held[ruleId] === apiForwardAddress(rule)) {
      state.error = 'backend.errors.serverRules.forwardHeld';
      continue;
    }
    next[ruleId] = { fingerprint: apiFingerprint(mapped.body), conflict: null };
  }
  state.links = next;
  state.lastSyncAt = new Date().toISOString();
  // `?mockServerRulesDrift`: the first copy of an account is edited at the provider, once.
  if (!mockApiDrifted.has(accountId) && typeof window !== 'undefined'
    && new URLSearchParams(window.location.search).has('mockServerRulesDrift')) {
    const first = Object.entries(state.links).find(([, link]) => link.conflict === null);
    if (first) {
      state.links[first[0]] = { ...first[1], conflict: 'drifted' };
      mockApiDrifted.add(accountId);
    }
  }
}

/** Queue a sync: the account reads as syncing until the worker answers. */
function mockQueueApiSync(accountId: string) {
  const state = apiState(accountId);
  state.syncing = true;
  setTimeout(() => mockFinishApiSync(accountId), 50);
}

function mockQueueAllApiSyncs() {
  for (const account of apiAccounts()) {
    const state = apiState(account.id);
    if (state.enabled || state.cleanupPending) mockQueueApiSync(account.id);
  }
}

/** A renewed sign-in lets an account that waited for it carry on. */
function mockResumeApiRules(accountId: string) {
  const state = apiState(accountId);
  if (state.enabled || state.cleanupPending) mockQueueApiSync(accountId);
}

/** Whether the provider may still hold a copy Satchel has to remove. */
function mockHoldsCopy(state: MockApiRules): boolean {
  return Object.values(state.links).some((link) => link.conflict !== 'released');
}

function mockSetApiRules(accountId: string, enabled: boolean | null) {
  const account = apiAccounts().find((entry) => entry.id === accountId);
  if (!account) throw new Error('backend.errors.serverRules.unsupported');
  const state = apiState(accountId);
  if (enabled === true && account.provider === 'gmail' && !state.gmailAcknowledged
    && mockRules.some((rule) => rule.run_on_server && apiInScope(accountId, rule))) {
    throw new Error('backend.errors.serverRules.gmailMatchingUnconfirmed');
  }
  if (enabled !== null) {
    state.enabled = enabled;
    if (!enabled) state.cleanupPending = mockHoldsCopy(state);
  }
  mockQueueApiSync(accountId);
  return mockServerRulesOverview();
}

function mockResolveApiRule(accountId: string, ruleId: string, resolution: string) {
  const state = apiState(accountId);
  const link = state.links[ruleId];
  const allowed = link?.conflict === 'drifted' && (resolution === 'restore' || resolution === 'release')
    || (link?.conflict === 'unresolved' && (resolution === 'release' || resolution === 'retry'));
  if (!link || !allowed) throw new Error('backend.errors.serverRules.noConflict');
  // Forgetting a lost create: the next sync makes the copy anew.
  if (resolution === 'retry') {
    delete state.links[ruleId];
    mockQueueApiSync(accountId);
    return mockServerRulesOverview();
  }
  // Letting go is remembered: the rule is not uploaded again until chosen anew.
  // The rule left at the provider goes on forwarding.
  const rule = mockRules.find((entry) => entry.id === ruleId);
  const address = rule ? apiForwardAddress(rule) : null;
  if (resolution === 'release' && address) state.held[ruleId] = address;
  if (resolution === 'release') state.links[ruleId] = { fingerprint: '', conflict: 'released' };
  else state.links[ruleId] = { ...link, conflict: 'restore' };
  mockQueueApiSync(accountId);
  return mockServerRulesOverview();
}

/** The provider's own rules: listed read-only, never taken over (ADR 0031). */
function mockApiForeignRules(provider: string) {
  // Gmail filters are read-only: none of its matches means Satchel's.
  const rules = provider === 'gmail'
    ? [{
      remote_id: 'filter-1', name: null, enabled: true,
      conditions: [
        { kind: 'from', value: 'boss@example.com', mappable: true },
        { kind: 'hasAttachment', value: null, mappable: false },
      ],
      actions: [{ kind: 'archive', value: null, mappable: false }, { kind: 'star', value: null, mappable: true }],
    }, {
      remote_id: 'filter-2', name: null, enabled: true,
      conditions: [{ kind: 'from', value: 'billing@example.com', mappable: true }],
      actions: [{ kind: 'star', value: null, mappable: true }, { kind: 'markRead', value: null, mappable: true }],
    }]
    : [{
      remote_id: 'rule-1', name: 'Newsletters', enabled: true,
      conditions: [
        { kind: 'from', value: 'news', mappable: true },
        { kind: 'importance', value: null, mappable: false },
      ],
      actions: [{ kind: 'move_to_folder', value: 'Newsletters', mappable: true },
        { kind: 'stopProcessingRules', value: null, mappable: false }],
    }, {
      remote_id: 'rule-2', name: 'Invoices', enabled: true,
      conditions: [{ kind: 'from', value: 'billing@example.com', mappable: true }],
      actions: [{ kind: 'markRead', value: null, mappable: true }],
    }];
  return rules;
}

function mockConfirmServerForward(ruleId: string, forward: string) {
  const rule = mockRules.find((entry) => entry.id === ruleId);
  if (!rule || apiForwardKey(apiForward(rule)) !== apiForwardKey(forward)) {
    throw new Error('backend.errors.serverRules.forwardChanged');
  }
  rule.server_forward_ack = apiForwardKey(forward);
  mockQueueAllApiSyncs();
  return mockServerRulesOverview();
}

const placementWeight = (placement: MockPlacement) => (placement.state === 'local' ? 2 : placement.state === 'pending' ? 1 : 0);

function mockServerRulesOverview() {
  const sieve = mockSieveOverview();
  const apiAccountList = apiAccounts();
  const enabledApi = apiAccountList.filter((account) => apiState(account.id).enabled);
  const plans = new Map(enabledApi.map((account) => [account.id, apiPlanFor(account)]));
  const rules = sieve.rules.map((placement) => {
    const rule = mockRules.find((entry) => entry.id === placement.rule_id)!;
    const inScope = enabledApi.filter((account) => apiInScope(account.id, rule));
    const address = apiForwardAddress(rule);
    const forwardHeld = address && Object.values(mockApiRules).some((state) => state.held[rule.id] === address)
      ? address : null;
    const empty = {
      api_eligible: false, api_unsupported: null as MockReason | null, api_inexact: false,
      conflicts: [], errors: [], forward_held: forwardHeld,
    };
    if (inScope.length === 0) return { ...placement, ...empty };
    const unsupported = inScope.map((account) => apiMapRule(account.provider, rule, account.id))
      .flatMap((mapped) => ('reason' in mapped ? [mapped.reason] : []))[0] ?? null;
    const inexact = inScope.some((account) => apiInexact(account.provider, rule, account.id));
    const facts = { ...empty, api_eligible: true, api_unsupported: unsupported, api_inexact: inexact };
    const conflicts = inScope.flatMap((account) => {
      const link = apiState(account.id).links[rule.id];
      return link?.conflict === 'drifted' || link?.conflict === 'unresolved'
        ? [{ account_id: account.id, kind: link.conflict }] : [];
    });
    if (!rule.run_on_server) return { ...placement, ...facts, conflicts };
    const released = inScope.filter((account) => apiState(account.id).links[rule.id]?.conflict === 'released');
    const active = inScope.filter((account) => !released.includes(account));
    const planned = active.map((account) => plans.get(account.id)?.get(rule.id));
    const local = planned.flatMap((mapped) => (mapped && 'reason' in mapped ? [mapped.reason] : []))[0]
      ?? (active.length === 0 ? { kind: 'condition', detail: 'released' }
        : apiUnconfirmed(rule) ? unsupported ?? { kind: 'condition', detail: 'forwardUnconfirmed' } : null);
    const serverIds = active.filter((account) => {
      const mapped = plans.get(account.id)?.get(rule.id);
      const link = apiState(account.id).links[rule.id];
      return mapped && 'body' in mapped && link && link.conflict === null
        && link.fingerprint === apiFingerprint(mapped.body);
    }).map((account) => account.id);
    const everywhere = active.length > 0 && serverIds.length === active.length;
    const apiActions: MockPlacement[] = rule.actions.map((action) => {
      const own = inScope.map((account) => apiMapRule(account.provider, { ...rule, actions: [action] }, account.id))
        .flatMap((mapped) => ('reason' in mapped ? [mapped.reason] : []))[0] ?? null;
      if (own || local) return { state: 'local', reason: own ?? local };
      return { state: everywhere ? 'server' : 'pending', reason: null };
    });
    const actions = placement.actions.length === 0
      ? apiActions
      : placement.actions.map((entry, index) => {
        const other = apiActions[index];
        return other && placementWeight(other) > placementWeight(entry) ? other : entry;
      });
    return {
      ...placement,
      ...facts,
      conflicts,
      server_account_ids: [...placement.server_account_ids, ...serverIds],
      local_reason: placement.local_reason ?? local,
      pending: placement.pending || (local === null && !everywhere),
      actions,
    };
  });
  return {
    ...sieve,
    api_accounts: apiAccountList.map((account) => {
      const state = apiState(account.id);
      const names = new Map(mockRules.map((rule) => [rule.id, rule.name]));
      return {
        account_id: account.id,
        display_name: account.displayName,
        email: account.email,
        provider: account.provider,
        enabled: state.enabled,
        syncing: state.syncing,
        synced_rule_count: Object.values(state.links).filter((link) => link.conflict === null).length,
        last_sync_at: state.lastSyncAt,
        last_error: state.error,
        cleanup_pending: state.cleanupPending,
        gmail_matching_acknowledged: state.gmailAcknowledged,
        conflicts: Object.entries(state.links)
          .filter(([, link]) => link.conflict === 'drifted' || link.conflict === 'unresolved')
          .map(([ruleId, link]) => ({ rule_id: ruleId, rule_name: names.get(ruleId) ?? null, kind: link.conflict })),
        foreign_rules: state.enabled && state.lastSyncAt && !state.error
          ? mockApiForeignRules(account.provider)
          : [],
      };
    }),
    rules,
  };
}

function mockEnableServerRules(accountId: string, choice: string, expectedActive: string | null) {
  const sieve = mockSieve(accountId);
  if (sieve.availability !== 'available') throw new Error('backend.errors.serverRules.notConfigured');
  const { server } = sieve;
  sieve.enabled = true;
  let mode: 'direct' | 'wrapper';
  let previous = sieve.previous;
  if (server.active === null || server.active === 'satchel') {
    mode = 'direct';
  } else if (server.active === 'satchel-main') {
    mode = 'wrapper';
  } else if (choice === 'ask' || expectedActive !== server.active) {
    // An answer counts only for the script the person was shown.
    sieve.serverActive = false;
    sieve.consent = server.active;
    return mockServerRulesOverview();
  } else if (choice === 'wrapper') {
    if (!server.extensions.includes('include')) throw new Error('backend.errors.serverRules.includeUnavailable');
    previous = server.active;
    server.scripts['satchel-main'] = `include :personal "satchel";\ninclude :personal "${server.active}";`;
    mode = 'wrapper';
  } else {
    previous = server.active;
    mode = 'direct';
  }
  server.scripts.satchel = '# Satchel-managed script';
  server.active = mode === 'wrapper' ? 'satchel-main' : 'satchel';
  Object.assign(sieve, { serverActive: true, mode, previous, consent: null, lastPushAt: new Date().toISOString() });
  return mockServerRulesOverview();
}

function mockDisableServerRules(accountId: string, force: boolean) {
  const sieve = mockSieve(accountId);
  const { server } = sieve;
  // Forced: the server is not contacted, so Satchel's scripts stay on it.
  if (!force) {
    if (server.active === 'satchel' || server.active === 'satchel-main') {
      server.active = sieve.previous && server.scripts[sieve.previous] ? sieve.previous : null;
    }
    delete server.scripts['satchel-main'];
    delete server.scripts.satchel;
  }
  Object.assign(sieve, { enabled: false, serverActive: false, mode: null, previous: null, consent: null });
  return mockServerRulesOverview();
}

/* -------------------------------------------------------------------------- */
/* Transport                                                                  */
/* -------------------------------------------------------------------------- */

export async function sendCommand<T>(command: string, payload?: Payload): Promise<T> {
  try {
    assertCommandPayload(command, payload);
  } catch (error) {
    const message = `mock backend: invalid payload for "${command}": ${String(error)}`;
    console.error(message);
    throw new Error(message);
  }
  if (forcedFailures().has(command)) {
    throw new Error(`mock backend: forced failure for "${command}"`);
  }
  commandCounts[command] = (commandCounts[command] ?? 0) + 1;
  const handler = handlers[command];
  if (!handler) {
    // Loud on purpose: a silently swallowed command is how the suite ends up
    // proving nothing. `core-flows.pw.ts` fails the run on this message.
    const message = `mock backend: unimplemented command "${command}"`;
    console.error(message);
    throw new Error(message);
  }
  return handler(payload ?? {}) as T;
}
