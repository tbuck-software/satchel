<script setup lang="ts">
import { useActionClock } from '@/composables/useActionClock';
import { useResizeObserver, useTextareaAutosize } from '@vueuse/core';
import { defineAsyncComponent, computed, nextTick, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue';
import { isValidRecipient, recipientChipLabel } from '@/utils/recipients';
import type { AnchorBox } from '@/utils/popoverPlacement';
import { attachmentBytes, encodeBase64 } from '@/utils/attachmentBytes';
import { useI18n } from 'vue-i18n';
import { useRoute, useRouter } from 'vue-router';
import type {
  BackendDraft,
  BackendOutgoingAttachment,
  BackendSendMessagePayload,
  BackendSendMessageResult,
} from '@/types/composer';
import { useAccountsStore } from '@/stores/accounts';
import { useConnectionStore } from '@/stores/connection';
import { useAliasesStore } from '@/stores/aliases';
import { useDraftsStore } from '@/stores/drafts';
import { bodyHtmlWithInlineImages, useMessagesStore } from '@/stores/messages';
import { useSettingsStore } from '@/stores/settings';
import { useTemplatesStore } from '@/stores/templates';
import { useThreadsStore } from '@/stores/threads';
import RecipientChips from '@/components/mail/RecipientChips.vue';
import AttachmentDropZone from '@/components/mail/AttachmentDropZone.vue';
import TemplatePicker from '@/components/mail/TemplatePicker.vue';
import RichTextEditor from '@/components/mail/RichTextEditor.vue';
import ComposerSignature from '@/components/mail/ComposerSignature.vue';
import ComposerThreadContext from '@/components/mail/ComposerThreadContext.vue';
import ComposerSenderField from '@/components/mail/ComposerSenderField.vue';
import MailMergeBar from '@/components/mail/MailMergeBar.vue';
import { useMailMergeStore } from '@/stores/mailMerge';
import { contactsMergeSource, mergeDurationMinutes, mergeToken, type MailMergeSource } from '@/utils/mailMerge';
import type { ComposerMailMergeSeed } from '@/stores/composer';
import SegmentedControl from '@/components/ui/SegmentedControl.vue';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';
import SplitButton from '@/components/ui/SplitButton.vue';
import IconButton from '@/components/ui/IconButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import { CalendarCheck, CalendarClock, ChevronDown, Ellipsis, FileText, Mails, Paperclip, Save, Send, Trash2, X } from 'lucide';
import { composerHtmlFromText, hasComposerHtmlHistory, hasComposerTextHistory, isComposerHistoryIntro } from '@/utils/composerHistory';
import { useComposerBody } from '@/composables/useComposerBody';
import type { ComposerMode } from '@/stores/composer';
import { useAttachmentActions } from '@/composables/useAttachmentActions';
import { useComposerCloseGuard } from '@/composables/useComposerCloseGuard';
import {
  useComposerDraftPersistence,
  type ComposerStatus,
} from '@/composables/useComposerDraftPersistence';
import {
  useComposerCrypto,
  type ComposerCryptoMethod,
} from '@/composables/useComposerCrypto';
import { useComposerInlineAttachments, type ComposerInlineAttachmentEditor } from '@/composables/useComposerInlineAttachments';
import { useThreadEmlDrop } from '@/composables/useThreadEmlDrop';
import { useRecipientDrop } from '@/composables/useRecipientDrop';
import { openDraftTarget, type OpenDraftTarget } from '@/composables/openDraftTarget';
import type { RecipientField } from '@/utils/appDrag';
import { useComposerLocalBackup } from '@/composables/useComposerLocalBackup';
import { useDraftEditorClaim } from '@/composables/useDraftEditorClaim';
import { useComposerSignature } from '@/composables/useComposerSignature';
import { useComposerTransport } from '@/composables/useComposerTransport';
import { useComposerCaretFollow } from '@/composables/useComposerCaretFollow';
import { useUiStore } from '@/stores/ui';
import { useConfirm } from '@/composables/useConfirm';
import { useToast, type ToastAction } from '@/composables/useToast';
import { useToastClearance } from '@/composables/useToastClearance';
import { outboxErrorLabel } from '@/utils/outboxLabels';
import { queuedDraftNeedsOutbox } from '@/utils/outboxState';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { backendErrorStringParam, translateBackendError } from '@/utils/backendErrors';
import {
  formatTimestamp,
  mergeRecipients,
} from '@/utils/composerText';
import { ariaKeyshortcuts, bindingKeycaps, formatBinding } from '@/config/keybindings';
import { composerSendBlocker } from '@/utils/composerSendBlocker';
import { toLocalMinute } from '@/utils/sendLater';
import { deferredChangeTracker } from '@/utils/deferredChangeTracker';
import {
  findResendSource,
  resendEditorHtml,
  forwardThreadPrefill,
  normalizeOwnedAddresses,
  replyThreadPrefill,
} from '@/utils/composerThreadPrefill';
import { composerDraftInput, composerDraftSnapshot, composerRecoveryContent, hasMeaningfulComposerContent, type ComposerDraftState } from '@/utils/composerDraftState';
import type { ComposerBackup, ComposerBackupContent } from '@/persistence/composerBackup';

const SendLaterMenu = defineAsyncComponent(() => import('@/components/mail/SendLaterMenu.vue'));
// Free slots and their text load the first time someone asks for them.
const InsertAvailabilityDialog = defineAsyncComponent(() => import('@/components/mail/InsertAvailabilityDialog.vue'));
const MailMergeSourceDialog = defineAsyncComponent(() => import('@/components/mail/MailMergeSourceDialog.vue'));
const MailMergeReviewDialog = defineAsyncComponent(() => import('@/components/mail/MailMergeReviewDialog.vue'));

const props = withDefaults(defineProps<{
  embedded?: boolean;
  mode?: ComposerMode;
  threadId?: string | null;
  initialDraftId?: string | null;
  initialTo?: string[];
  initialCc?: string[];
  initialBcc?: string[];
  initialSubject?: string;
  initialBody?: string;
  initialBodyUnsaved?: boolean;
  initialBodyHtml?: string | null;
  /** Start in mail merge mode, with these contacts as the list when given. */
  initialMailMerge?: ComposerMailMergeSeed | null;
  /** Bumped by the palette's "Mail merge…" while this composer is open. */
  mailMergeRequests?: number;
}>(), {
  embedded: false,
  mode: 'new',
  threadId: null,
  initialDraftId: null,
  initialTo: () => [],
  initialCc: () => [],
  initialBcc: () => [],
  initialSubject: '',
  initialBody: '',
  initialBodyUnsaved: false,
  initialBodyHtml: null,
  initialMailMerge: null,
  mailMergeRequests: 0,
});

const emit = defineEmits<{
  sent: [];
  close: [];
  'update:title': [value: string];
  /** What a draft opened as a new message turned out to be once it loaded. */
  'update:mode': [value: ComposerMode];
}>();

const route = useRoute();
const router = useRouter();
const { t } = useI18n();

const accountsStore = useAccountsStore();
const aliasesStore = useAliasesStore();
const settings = useSettingsStore();
const ui = useUiStore();
/**
 * The phone composer is one scrolling column, Apple Mail style: the fields
 * scroll away with the body instead of staying pinned over the keyboard.
 */
const isPhone = computed(() => ui.isMobile);
const templatesStore = useTemplatesStore();
const draftsStore = useDraftsStore();
const threadsStore = useThreadsStore();
const messagesStore = useMessagesStore();
const attachmentActions = useAttachmentActions();
const composerTransport = useComposerTransport();
const toast = useToast();
const confirm = useConfirm();
const mailMergeStore = useMailMergeStore();
const supportsBackend = composerTransport.commandsAvailable();

const accountId = ref<string>('');
const missingBackupSender = ref<string | null>(null);
const aliasEmail = ref<string | null>(null);
const to = ref<string[]>([...props.initialTo]);
const cc = ref<string[]>([...props.initialCc]);
const bcc = ref<string[]>([...props.initialBcc]);
const showCcBcc = ref(cc.value.length > 0 || bcc.value.length > 0);
const subject = ref(props.initialSubject);
const body = ref(props.initialBody);
const bodyHtml = ref<string | null>(props.initialBodyHtml);
const { writingText, writingHtml, historyText, historyHtml, removeHistory } = useComposerBody(body, bodyHtml);
const writingTextarea = ref<HTMLTextAreaElement>();
const historyTextarea = ref<HTMLTextAreaElement>();
useTextareaAutosize({ element: writingTextarea, input: writingText });
useTextareaAutosize({ element: historyTextarea, input: historyText });
const contextThreadId = ref<string | null>(props.threadId);
const replyToMessageId = ref<string | null>(null);
const attachments = ref<BackendOutgoingAttachment[]>([]);
const sending = ref(false);
const discarding = ref(false);
const status = ref<ComposerStatus | null>(null);
// Without a network a send only reaches the Outbox; say so before and after.
const connection = useConnectionStore();
const offline = computed(() => !connection.online);
const scheduledFor = ref<string | null>(null);
const scheduleClock = useActionClock(() => scheduledFor.value !== null);
const followUpAt = ref<string | null>(null);
const followUpLocal = computed({
  get() {
    if (!followUpAt.value) return '';
    const date = new Date(followUpAt.value);
    return Number.isFinite(date.getTime()) ? toLocalMinute(date) : '';
  },
  set(value: string) {
    const date = new Date(value);
    followUpAt.value = Number.isFinite(date.getTime()) ? date.toISOString() : null;
  },
});
const showTemplatePicker = ref(false);
const showAvailability = ref(false);
const showSendLater = ref(false);
const sendLaterAnchor = ref<AnchorBox | null>(null);

/*
 * Mail merge: the list replaces To/Cc/Bcc, Send opens the review, and the
 * review starts a job that sends one copy per recipient through the outbox.
 */
const mergeSource = ref<MailMergeSource | null>(
  props.initialMailMerge?.contacts?.length
    ? contactsMergeSource(
      props.initialMailMerge.contacts,
      props.initialMailMerge.label ?? t('mailMerge.source.contactsLabel', { count: props.initialMailMerge.contacts.length }, props.initialMailMerge.contacts.length),
    )
    : null,
);
const showMergeSource = ref(Boolean(props.initialMailMerge) && !mergeSource.value);
const showMergeReview = ref(false);
const mergeBusy = ref(false);
const mergeError = ref<string | null>(null);
/** Where a picked field goes: the field the caret was in last. */
const mergeInsertTarget = ref<'subject' | 'body'>('body');
const subjectInputRef = ref<HTMLInputElement | null>(null);
/** One token per review: a start sent again after a lost answer finds its job. */
const mergeRequestId = ref('');

function openSendLater(event: MouseEvent | KeyboardEvent) {
  const trigger = event.currentTarget as HTMLElement;
  trigger.focus({ preventScroll: true });
  const rect = trigger.getBoundingClientRect();
  sendLaterAnchor.value = { left: rect.right, right: rect.right, top: rect.top, bottom: rect.top };
  showSendLater.value = true;
}
const priority = ref<'high' | 'normal' | 'low'>('normal');
/**
 * Plain-text composition. Seeded from the global preference but switchable per
 * message, like Outlook and Thunderbird. When on, no HTML body is sent at all
 * — not an HTML body that merely looks plain.
 */
const plainTextCompose = ref(settings.composePlainText);
const richEditorRef = ref<InstanceType<typeof RichTextEditor> | null>(null);
const signatureRef = ref<InstanceType<typeof ComposerSignature> | null>(null);
const moreSettingsRef = ref<HTMLDetailsElement | null>(null);
const historyEditorRef = ref<InstanceType<typeof RichTextEditor> | null>(null);
/**
 * Finding the quote parses the whole body, so it is looked for once typing
 * pauses rather than on every keystroke.
 */
const quotedHistory = deferredChangeTracker(
  () => Boolean(contextThreadId.value && (plainTextCompose.value
    ? hasComposerTextHistory(body.value)
    : hasComposerHtmlHistory(bodyHtml.value))),
  (value) => { hasQuotedHistory.value = value; },
  250,
);
const hasQuotedHistory = ref(quotedHistory.current());
const historyFoldRequested = ref(true);
/** Folded only while it is a reply's quote; a forward's message stays in view. */
const historyFolded = computed({
  get: () => historyFoldRequested.value && hasQuotedHistory.value
    && (props.mode === 'reply' || props.mode === 'reply-all'),
  set: (folded: boolean) => { historyFoldRequested.value = folded; },
});
/**
 * The quote below already holds every message of the thread (one intro line
 * per quoted message): "Show conversation" would open them a second time.
 */
const quoteHoldsWholeThread = computed(() => {
  const threadId = contextThreadId.value;
  if (!threadId || !hasQuotedHistory.value) return false;
  const sent = messagesStore.getByThread(threadId).filter((message) => !message.isDraft).length;
  const quoted = historyText.value.split('\n').filter((line) => isComposerHistoryIntro(line.replace(/^>\s*/, ''))).length;
  return sent <= Math.max(1, quoted);
});

async function removeQuotedHistory() {
  removeHistory();
  await nextTick();
  quotedHistory.settle();
}
const toFieldRef = ref<InstanceType<typeof RecipientChips> | null>(null);
const ccFieldRef = ref<InstanceType<typeof RecipientChips> | null>(null);
const scrollRef = ref<HTMLElement | null>(null);
useComposerCaretFollow(scrollRef, () => isPhone.value);

/*
 * Phone: Cc, Bcc and From wait behind one "Cc/Bcc, From:" row under To. They
 * stay in the DOM while folded (inert, zero height): iOS only raises the
 * keyboard for a focus() inside the tap itself, and a field that mounts a tick
 * later misses it. Once open they stay open, so a field never folds away
 * under the user's focus.
 */
const phoneFoldOpen = ref(false);
const phoneFoldRef = ref<HTMLElement | null>(null);
const phoneFoldClosed = computed(() => isPhone.value && !phoneFoldOpen.value);

function openPhoneFold() {
  phoneFoldRef.value?.removeAttribute('inert');
  ccFieldRef.value?.focus();
  phoneFoldOpen.value = true;
}

/**
 * Where a fresh composer starts typing.
 *
 * A reply, a forward and a resend already know who they are going to, so the
 * body is the first empty thing. "New mail" does not: `n` followed by an
 * address used to put the address in the message.
 */
const startsInRecipients = computed(
  () => props.mode === 'new' && props.initialTo.length === 0 && !props.initialDraftId,
);

/*
 * A reply already knows where it goes. On the desktop its From/To/Subject
 * rows fold into one "To: names" line so the answer starts at the top; a
 * click, a recipient drag or an invalid address opens them.
 */
const addressingOpen = ref(false);
const addressingFolded = computed(() =>
  !isPhone.value
  && !addressingOpen.value
  && !mergeSource.value
  && (props.mode === 'reply' || props.mode === 'reply-all')
  && to.value.length > 0
  && [...to.value, ...cc.value, ...bcc.value].every(isValidRecipient));

/** Names the thread already knows for an address, so the line reads as people. */
const knownRecipientNames = computed(() => {
  const names = new Map<string, string>();
  const threadId = props.threadId;
  if (!threadId) return names;
  for (const message of messagesStore.getByThread(threadId)) {
    for (const person of [message.from, ...message.to, ...(message.cc ?? [])]) {
      const name = person?.name?.trim();
      const email = person?.email?.trim().toLowerCase();
      if (name && email && name.toLowerCase() !== email) names.set(email, name);
    }
  }
  return names;
});

function recipientSummary(tokens: readonly string[]): string {
  return tokens
    .map((token) => knownRecipientNames.value.get(token.trim().toLowerCase()) ?? recipientChipLabel(token))
    .join(', ');
}

function openAddressing() {
  addressingOpen.value = true;
  void nextTick(() => toFieldRef.value?.focus());
}
const attachmentZoneRef = ref<InstanceType<typeof AttachmentDropZone> | null>(null);
const attachTitle = computed(() => (attachments.value.length > 0
  ? t('compose.toolbar.attachWithCount', { count: attachments.value.length })
  : t('compose.toolbar.attach')));
// Send and the composer's own status line: no toast may sit on them.
const composeRef = ref<HTMLElement | null>(null);
const footerRef = ref<HTMLElement | null>(null);
const optionsSpace = ref<{ height: number; width: number }>();
useToastClearance(footerRef);

function measureOptionsSpace() {
  const section = composeRef.value;
  const footer = footerRef.value;
  const more = moreSettingsRef.value;
  if (!section || !footer || !more) return;
  const footerRect = footer.getBoundingClientRect();
  const anchorLeft = isPhone.value ? footerRect.left : more.getBoundingClientRect().left;
  optionsSpace.value = {
    height: Math.max(0, footerRect.top - section.getBoundingClientRect().top),
    width: Math.max(0, footerRect.right - anchorLeft),
  };
}

// Notices move the footer. The outer window and phone keyboard also change
// how much vertical space is available to the menu.
useResizeObserver([composeRef, footerRef], measureOptionsSpace);
const composerInlineAttachments = useComposerInlineAttachments(
  attachments,
  (): ComposerInlineAttachmentEditor => ({
    insertAttachmentImage: (image) => richEditorRef.value?.insertAttachmentImage(image),
    removeAttachmentImage: (image) => {
      richEditorRef.value?.removeAttachmentImage(image);
      historyEditorRef.value?.removeAttachmentImage(image);
    },
  }),
);
// Threads dragged from the list arrive as their original `.eml`.
let emlDropStatus: ComposerStatus | null = null;
const threadEmlDrop = useThreadEmlDrop(
  attachments,
  {
    loading: (text) => {
      emlDropStatus = { tone: 'info', text };
      status.value = emlDropStatus;
    },
    done: () => {
      if (status.value === emlDropStatus) status.value = null;
      emlDropStatus = null;
    },
    error: (text) => {
      emlDropStatus = null;
      status.value = { tone: 'error', text };
    },
  },
  () => sending.value,
);

// Contacts and chips dragged onto the composer. The id tells this
// composer's chips (a move between its fields) from anyone else's.
const composerDragId = typeof crypto !== 'undefined' && 'randomUUID' in crypto
  ? crypto.randomUUID()
  : `composer-${Math.random().toString(36).slice(2)}`;

function recipientsOf(field: RecipientField) {
  return field === 'to' ? to : field === 'cc' ? cc : bcc;
}

function addRecipients(field: RecipientField, addresses: string[]) {
  const list = recipientsOf(field);
  const next = [...list.value];
  for (const address of addresses) if (!next.includes(address)) next.push(address);
  if (next.length !== list.value.length) list.value = next;
}

function removeRecipients(field: RecipientField, addresses: string[]) {
  const list = recipientsOf(field);
  list.value = list.value.filter((value) => !addresses.includes(value));
}

// Cc and Bcc open while a recipient hovers the composer, so either can take
// it, and fold away again if the drop left them empty.
let ccBccOpenedForDrag = false;
const recipientDrop = useRecipientDrop({
  composerId: composerDragId,
  addToTo: (addresses) => addRecipients('to', addresses),
  // A mail merge has no recipient fields: its list comes from the merge source.
  disabled: () => sending.value || mergeSource.value !== null,
  onActiveChange: (active) => {
    if (active) {
      addressingOpen.value = true;
      if (!showCcBcc.value && !isPhone.value) {
        showCcBcc.value = true;
        ccBccOpenedForDrag = true;
      }
      return;
    }
    if (!ccBccOpenedForDrag) return;
    ccBccOpenedForDrag = false;
    if (cc.value.length === 0 && bcc.value.length === 0) showCcBcc.value = false;
  },
});

function onComposerDragEnter(event: DragEvent) {
  threadEmlDrop.onDragEnter(event);
  recipientDrop.onDragEnter(event);
}
function onComposerDragOver(event: DragEvent) {
  threadEmlDrop.onDragOver(event);
  recipientDrop.onDragOver(event);
}
function onComposerDragLeave(event: DragEvent) {
  threadEmlDrop.onDragLeave(event);
  recipientDrop.onDragLeave(event);
}
function onComposerDrop(event: DragEvent) {
  threadEmlDrop.onDrop(event);
  recipientDrop.onDrop(event);
}

// What a drop does, offered to the keyboard: the palette's "Attach to draft",
// a contact's "Add to draft".
const draftTarget: OpenDraftTarget = {
  attach: (source) => threadEmlDrop.attach(source),
  canAddRecipients: () => mergeSource.value === null,
  addRecipients: (addresses) => {
    if (mergeSource.value === null) addRecipients('to', addresses);
  },
};
openDraftTarget.value = draftTarget;
onBeforeUnmount(() => {
  if (openDraftTarget.value === draftTarget) openDraftTarget.value = null;
});
const initialized = ref(false);
/** Failed draft loads must not persist or send an empty replacement. */
const draftLoadFailed = ref(false);
// A loaded reply or draft shows its history control at once, not after a pause.
watch(initialized, (ready) => {
  if (ready) quotedHistory.settle();
}, { flush: 'post' });

const accounts = computed(() => accountsStore.emailAccounts);
const activeAccount = computed(() =>
  missingBackupSender.value !== null
    ? undefined
    : accounts.value.find((a) => a.id === accountId.value) ?? accounts.value[0],
);
const accountAliases = computed(() =>
  activeAccount.value ? aliasesStore.aliasesFor(activeAccount.value.id) : [],
);
/**
 * One flat "Von" picker over every identity — each account's primary address
 * plus its aliases — like Gmail's and Apple Mail's From menu, instead of two
 * chained selects for account and alias.
 */
const identityChoices = computed(() =>
  accounts.value.map((account) => ({
    account,
    options: [
      {
        key: `${account.id}|${account.email.toLowerCase()}`,
        label: account.email,
        accountId: account.id,
        aliasEmail: null as string | null,
      },
      ...aliasesStore.aliasesFor(account.id).map((alias) => ({
        key: `${account.id}|${alias.email.toLowerCase()}`,
        label: t('compose.identityAlias', { email: alias.email }),
        accountId: account.id,
        aliasEmail: alias.email as string | null,
      })),
    ],
  })),
);

const currentIdentityKey = computed(
  () => missingBackupSender.value === null ? `${accountId.value}|${fromAddress.value.toLowerCase()}` : '',
);

function onIdentitySelected(key: string) {
  const choice = identityChoices.value
    .flatMap((group) => group.options)
    .find((option) => option.key === key);
  if (!choice) return;
  if (choice.accountId !== accountId.value) contextThreadId.value = null;
  accountId.value = choice.accountId;
  aliasEmail.value = choice.aliasEmail;
  missingBackupSender.value = null;
}
const fromAddress = computed(() => missingBackupSender.value ?? aliasEmail.value ?? activeAccount.value?.email ?? '');
const draftReplyTo = ref<string | null>(null);
const replyTo = computed(() => draftReplyTo.value ?? (aliasEmail.value ? activeAccount.value?.email ?? null : null));
const {
  load: loadSignatures,
  availableSignatures,
  selectedSignatureId,
  signatureVariant,
  signaturePreviewLoading,
  signatureOverrideText,
  signatureOverrideHtml,
  signatureDisplayHtml,
  signatureDisplayText,
  signatureOverrideActive,
  clearOverride: clearSignatureOverride,
  syncSelection: syncSignatureSelection,
  refreshPreview: refreshSignaturePreview,
  select: onSignatureSelect,
  selectVariant: onSignatureVariantChange,
  edit: onSignatureEdit,
} = useComposerSignature({
  activeAccount,
  fromAddress,
  contextThreadId,
  supportsBackend,
  transport: composerTransport,
});
const {
  load: loadCrypto,
  smimeSignCertId,
  smimeEncrypt,
  pgpSignKeyId,
  pgpEncrypt,
  cryptoMethod,
  cryptoOptions,
  canSignSelected,
  canEncryptSelected,
  cryptoSign,
  cryptoEncrypt,
  cryptoHint,
} = useComposerCrypto({
  to,
  cc,
  bcc,
  fromAddress,
  t,
});
/**
 * A fresh reply opens with someone else's mail plus reply defaults. An editor
 * normalization (e.g. another empty paragraph) is not a draft. Keep real
 * changes to recipients, subject, delivery options, quote or signature edits.
 */
let freshReplyPrefill: string | null = null;

function replyPrefillSnapshot(state: ComposerDraftState) {
  return composerDraftSnapshot({
    ...state,
    body: historyText.value,
    bodyHtml: state.plainText ? null : historyHtml.value,
    signatureId: null,
    signatureVariant: 'auto',
  });
}
function hasDraftContent() {
  const state = currentDraftState();
  if (freshReplyPrefill === null) return hasMeaningfulComposerContent(state);
  return hasMeaningfulComposerContent({
    body: writingText.value,
    bodyHtml: state.plainText ? null : writingHtml.value,
    attachments: state.attachments,
  }) || replyPrefillSnapshot(state) !== freshReplyPrefill;
}

const {
  draftId,
  serverRevision: draftRevision,
  saveError,
  recordDraftConflict,
  noteLoadedDraft,
  saveAsNewDraft,
  persist: persistDraft,
  persistLatest: persistLatestDraft,
  startAutosave,
  pause: pauseDraftPersistence,
  resume: resumeDraftPersistence,
  finish: finishDraftPersistence,
  discard: discardPersistedDraft,
  closeWithoutSaving: closeDraftWithoutSaving,
} = useComposerDraftPersistence({
  initialized,
  sending,
  status,
  buildInput: () => (activeAccount.value || missingBackupSender.value !== null) && !draftLoadFailed.value
    ? composerDraftInput(currentDraftState())
    : null,
  initialContentUnsaved: () => props.initialBodyUnsaved && Boolean(props.initialBody.trim()),
  canSave: () => missingBackupSender.value === null,
  hasMeaningfulContent: hasDraftContent,
  drafts: draftsStore,
  t,
  onCaughtUp: () => localBackup.clear(),
  onSaved: (input) => markCloseBaselineSaved(input),
  keepLocalCopy: () => localBackup.keep(),
});
const {
  captureBaseline: captureCloseBaseline,
  markSaved: markCloseBaselineSaved,
  hasMeaningfulContent,
  shouldConfirmClose,
  closeWithoutSaving: closeGuardWithoutSaving,
  installStandaloneCloseGuard,
  isPopout,
  closePopout,
} = useComposerCloseGuard({
  embedded: () => props.embedded,
  standalone: () => route.query.standalone === '1',
  supportsNativeWindow: composerTransport.nativeWindowAvailable(),
  initialized,
  currentState: currentDraftState,
  hasMeaningfulContent: hasDraftContent,
  hasSavedDraft: () => draftRevision.value !== null,
  persistDraft: persistLatestDraft,
  finishDraftPersistence,
  closeDraftWithoutSaving,
  draftConflict,
  confirmLeaveAfterConflict,
});
const localBackup = useComposerLocalBackup({
  enabled: initialized,
  draftId,
  content: backupContent,
  hasMeaningfulContent: () => draftRevision.value !== null || hasDraftContent(),
});
const editorClaim = useDraftEditorClaim(draftId, {
  // Another window has this draft and was brought forward; this one steps aside.
  onRefused: () => {
    toast.info(t('compose.draft.openElsewhere'));
    void leaveComposer();
  },
});

async function closeWithoutSaving() {
  localBackup.clear();
  await closeGuardWithoutSaving();
}

/** Another editor changed or removed this draft. */
function draftConflict() {
  return saveError.value?.kind === 'conflict';
}

/**
 * Closing must stay possible when saving no longer can. It asks first, because
 * what is in this editor is on no disk.
 */
async function confirmLeaveAfterConflict(): Promise<boolean> {
  const leave = await confirm.ask({
    title: t('compose.draft.conflictClose.title'),
    body: t('compose.draft.conflictClose.body'),
    confirmLabel: t('compose.draft.conflictClose.confirm'),
    tone: 'danger',
  });
  if (leave) await closeWithoutSaving();
  return leave;
}

/** Leaves without saving: embedded composers close, popouts close their window. */
async function leaveComposer() {
  await closeWithoutSaving();
  if (props.embedded) emit('close');
  else if (isPopout()) await closePopout();
  else await router.push({ name: 'inbox' });
}

/**
 * The Outbox action after a scheduled draft failed to load, when nothing
 * loaded could be saved. The embedded composer is a modal over the mailbox
 * and closes first. Its local backup stays, so text typed since is offered
 * again.
 */
async function leaveForOutbox() {
  if (props.embedded) {
    await closeGuardWithoutSaving();
    emit('close');
  }
  await router.push({ name: 'outbox' });
}

const sendBlocker = computed(() => composerSendBlocker({
  initialized: initialized.value,
  sending: sending.value,
  draftLoadFailed: draftLoadFailed.value,
  hasAccount: Boolean(activeAccount.value),
  to: to.value,
  cc: cc.value,
  bcc: bcc.value,
  body: body.value,
  attachmentCount: attachments.value.length,
  scheduledFor: scheduledFor.value,
  mergeRecipients: mergeSource.value ? mergeSource.value.rows.length : null,
}, scheduleClock.now.value));
const canSend = computed(() => sendBlocker.value === null && !draftConflict());
const missingBackupSenderNotice = computed(() => {
  const address = missingBackupSender.value;
  if (address === null) return null;
  return address
    ? t('compose.backup.missingSender', { address })
    : t('compose.backup.missingSenderUnknown');
});
/** What the sender can do about a disabled Send button, if anything. */
const sendBlockedHint = computed(() => {
  if (draftConflict()) return saveError.value?.message ?? null;
  const blocker = sendBlocker.value;
  if (!blocker) return null;
  switch (blocker.reason) {
    case 'draftLoadFailed': return t('compose.sendBlocked.draftLoadFailed');
    case 'noAccount': return missingBackupSender.value === null ? t('compose.sendBlocked.noAccount') : t('compose.backup.chooseSender');
    case 'noRecipients': return t('compose.sendBlocked.noRecipients');
    case 'invalidRecipients':
      return t('compose.sendBlocked.invalidRecipients', { addresses: blocker.invalid.join(', ') });
    case 'invalidSchedule': return t('compose.sendBlocked.invalidSchedule');
    case 'empty': return t('compose.sendBlocked.empty');
    default: return null;
  }
});
const sendHintId = `compose-send-hint-${useId()}`;
const toFieldId = `compose-to-${useId()}`;
const ccFieldId = `compose-cc-${useId()}`;
const bccFieldId = `compose-bcc-${useId()}`;
const senderFieldId = `compose-sender-${useId()}`;
const subjectFieldId = `compose-subject-${useId()}`;
const sendShortcut = {
  label: formatBinding('mod+enter'),
  keys: bindingKeycaps('mod+enter'),
  aria: ariaKeyshortcuts('mod+enter'),
};

watch(accountId, () => {
  // Keep the alias only when it belongs to the newly selected account; the
  // identity picker sets both values together.
  if (aliasEmail.value && !accountAliases.value.some((alias) => alias.email === aliasEmail.value)) {
    aliasEmail.value = null;
  }
  if (initialized.value) syncSignatureSelection();
});

watch(aliasEmail, () => {
  if (initialized.value) syncSignatureSelection();
});

// Recipients already in Cc/Bcc, or a sender other than the account's own
// address, are shown rather than folded away.
watch(
  () => cc.value.length > 0 || bcc.value.length > 0 || aliasEmail.value !== null,
  (shown) => {
    if (shown) phoneFoldOpen.value = true;
  },
  { immediate: true },
);

function ownedAddresses() {
  return normalizeOwnedAddresses([
    ...accountsStore.accounts.map((account) => account.email),
    ...aliasesStore.items.map((alias) => alias.email),
  ]);
}

async function loadDraft() {
  const id = props.initialDraftId || (route.query.draftId as string | undefined);
  if (!id) return;
  const draft = await draftsStore.fetchOne(id);
  if (!draft) throw new Error(t('backend.errors.messageNotAvailableLocally'));
  if (draft.send_cancelled) toast.info(t('compose.schedule.editCancelled'));
  await applyDraft(draft);
  // A reply carries the message it answers.
  emit('update:mode', draft.send_options?.reply_to_message_id ? 'reply' : 'new');
}

async function applyDraft(draft: BackendDraft) {
  if (draft.content_error) throw new Error(translateBackendError(draft.content_error) ?? t('drafts.unavailable'));
  draftId.value = draft.id;
  draftRevision.value = draft.revision ?? 0;
  contextThreadId.value = draft.thread_id ?? null;
  accountId.value = draft.account_id;
  aliasEmail.value =
    draft.from_address && draft.from_address !== activeAccount.value?.email
      ? draft.from_address
      : null;
  to.value = draft.to ?? [];
  cc.value = draft.cc ?? [];
  bcc.value = draft.bcc ?? [];
  showCcBcc.value = cc.value.length > 0 || bcc.value.length > 0;
  subject.value = draft.subject ?? '';
  body.value = draft.body ?? '';
  plainTextCompose.value = !draft.body_html;
  attachments.value = draft.attachments ?? [];
  noteLoadedDraft(draft.attachments);
  bodyHtml.value = composerInlineAttachments.hydrateInlineImages(
    draft.body_html ?? null,
    attachments.value,
  );
  scheduledFor.value = draft.scheduled_for ?? null;
  draftReplyTo.value = draft.reply_to ?? null;
  replyToMessageId.value = draft.send_options?.reply_to_message_id ?? null;
  followUpAt.value = draft.send_options?.follow_up_at ?? null;
  cryptoMethod.value = draft.send_options?.smime_sign_with_cert_id || draft.send_options?.smime_encrypt_to_recipients
    ? 'smime' : draft.send_options?.pgp_sign_with_key_id || draft.send_options?.pgp_encrypt_to_recipients ? 'pgp' : 'none';
  await nextTick();
  smimeSignCertId.value = draft.send_options?.smime_sign_with_cert_id ?? null;
  smimeEncrypt.value = draft.send_options?.smime_encrypt_to_recipients ?? false;
  pgpSignKeyId.value = draft.send_options?.pgp_sign_with_key_id ?? null;
  pgpEncrypt.value = draft.send_options?.pgp_encrypt_to_recipients ?? false;
  priority.value = draft.send_options?.priority ?? 'normal';
  selectedSignatureId.value = draft.signature_id ?? null;
  signatureVariant.value = draft.signature_variant ?? (selectedSignatureId.value ? 'auto' : 'none');
  signatureOverrideText.value = draft.signature_override_text ?? null;
  signatureOverrideHtml.value = draft.signature_override_html ?? null;
}

function defaultComposerTitle() {
  if (props.mode === 'forward') return t('common.forward');
  if (props.mode === 'resend') return t('compose.title.resend');
  if (props.mode.startsWith('reply')) return t('common.reply');
  return t('compose.title.new');
}

function appendThreadBody(prefill: { body: string | null; bodyHtml: string | null }) {
  if (prefill.body === null) return;
  // Keep initial text and anything typed while older bodies were loading.
  const paragraph = document.createElement('p');
  paragraph.textContent = body.value;
  const existingHtml = bodyHtml.value || (body.value
    ? paragraph.outerHTML.replace(/\r\n?|\n/g, '<br>')
    : '');
  body.value += prefill.body;
  bodyHtml.value = existingHtml + (prefill.bodyHtml ?? '');
}

async function initializeThreadContext() {
  const threadId = props.threadId;
  if (!threadId || props.mode === 'new') return;
  contextThreadId.value = threadId;
  if (!threadsStore.threads.some((thread) => thread.id === threadId)) {
    await threadsStore.load();
  }
  await messagesStore.loadByThread(threadId);
  // Thread loading prioritizes the newest bodies. Quotes need the complete
  // older messages too, rather than the snippets in their preview rows.
  if (props.mode !== 'resend') {
    const missing = messagesStore.getByThread(threadId)
      .filter((message) => !message.isDraft && message.bodyLoaded === false)
      .map((message) => message.id);
    if (missing.length) await messagesStore.loadAttachmentsForMessages(threadId, missing);
  }
  const thread = threadsStore.threads.find((item) => item.id === threadId);
  const threadMessages = messagesStore.getByThread(threadId);
  if (thread?.accountId) accountId.value = thread.accountId;

  if (props.mode === 'resend') {
    const own = ownedAddresses();
    let source = findResendSource(threadMessages, own);
    contextThreadId.value = null;
    if (!source) return;
    await messagesStore.loadAttachmentsForMessages(threadId, [source.id]);
    source = messagesStore.getByThread(threadId).find((message) => message.id === source?.id) ?? source;
    to.value = source.to.map((participant) => participant.email);
    cc.value = (source.cc ?? []).map((participant) => participant.email);
    showCcBcc.value = cc.value.length > 0;
    subject.value = source.subject || thread?.subject || '';
    body.value = source.bodyText ?? '';
    bodyHtml.value = resendEditorHtml(bodyHtmlWithInlineImages(source));
    const copiedAttachments: Array<BackendOutgoingAttachment | null> = await Promise.all(source.attachments.map(async (attachment) => {
      try {
        const dataUrl = attachment.dataUrl;
        const downloaded = dataUrl
          ? null
          : await attachmentActions.downloadAttachment(attachment.id);
        // A forwarded attachment over 4 MiB arrives as a cache path, not
        // base64. Reading it back here is what keeps it on the message.
        const contentBase64 = dataUrl?.split(',')[1]
          ?? (downloaded ? encodeBase64(await attachmentBytes(downloaded)) : undefined);
        if (!contentBase64) return null;
        return {
          filename: downloaded?.filename || attachment.filename,
          mime_type: downloaded?.mime_type || attachment.contentType,
          content_base64: contentBase64,
          content_id: attachment.contentId ?? null,
          inline: Boolean(attachment.isInline),
        } satisfies BackendOutgoingAttachment;
      } catch {
        return null;
      }
    }));
    attachments.value = copiedAttachments.filter(
      (attachment): attachment is BackendOutgoingAttachment => attachment !== null,
    );
    return;
  }

  if (props.mode === 'forward') {
    const prefill = forwardThreadPrefill(threadMessages, thread?.subject ?? '');
    subject.value = prefill.subject;
    appendThreadBody(prefill);
    return;
  }

  const prefill = replyThreadPrefill(
    props.mode === 'reply-all' ? 'reply-all' : 'reply',
    threadMessages,
    thread?.subject ?? '',
    ownedAddresses(),
  );
  subject.value = prefill.subject;
  to.value = prefill.to;
  cc.value = prefill.cc;
  showCcBcc.value = prefill.cc.length > 0;
  replyToMessageId.value = prefill.replyToMessageId;
  appendThreadBody(prefill);
}

type SetupPart = 'accounts' | 'signatures' | 'aliases' | 'templates' | 'security';

/** Side loads that fail leave their feature empty, not the composer dead. */
const failedSetupParts = ref<SetupPart[]>([]);
const retryingSetup = ref(false);

function setupLoaders(): Array<[SetupPart, () => Promise<unknown>]> {
  const loaders: Array<[SetupPart, () => Promise<unknown>]> = [
    ['accounts', () => accountsStore.load()],
    ['signatures', () => loadSignatures()],
    ['aliases', () => aliasesStore.load()],
    ['templates', () => templatesStore.load()],
  ];
  if (supportsBackend) loaders.push(['security', () => loadCrypto()]);
  return loaders;
}

async function runSetupLoads(only?: SetupPart[]) {
  const loaders = setupLoaders().filter(([part]) => !only || only.includes(part));
  const results = await Promise.allSettled(loaders.map(([, load]) => load()));
  failedSetupParts.value = loaders
    .filter(([part], index) => {
      const result = results[index];
      if (part === 'templates' && templatesStore.loadFailed) return true;
      if (result?.status !== 'rejected') return false;
      console.warn(`composer setup: ${part} failed to load`, result.reason);
      return true;
    })
    .map(([part]) => part);
  if (!accountId.value) {
    accountId.value = accountsStore.activeAccountId || accountsStore.accounts[0]?.id || '';
  }
}

const SETUP_PART_KEYS: Record<SetupPart, string> = {
  accounts: 'compose.setup.parts.accounts',
  signatures: 'compose.setup.parts.signatures',
  aliases: 'compose.setup.parts.aliases',
  templates: 'compose.setup.parts.templates',
  security: 'compose.setup.parts.security',
};

const setupErrorDetail = computed(() =>
  failedSetupParts.value.map((part) => t(SETUP_PART_KEYS[part])).join(', '),
);

async function retrySetup() {
  if (retryingSetup.value) return;
  retryingSetup.value = true;
  try {
    await runSetupLoads([...failedSetupParts.value]);
    syncSignatureSelection();
    await refreshSignaturePreview();
  } finally {
    retryingSetup.value = false;
  }
}

onMounted(async () => {
  const fromDraft = Boolean(props.initialDraftId || route.query.draftId);
  try {
    await runSetupLoads();
    syncSignatureSelection();
    try {
      if (fromDraft) await loadDraft();
      else await initializeThreadContext();
    } catch (err) {
      const text = translateBackendError(err)
        ?? outboxErrorLabel(backendErrorLabel(err));
      status.value = { tone: 'error', text };
      // A popout has no mailbox to route into; the message names the place.
      toast.error(text, queuedDraftNeedsOutbox(err) && !isPopout() ? {
        action: { label: t('nav.folders.outbox'), handler: leaveForOutbox },
      } : undefined);
      draftLoadFailed.value = fromDraft;
    }
    if (!fromDraft) syncSignatureSelection();
    await refreshSignaturePreview();
    await nextTick();
  } finally {
    // Whatever failed above, typing from here on is tracked, autosaved and
    // guarded on close.
    if (!fromDraft && (props.mode === 'reply' || props.mode === 'reply-all')) {
      freshReplyPrefill = replyPrefillSnapshot(currentDraftState());
    }
    captureCloseBaseline();
    initialized.value = true;
    if (props.initialBodyUnsaved && props.initialBody.trim()) localBackup.keep();
    emit('update:title', subject.value || defaultComposerTitle());
    startAutosave();
  }
  offerLocalBackup();
  if (props.embedded && startsInRecipients.value && to.value.length === 0) {
    toFieldRef.value?.focus();
  }
  await installStandaloneCloseGuard();
});

function backupContent(): ComposerBackupContent {
  return composerRecoveryContent(currentDraftState());
}

function sameBackupText(a: ComposerBackupContent, b: ComposerBackupContent) {
  const key = (content: ComposerBackupContent) => composerDraftSnapshot({ ...content, attachments: [] });
  return key(a) === key(b);
}

/** A local copy a closed composer left behind, waiting for the user's call. */
const backupOffer = ref<ComposerBackup | null>(null);

function offerLocalBackup() {
  const blankNew = startsInRecipients.value && !props.initialSubject && !props.initialBody;
  if (!draftId.value && !blankNew) return;
  const orphan = localBackup.findOrphan(draftId.value);
  if (!orphan) return;
  if (sameBackupText(orphan.content, backupContent())) {
    localBackup.discardOrphan(orphan);
    return;
  }
  backupOffer.value = orphan;
}

async function restoreBackup() {
  const offer = backupOffer.value;
  if (!offer) return;
  backupOffer.value = null;
  // A blank composer takes over the draft the copy belongs to, if it still exists.
  if (offer.draftId && offer.draftId !== draftId.value) {
    const draft = await draftsStore.fetchOne(offer.draftId).catch(() => null);
    if (draft) await applyDraft(draft);
  }
  const { content } = offer;
  const originalAccount = accounts.value.find((account) => account.id === content.accountId);
  missingBackupSender.value = originalAccount ? null : content.fromAddress;
  accountId.value = content.accountId;
  aliasEmail.value = originalAccount && content.fromAddress && content.fromAddress !== originalAccount.email
    ? content.fromAddress
    : null;
  if (!originalAccount) phoneFoldOpen.value = true;
  to.value = [...content.to];
  cc.value = [...content.cc];
  bcc.value = [...content.bcc];
  showCcBcc.value = cc.value.length > 0 || bcc.value.length > 0;
  subject.value = content.subject;
  plainTextCompose.value = content.plainText;
  body.value = content.body;
  bodyHtml.value = composerInlineAttachments.hydrateInlineImages(content.bodyHtml, attachments.value);
  contextThreadId.value = content.threadId;
  draftReplyTo.value = content.replyTo;
  scheduledFor.value = content.scheduledFor;
  replyToMessageId.value = content.sendOptions.reply_to_message_id ?? null;
  followUpAt.value = content.sendOptions.follow_up_at ?? null;
  cryptoMethod.value = content.sendOptions.smime_sign_with_cert_id || content.sendOptions.smime_encrypt_to_recipients
    ? 'smime' : content.sendOptions.pgp_sign_with_key_id || content.sendOptions.pgp_encrypt_to_recipients ? 'pgp' : 'none';
  await nextTick();
  smimeSignCertId.value = content.sendOptions.smime_sign_with_cert_id ?? null;
  smimeEncrypt.value = content.sendOptions.smime_encrypt_to_recipients ?? false;
  pgpSignKeyId.value = content.sendOptions.pgp_sign_with_key_id ?? null;
  pgpEncrypt.value = content.sendOptions.pgp_encrypt_to_recipients ?? false;
  priority.value = content.sendOptions.priority ?? 'normal';
  selectedSignatureId.value = content.signatureId;
  signatureVariant.value = content.signatureVariant;
  signatureOverrideText.value = content.signatureOverrideText;
  signatureOverrideHtml.value = content.signatureOverrideHtml;
  // The account existing does not make the recovered text durable. Retain the
  // old record unless a complete replacement was actually stored.
  if (localBackup.keep()) localBackup.discardOrphan(offer);
}

function dismissBackup() {
  if (backupOffer.value) localBackup.discardOrphan(backupOffer.value);
  backupOffer.value = null;
}

const backupOfferTitle = computed(() =>
  backupOffer.value
    ? t('compose.backup.title', { time: formatTimestamp(backupOffer.value.savedAt) })
    : '',
);

const retryingSave = ref(false);

async function retrySave() {
  retryingSave.value = true;
  try {
    await persistDraft({});
  } finally {
    retryingSave.value = false;
  }
}

async function saveConflictAsNewDraft() {
  retryingSave.value = true;
  try {
    await saveAsNewDraft();
  } finally {
    retryingSave.value = false;
  }
}

/** Undo Send, kept reachable in a popout until its window has passed. */
const popoutUndo = ref<{ queuedId: string; until: number } | null>(null);
/** What a popout says after a send that needs attention, in place of the form. */
const popoutNotice = ref<string | null>(null);
const undoSecondsLeft = ref(0);
const undoing = ref(false);
let undoTimer: ReturnType<typeof setInterval> | null = null;

function stopUndoTimer() {
  if (undoTimer !== null) clearInterval(undoTimer);
  undoTimer = null;
}

function tickUndoWindow() {
  const pending = popoutUndo.value;
  if (!pending) return;
  undoSecondsLeft.value = Math.max(0, Math.ceil((pending.until - Date.now()) / 1000));
  if (undoSecondsLeft.value === 0 && !undoing.value) {
    stopUndoTimer();
    void closePopout();
  }
}

function startPopoutUndo(queuedId: string, untilIso: string) {
  popoutUndo.value = { queuedId, until: Date.parse(untilIso) };
  tickUndoWindow();
  undoTimer = setInterval(tickUndoWindow, 250);
}

async function undoFromPopout() {
  const pending = popoutUndo.value;
  if (!pending || undoing.value) return;
  undoing.value = true;
  try {
    const draft = await composerTransport.undoSend(pending.queuedId);
    stopUndoTimer();
    toast.success(t('app.mail.sendCancelled'));
    // Reopen the restored draft in this window, from a clean composer.
    window.location.replace(
      router.resolve({ name: 'compose', query: { standalone: '1', draftId: draft.id } }).href,
    );
  } catch (err) {
    undoing.value = false;
    toast.error(t('app.mail.cancelFailed', {
      error: backendErrorLabel(err),
    }));
  }
}

onBeforeUnmount(stopUndoTimer);

/**
 * Where the composer goes once a send is committed. A popout closes: routing
 * it into the mailbox showed a sidebar with no stores behind it.
 */
async function leaveAfterSend(
  result: BackendSendMessageResult,
  location: { name: string; params?: Record<string, string> },
) {
  if (props.embedded) return;
  if (!isPopout()) {
    await router.push(location);
    return;
  }
  if (result.status === 'queued' && result.queued_id && result.undo_until) {
    startPopoutUndo(result.queued_id, result.undo_until);
  } else if (result.status === 'delivery_unknown' || result.status === 'delivered') {
    popoutNotice.value = result.status === 'delivered'
      ? t('compose.status.sentLocalSaveFailed')
      : t('outbox.status.deliveryUnknown');
  } else {
    await closePopout();
  }
}

function focusComposeBody(event: MouseEvent) {
  const target = event.target as HTMLElement;
  if (target.closest('.ProseMirror, [data-composer-signature], [data-composer-context], button, input, select, textarea, a, [contenteditable="true"]')) {
    return;
  }
  if (plainTextCompose.value) writingTextarea.value?.focus();
  else richEditorRef.value?.focusEditor();
}

watch(
  [accountId, aliasEmail, contextThreadId, selectedSignatureId, signatureVariant],
  () => {
    if (initialized.value) void refreshSignaturePreview();
  },
);

watch(subject, (value) => {
  emit('update:title', value || defaultComposerTitle());
});

/**
 * The composer closes on success, and its status line with it: in the docked
 * composer that line was the only sign a mail went out. Repeat the outcome as
 * a toast, which outlives the window. A page or pop-out keeps its own line.
 */
function announceAfterClose(tone: 'success' | 'info' | 'warning', text: string, action?: ToastAction) {
  if (!props.embedded) return;
  const options = action ? { action } : {};
  if (tone === 'success') toast.success(text, options);
  else if (tone === 'warning') toast.warning(text, options);
  else toast.info(text, options);
}

/** The message as Send hands it over; a mail merge sends the same. */
function sendPayload(account: { id: string; displayName: string; senderName?: string }): BackendSendMessagePayload {
  return {
    accountId: account.id,
    to: to.value,
    cc: cc.value,
    bcc: bcc.value,
    subject: subject.value.trim() || t('compose.noSubject'),
    body: body.value,
    bodyHtml: plainTextCompose.value
      ? null
      : composerInlineAttachments.serializeInlineImages(bodyHtml.value ?? composerHtmlFromText(body.value)),
    threadId: contextThreadId.value,
    replyToMessageId: replyToMessageId.value,
    attachments: attachments.value,
    fromAddress: fromAddress.value,
    fromName: account.senderName ?? account.displayName,
    replyTo: replyTo.value,
    draftId: draftRevision.value === null ? null : draftId.value,
    expectedRevision: draftRevision.value,
    scheduledFor: scheduledFor.value,
    followUpAt: followUpAt.value,
    smimeSignWithCertId: smimeSignCertId.value,
    smimeEncryptToRecipients: smimeEncrypt.value,
    pgpSignWithKeyId: pgpSignKeyId.value,
    pgpEncryptToRecipients: pgpEncrypt.value,
    priority: priority.value,
    signatureId: selectedSignatureId.value,
    signatureVariant: signatureVariant.value,
    signatureOverrideText: signatureOverrideText.value,
    signatureOverrideHtml: plainTextCompose.value ? null : signatureOverrideHtml.value,
  };
}

async function send() {
  scheduleClock.refresh();
  if (!canSend.value || !activeAccount.value) {
    // The shortcut has no greyed-out button to look at; say why nothing happened.
    if (sendBlockedHint.value && missingBackupSender.value === null) {
      status.value = { tone: 'warning', text: sendBlockedHint.value };
    }
    return;
  }
  // A mail merge never sends from here: the review comes first.
  if (mergeSource.value) {
    mergeError.value = null;
    mergeRequestId.value = crypto.randomUUID();
    showMergeReview.value = true;
    return;
  }
  sending.value = true;
  let sendCommitted = false;
  try {
    await pauseDraftPersistence();
    // A save already in flight can discover a conflict while Send is waiting.
    if (draftConflict() || !activeAccount.value) return;
    status.value = null;
    const result = await composerTransport.sendMessage(sendPayload(activeAccount.value));
    sendCommitted = true;
    finishDraftPersistence();
    localBackup.clear();
    // The send took the draft row. Reply picks a thread's draft from this
    // list, so a stale entry would reopen a draft that no longer exists.
    void draftsStore.load();
    // The draft has left this editor; Undo in another window may reopen it.
    editorClaim.release();
    if (result.status === 'sent') {
      status.value = {
        tone: 'success',
        text: t('compose.status.sentFrom', { address: fromAddress.value }),
      };
      // The words the queue's `outbox:sent` toast uses for a delivered mail.
      announceAfterClose('success', t('app.mail.sent'));
      if (!isPopout()) {
        // The send receipt is final; reads must not keep the editor open.
        // Revalidate the exact cached row (it can move to Later) and merge
        // page one without replacing the pages the reader already loaded.
        // A standalone route resolves an uncached thread in its reader.
        void Promise.allSettled([
          accountsStore.load(),
          threadsStore.refreshThreads([result.thread_id]),
          threadsStore.refreshHead(),
          messagesStore.refreshThread(result.thread_id),
        ]);
      }
      // A popout closes its webview; the main window gets the backend event.
      emit('sent');
      await leaveAfterSend(result, { name: 'thread', params: { id: result.thread_id } });
    } else if (result.status === 'delivery_unknown') {
      toast.error(t('outbox.status.deliveryUnknown'));
      emit('sent');
      await leaveAfterSend(result, { name: 'outbox' });
    } else if (result.status === 'delivered') {
      status.value = { tone: 'warning', text: t('compose.status.sentLocalSaveFailed') };
      announceAfterClose('warning', status.value.text);
      emit('sent');
      await leaveAfterSend(result, { name: 'outbox' });
    } else if (result.status === 'scheduled') {
      status.value = {
        tone: 'info',
        text: t('compose.status.scheduledFor', { time: formatScheduled(scheduledFor.value) }),
      };
      announceAfterClose('info', status.value.text);
      emit('sent');
      await leaveAfterSend(result, { name: 'inbox' });
    } else {
      status.value = { tone: 'info', text: t(offline.value ? 'compose.status.queuedOffline' : 'compose.status.queued') };
      // With an undo window the native `outbox:undo-window` event raises the
      // Undo toast; a second toast would only repeat it.
      // Offline, the toast says where the mail waits and goes there.
      const toOutbox = offline.value
        ? { label: t('nav.folders.outbox'), handler: () => router.push({ name: 'outbox' }) }
        : undefined;
      if (!result.undo_until) announceAfterClose('info', status.value.text, toOutbox);
      emit('sent');
      await leaveAfterSend(result, { name: 'inbox' });
    }
  } catch (err) {
    if (sendCommitted) {
      console.warn('post-send refresh failed', err);
    } else if (!recordDraftConflict(err)) {
      // The draft stays put and the window stays open: this is the one outcome
      // the user must not be able to mistake for progress.
      const raw = backendErrorLabel(err);
      const cause = outboxErrorLabel(raw) || t('errors.backendUnknown');
      const text = t('compose.status.sendFailed', { error: cause });
      // A command error arrives already translated; what Rust actually hit
      // travels in its `message` parameter and would be lost otherwise.
      const detail = backendErrorStringParam(err, 'message') ?? (cause === raw ? null : raw);
      status.value = { tone: 'error', text, raw: detail };
      // Outlives the composer — closing the window must not close the news.
      toast.error(text);
    }
  } finally {
    if (!sendCommitted) resumeDraftPersistence();
    sending.value = false;
  }
}

function openMailMerge() {
  if (moreSettingsRef.value) moreSettingsRef.value.open = false;
  showMergeSource.value = true;
}

function applyMergeSource(source: MailMergeSource) {
  mergeSource.value = source;
  showMergeSource.value = false;
  // Copies are addressed one by one; nothing typed into To/Cc/Bcc goes along.
  to.value = [];
  cc.value = [];
  bcc.value = [];
  scheduledFor.value = null;
  followUpAt.value = null;
  showCcBcc.value = false;
  mergeError.value = null;
}

function stopMailMerge() {
  mergeSource.value = null;
  showMergeReview.value = false;
}

function changeMergeList() {
  showMergeReview.value = false;
  showMergeSource.value = true;
}

/** Puts `{{Field}}` where the caret was: the subject, or the body. */
async function insertMergeField(field: string) {
  const token = mergeToken(field);
  if (mergeInsertTarget.value === 'subject' && subjectInputRef.value) {
    const input = subjectInputRef.value;
    const start = input.selectionStart ?? subject.value.length;
    const end = input.selectionEnd ?? start;
    subject.value = `${subject.value.slice(0, start)}${token}${subject.value.slice(end)}`;
    await nextTick();
    input.focus();
    input.setSelectionRange(start + token.length, start + token.length);
    return;
  }
  if (plainTextCompose.value && writingTextarea.value) {
    const area = writingTextarea.value;
    const start = area.selectionStart ?? writingText.value.length;
    const end = area.selectionEnd ?? start;
    writingText.value = `${writingText.value.slice(0, start)}${token}${writingText.value.slice(end)}`;
    bodyHtml.value = null;
    await nextTick();
    area.focus();
    area.setSelectionRange(start + token.length, start + token.length);
    return;
  }
  richEditorRef.value?.insertText(token);
}

/** What `create` appends as the signature, so the preview shows it too. */
const mergeSignature = computed(() => ({
  fromAddress: aliasEmail.value,
  signatureId: selectedSignatureId.value,
  signatureVariant: signatureVariant.value,
  signatureOverrideText: signatureOverrideText.value,
  signatureOverrideHtml: plainTextCompose.value ? null : signatureOverrideHtml.value,
}));

const mergeTemplate = computed(() => ({
  subject: subject.value.trim() || t('compose.noSubject'),
  body: body.value,
  body_html: plainTextCompose.value ? null : (bodyHtml.value ?? composerHtmlFromText(body.value)),
}));

/**
 * Starts the job once the user confirmed count and account. The job takes
 * the draft's place, so persistence pauses as it does for a send.
 */
async function startMailMerge(delaySeconds: number, count: number) {
  const minutes = mergeDurationMinutes(count, delaySeconds);
  const source = mergeSource.value;
  const account = activeAccount.value;
  if (!source || !account || mergeBusy.value) return;
  const confirmed = await confirm.ask({
    title: t('mailMerge.confirm.title', { count }, count),
    body: t('mailMerge.confirm.body', { address: fromAddress.value, account: account.displayName || account.email }),
    detail: `${t('mailMerge.review.duration', { minutes }, minutes)} ${t('mailMerge.confirm.detail')}`,
    confirmLabel: t('mailMerge.confirm.send'),
  });
  if (!confirmed) return;
  mergeBusy.value = true;
  mergeError.value = null;
  let committed = false;
  try {
    await pauseDraftPersistence();
    if (activeAccount.value?.id !== account.id) return;
    const job = await mailMergeStore.createJob({
      message: { ...sendPayload(account), to: [], cc: [], bcc: [], scheduledFor: null, followUpAt: null },
      sourceLabel: source.label,
      delaySeconds,
      list: source,
      requestId: mergeRequestId.value || crypto.randomUUID(),
    });
    committed = true;
    finishDraftPersistence();
    localBackup.clear();
    editorClaim.release();
    showMergeReview.value = false;
    const text = t('mailMerge.started', { count: job.total }, job.total);
    if (props.embedded) {
      toast.info(text, { action: { label: t('mailMerge.viewProgress'), handler: () => router.push({ name: 'outbox' }) } });
    } else {
      status.value = { tone: 'info', text };
    }
    emit('sent');
    if (props.embedded) return;
    if (isPopout()) await closePopout();
    else await router.push({ name: 'outbox' });
  } catch (err) {
    if (!committed) mergeError.value = backendErrorLabel(err);
    else console.warn('post-merge navigation failed', err);
  } finally {
    if (!committed) resumeDraftPersistence();
    mergeBusy.value = false;
  }
}

// The palette asks whichever composer is open. A reply or forward is no
// mail merge: the conversation's quote would reach everyone on the list.
watch(() => props.mailMergeRequests, (next, previous) => {
  if (next <= (previous ?? 0)) return;
  if (contextThreadId.value || replyToMessageId.value || props.mode !== 'new') {
    status.value = { tone: 'warning', text: t('mailMerge.notForReplies') };
    return;
  }
  openMailMerge();
});

function formatScheduled(value: string | null): string {
  return value ? formatTimestamp(value) : '';
}

async function discardDraft(options: { close?: boolean } = {}) {
  if (discarding.value) return;
  discarding.value = true;
  try {
    await discardPersistedDraft({ resumeAutosave: options.close === false });
    localBackup.clear();
  } catch (err) {
    discarding.value = false;
    toast.error(t('drafts.deleteFailed', { error: backendErrorLabel(err) }));
    return;
  }
  if (options.close === false) {
    discarding.value = false;
    return;
  }
  if (props.embedded) emit('close');
  else if (isPopout()) await closePopout();
  else await router.push({ name: 'inbox' });
}

function currentDraftState(): ComposerDraftState {
  return {
    accountId: accountId.value,
    fromAddress: fromAddress.value,
    fromName: activeAccount.value ? (activeAccount.value.senderName ?? activeAccount.value.displayName) : null,
    threadId: contextThreadId.value,
    replyTo: replyTo.value,
    sendOptions: {
      reply_to_message_id: replyToMessageId.value,
      follow_up_at: followUpAt.value,
      smime_sign_with_cert_id: smimeSignCertId.value,
      smime_encrypt_to_recipients: smimeEncrypt.value,
      pgp_sign_with_key_id: pgpSignKeyId.value,
      pgp_encrypt_to_recipients: pgpEncrypt.value,
      priority: priority.value,
    },
    to: to.value,
    cc: cc.value,
    bcc: bcc.value,
    subject: subject.value,
    body: body.value,
    bodyHtml: plainTextCompose.value ? null : composerInlineAttachments.serializeInlineImages(bodyHtml.value ?? composerHtmlFromText(body.value)),
    plainText: plainTextCompose.value,
    scheduledFor: scheduledFor.value,
    signatureId: selectedSignatureId.value,
    signatureVariant: signatureVariant.value,
    signatureOverrideText: signatureOverrideText.value,
    signatureOverrideHtml: signatureOverrideHtml.value,
    attachments: attachments.value,
  };
}

/** Composer-owned chords; they run before the global handler and so keep Cmd+K off the palette. */
function onComposerKeydown(event: KeyboardEvent) {
  if (event.defaultPrevented || event.altKey || !(event.metaKey || event.ctrlKey)) return;
  const key = event.key.toLowerCase();
  if (key === 't' && event.shiftKey) {
    if (!supportsBackend) return;
    event.preventDefault();
    showTemplatePicker.value = true;
  } else if (key === 'k' && !event.shiftKey) {
    // The editor handles its own focus; from the other fields it is the body that gets the link.
    event.preventDefault();
    richEditorRef.value?.openLinkDialog();
  }
}

function onTemplateApply(rendered: {
  subject?: string | null;
  body_text: string;
  body_html?: string | null;
  cc?: string[];
  bcc?: string[];
  attachments_json?: string | null;
}) {
  if (rendered.subject) subject.value = rendered.subject;
  body.value = rendered.body_text;
  bodyHtml.value = rendered.body_html ?? bodyHtml.value;
  cc.value = mergeRecipients(cc.value, rendered.cc ?? []);
  bcc.value = mergeRecipients(bcc.value, rendered.bcc ?? []);
  if ((rendered.cc?.length ?? 0) > 0 || (rendered.bcc?.length ?? 0) > 0) {
    showCcBcc.value = true;
  }
  if (rendered.attachments_json) {
    try {
      const parsed = JSON.parse(rendered.attachments_json) as BackendOutgoingAttachment[];
      attachments.value = [...attachments.value, ...parsed];
    } catch {
      // Ignore malformed legacy snippet attachment payloads.
    }
  }
  showTemplatePicker.value = false;
}

/** Put the availability text where the caret is, in either editor. */
function onAvailabilityInsert(content: { text: string; html: string }) {
  showAvailability.value = false;
  if (!plainTextCompose.value) {
    // An editor that is gone (closed mid-dialog) must not swallow the text silently.
    if (!richEditorRef.value?.insertHtml?.(content.html)) toast.error(t('availability.insert.insertFailed'));
    return;
  }
  const area = writingTextarea.value;
  const value = writingText.value;
  const from = area?.selectionStart ?? value.length;
  const to = area?.selectionEnd ?? from;
  const before = value.slice(0, from);
  const after = value.slice(to);
  const lead = before && !before.endsWith('\n') ? '\n' : '';
  const trail = after && !after.startsWith('\n') ? '\n' : '';
  writingText.value = `${before}${lead}${content.text}${trail}${after}`;
  bodyHtml.value = null;
  const caret = before.length + lead.length + content.text.length;
  void nextTick(() => {
    area?.focus();
    area?.setSelectionRange(caret, caret);
  });
}

function onSendLaterChosen(value: string | null) {
  scheduledFor.value = value;
  showSendLater.value = false;
}

/** Marks the ••• button when anything in the panel deviates from defaults. */
const advancedActive = computed(
  () =>
    Boolean(followUpAt.value)
    || priority.value !== 'normal'
    || plainTextCompose.value !== settings.composePlainText
    || cryptoMethod.value !== 'none',
);

/** The phone's signature has no header; its switcher opens from the ⋯ menu. */
const signatureName = computed(() =>
  availableSignatures.value.find((signature) => signature.id === selectedSignatureId.value)?.name
    ?? t('compose.signature.none'),
);

function openAvailabilityFromPanel() {
  if (moreSettingsRef.value) moreSettingsRef.value.open = false;
  showAvailability.value = true;
}

function openSignatureMenu() {
  if (moreSettingsRef.value) moreSettingsRef.value.open = false;
  signatureRef.value?.openMenu();
}

const priorityOptions = computed(() => [
  { value: 'high', label: t('compose.priority.high') },
  { value: 'normal', label: t('compose.priority.normal') },
  { value: 'low', label: t('compose.priority.low') },
]);

defineExpose({
  persistDraft: persistLatestDraft,
  discardDraft,
  hasMeaningfulContent,
  shouldConfirmClose,
  closeWithoutSaving,
  draftConflict,
  confirmLeaveAfterConflict,
  currentDraftId: () => draftId.value,
  hasSavedDraft: () => draftRevision.value !== null,
  canSend,
  sending,
});
</script>

<template>
  <section
    ref="composeRef"
    :class="['compose', { 'compose--embedded': props.embedded, 'compose--phone': isPhone }]"
    @dragenter.capture="onComposerDragEnter"
    @dragover.capture="onComposerDragOver"
    @dragleave.capture="onComposerDragLeave"
    @drop.capture="onComposerDrop"
    @keydown="onComposerKeydown"
  >
    <div v-if="threadEmlDrop.dropActive.value" class="compose-eml-drop" aria-hidden="true">
      <span>{{ $t('compose.emlDrop.hint') }}</span>
    </div>
    <div v-else-if="recipientDrop.overBody.value" class="compose-recipient-drop" aria-hidden="true">
      {{ $t('composeDrop.addToTo') }}
    </div>
    <!-- The header carries the title alone. Template and Save live in the
         footer beside Send, Discard in the options panel. -->
    <header v-if="!props.embedded" class="compose-header">
      <h2>{{ addressingFolded ? subject || defaultComposerTitle() : defaultComposerTitle() }}</h2>
    </header>

    <div v-if="popoutUndo || popoutNotice" class="compose-after-send">
      <AppBanner
        v-if="popoutUndo"
        tone="info"
        :title="$t('compose.afterSend.sendingIn', { seconds: undoSecondsLeft }, undoSecondsLeft)"
        :detail="$t('compose.afterSend.undoHint')"
      >
        <template #actions>
          <AppButton size="sm" variant="primary" :disabled="undoing" @click="undoFromPopout">{{ $t('app.mail.undo') }}</AppButton>
          <AppButton size="sm" variant="ghost" :disabled="undoing" @click="closePopout">{{ $t('common.close') }}</AppButton>
        </template>
      </AppBanner>
      <AppBanner v-else tone="warning" :title="popoutNotice ?? ''">
        <template #actions>
          <AppButton size="sm" variant="soft" @click="closePopout">{{ $t('common.close') }}</AppButton>
        </template>
      </AppBanner>
    </div>

    <template v-else>
    <div v-if="saveError || failedSetupParts.length > 0 || backupOffer || missingBackupSenderNotice" class="compose-notices">
      <AppBanner
        v-if="missingBackupSenderNotice"
        tone="warning"
        :title="missingBackupSenderNotice"
        :detail="$t('compose.backup.chooseSender')"
      />
      <AppBanner
        v-if="saveError"
        tone="danger"
        :title="saveError.kind === 'conflict' ? $t('compose.unsaved.conflictTitle') : $t('compose.unsaved.title')"
        :detail="saveError.message"
      >
        <template #actions>
          <template v-if="saveError.kind === 'conflict'">
            <AppButton size="sm" variant="soft" :disabled="retryingSave" @click="saveConflictAsNewDraft">{{ $t('compose.unsaved.saveAsNew') }}</AppButton>
            <AppButton size="sm" variant="ghost" :disabled="retryingSave" @click="leaveComposer">{{ $t('compose.unsaved.discardMine') }}</AppButton>
          </template>
          <AppButton v-else size="sm" variant="soft" :disabled="retryingSave" @click="retrySave">{{ $t('common.retry') }}</AppButton>
        </template>
      </AppBanner>
      <AppBanner
        v-if="failedSetupParts.length > 0"
        tone="warning"
        :title="$t('compose.setup.failed')"
        :detail="setupErrorDetail"
      >
        <template #actions>
          <AppButton size="sm" variant="soft" :disabled="retryingSetup" @click="retrySetup">{{ $t('common.retry') }}</AppButton>
        </template>
      </AppBanner>
      <AppBanner
        v-if="backupOffer"
        tone="info"
        :title="backupOfferTitle"
        :detail="$t('compose.backup.detail')"
      >
        <template #actions>
          <AppButton size="sm" variant="primary" @click="restoreBackup">{{ $t('compose.backup.restore') }}</AppButton>
          <AppButton size="sm" variant="ghost" @click="dismissBackup">{{ $t('common.discard') }}</AppButton>
        </template>
      </AppBanner>
    </div>

    <!-- On the phone the fields and the body scroll as one column; on the
         desktop this wrapper is display: contents and changes nothing. -->
    <div ref="scrollRef" class="compose-scroll" data-testid="compose-scroll">
    <AppButton
      v-if="addressingFolded"
      variant="ghost"
      class="compose-addressing"
      :title="$t('compose.recipients.editAddressing')"
      data-testid="compose-addressing"
      @click="openAddressing"
    >
      <span class="compose-addressing__label">{{ $t('common.to') }}:</span>
      <span class="compose-addressing__names">{{ recipientSummary(to) }}</span>
      <template v-if="cc.length > 0">
        <span class="compose-addressing__label">{{ $t('common.cc') }}:</span>
        <span class="compose-addressing__names">{{ recipientSummary(cc) }}</span>
      </template>
    </AppButton>

    <MailMergeBar
      v-if="mergeSource"
      :source="mergeSource"
      :disabled="sending || mergeBusy"
      @insert="insertMergeField"
      @change="showMergeSource = true"
      @stop="stopMailMerge"
    />
    <div v-else-if="!addressingFolded" class="row recipient-row">
      <label class="label" :for="toFieldId">{{ $t('common.to') }}</label>
      <RecipientChips
        ref="toFieldRef"
        v-model="to"
        :input-id="toFieldId"
        :label="$t('common.to')"
        :placeholder="$t('compose.recipients.toPlaceholder')"
        field="to"
        :composer-id="composerDragId"
        :drop-ready="recipientDrop.dragActive.value"
        :drop-fallback="recipientDrop.overBody.value"
        class="field"
        @submit="send"
        @move-from="removeRecipients"
      />
      <AppButton v-if="!isPhone" size="sm" variant="ghost" class="cc-link"
        :aria-expanded="showCcBcc"
        :title="showCcBcc ? $t('compose.recipients.collapseCcBcc') : $t('compose.recipients.showCcBcc')"
        @click="showCcBcc = !showCcBcc"
      >
        {{ $t('compose.recipients.ccBcc') }}
        <AppIcon :icon="ChevronDown" :class="{ 'cc-link-icon--open': showCcBcc }" />
      </AppButton>
    </div>

    <AppButton
      v-if="phoneFoldClosed"
      variant="ghost"
      class="compose-fold-summary"
      :aria-expanded="false"
      data-testid="compose-fold-summary"
      @click="openPhoneFold"
    >
      <!-- One line, so the name reads "Cc/Bcc, From: address". -->
      <span class="label">{{ mergeSource ? $t('common.from') : $t('compose.recipients.ccBccFrom') }}</span> <span class="compose-fold-from">{{ fromAddress }}</span>
      <!-- Says the row opens; as bare text it read like a caption. -->
      <AppIcon :icon="ChevronDown" class="compose-fold-chevron" />
    </AppButton>

    <div
      v-if="isPhone || (showCcBcc && !addressingFolded)"
      ref="phoneFoldRef"
      :class="['compose-fold', { 'compose-fold--closed': phoneFoldClosed }]"
      :inert="phoneFoldClosed || undefined"
      data-testid="compose-fold"
    >
      <div v-if="!mergeSource" class="row">
        <label class="label" :for="ccFieldId">{{ $t('common.cc') }}</label>
        <RecipientChips
          ref="ccFieldRef"
          v-model="cc"
          :input-id="ccFieldId"
          :label="$t('common.cc')"
          :placeholder="$t('compose.recipients.ccPlaceholder')"
          field="cc"
          :composer-id="composerDragId"
          :drop-ready="recipientDrop.dragActive.value"
          class="field"
          @submit="send"
          @move-from="removeRecipients"
        />
      </div>
      <div v-if="!mergeSource" class="row">
        <label class="label" :for="bccFieldId">{{ $t('common.bcc') }}</label>
        <RecipientChips
          v-model="bcc"
          :input-id="bccFieldId"
          :label="$t('common.bcc')"
          :placeholder="$t('compose.recipients.bccPlaceholder')"
          field="bcc"
          :composer-id="composerDragId"
          :drop-ready="recipientDrop.dragActive.value"
          class="field"
          @submit="send"
          @move-from="removeRecipients"
        />
      </div>
      <div v-if="isPhone" class="row sender-row">
        <label class="label" :for="senderFieldId">{{ $t('common.from') }}</label>
        <ComposerSenderField
          :id="senderFieldId"
          :choices="identityChoices"
          :value="currentIdentityKey"
          :needs-selection="missingBackupSender !== null"
          :disabled="sending"
          @change="onIdentitySelected"
        />
      </div>
    </div>

    <div v-if="!addressingFolded" class="row subject-row">
      <label class="label" :for="subjectFieldId">{{ $t('common.subject') }}</label>
      <input
        :id="subjectFieldId"
        ref="subjectInputRef"
        v-model="subject"
        class="compose-subject"
        :aria-label="$t('common.subject')"
        @focus="mergeInsertTarget = 'subject'"
        :placeholder="$t('compose.subject.placeholder')"
        @keydown.meta.enter.prevent="send"
        @keydown.ctrl.enter.prevent="send"
      />
    </div>

    <!-- Under the subject, where they are in view as the composer opens: at
         the end of the column they sat below the quoted history, out of sight
         of the text they belong to. -->
    <AttachmentDropZone
      ref="attachmentZoneRef"
      v-model="attachments"
      inline-enabled
      :show-empty-state="false"
      class="compose-attachments"
      @insert-inline="composerInlineAttachments.onAttachmentInsertedInline"
      @remove-inline="composerInlineAttachments.onInlineAttachmentRemoved"
      @move-to-attachment="composerInlineAttachments.onInlineAttachmentRemoved"
    />

    <div class="body" :class="{ 'body--with-history': plainTextCompose ? historyText : historyHtml }" @click="focusComposeBody" @focusin="mergeInsertTarget = 'body'">
      <textarea
        v-if="plainTextCompose"
        ref="writingTextarea"
        v-model="writingText"
        class="plain-editor"
        :disabled="sending"
        :placeholder="$t('compose.editor.placeholder')"
        :aria-label="$t('compose.body.plainAriaLabel')"
        spellcheck="true"
        @input="bodyHtml = null"
        @keydown.meta.enter.prevent="send"
        @keydown.ctrl.enter.prevent="send"
      />
      <RichTextEditor
        v-else
        ref="richEditorRef"
        v-model="writingText"
        :html="writingHtml"
        :disabled="sending"
        :autofocus="props.embedded && !startsInRecipients"
        :focus-position="!props.initialDraftId && (props.mode === 'reply' || props.mode === 'reply-all' || props.mode === 'forward') ? 'start' : 'end'"
        :min-height="historyHtml && !isPhone ? 'calc(1em * var(--leading-editable))' : 'calc(3em * var(--leading-editable))'"
        :placeholder="$t('compose.editor.placeholder')"
        @update:html="(v) => (writingHtml = v)"
        @inline-image-added="composerInlineAttachments.onInlineImageAdded"
        @image-to-attachment="composerInlineAttachments.onImageToAttachment"
        @paste-files="composerInlineAttachments.addPastedFiles"
        @submit="send"
      />
      <ComposerSignature
        v-if="supportsBackend && availableSignatures.length > 0"
        ref="signatureRef"
        :inline="isPhone"
        :signatures="availableSignatures"
        :selected-id="selectedSignatureId"
        :variant="signatureVariant"
        :loading="signaturePreviewLoading"
        :display-html="signatureDisplayHtml"
        :display-text="signatureDisplayText"
        :override-active="signatureOverrideActive"
        :plain-text="plainTextCompose"
        :disabled="sending"
        @select="onSignatureSelect"
        @variant-change="onSignatureVariantChange"
        @edit="onSignatureEdit"
        @reset="clearSignatureOverride"
      />
      <div v-if="plainTextCompose ? historyText : historyHtml" class="quoted-history" data-composer-history>
        <!-- The note heads the quote it is about, under the signature, instead
             of sitting above the subject line, far from what it removes. -->
        <div v-if="hasQuotedHistory" class="history-control" @click.stop>
          <!-- A reply's quote is reference, not text being written: it waits
               behind one control, still sent, until it is wanted. -->
          <AppButton
            variant="soft"
            size="sm"
            class="history-toggle"
            :title="historyFolded ? $t('compose.context.showQuoted') : $t('compose.context.hideQuoted')"
            :aria-expanded="!historyFolded"
            data-testid="compose-history-toggle"
            @click="historyFolded = !historyFolded"
          >
            <AppIcon :icon="Ellipsis" />
          </AppButton>
          <template v-if="!historyFolded">
            <span>{{ $t('compose.context.included') }}</span>
            <!-- Named, not a bare ×: it drops the whole quote, and a lone glyph
                 beside a sentence read as closing the note. -->
            <AppButton variant="ghost" size="sm" :title="$t('compose.context.remove')" :disabled="sending" @click="removeQuotedHistory">
              <template #icon><AppIcon :icon="X" size="sm" /></template>
              {{ $t('common.remove') }}
            </AppButton>
          </template>
        </div>
        <div v-show="!historyFolded" class="history-body">
        <textarea
          v-if="plainTextCompose"
          ref="historyTextarea"
          v-model="historyText"
          class="plain-editor"
          :disabled="sending"
          :aria-label="$t('compose.context.included')"
          spellcheck="true"
          @input="bodyHtml = null"
          @keydown.meta.enter.prevent="send"
          @keydown.ctrl.enter.prevent="send"
        />
        <RichTextEditor
          v-else
          ref="historyEditorRef"
          v-model="historyText"
          :html="historyHtml"
          :disabled="sending"
          :aria-label="$t('compose.context.included')"
          min-height="0"
          @update:html="(v) => (historyHtml = v)"
          @inline-image-added="composerInlineAttachments.onInlineImageAdded"
          @image-to-attachment="composerInlineAttachments.onImageToAttachment"
          @paste-files="composerInlineAttachments.addPastedFiles"
          @submit="send"
        />
        </div>
      </div>
      <ComposerThreadContext v-if="contextThreadId && !quoteHoldsWholeThread" :thread-id="contextThreadId" />
    </div>

    </div>

    <footer
      ref="footerRef"
      class="footer"
      :style="optionsSpace ? {
        '--compose-options-height': optionsSpace.height + 'px',
        '--compose-options-width': optionsSpace.width + 'px',
      } : undefined"
    >
      <p v-if="offline && !status" class="status status--warning" role="status">{{ $t('compose.status.offline') }}</p>
      <div v-if="status" class="status-block">
        <p
          class="status"
          :class="`status--${status.tone}`"
          :role="status.tone === 'error' ? 'alert' : 'status'"
        >{{ status.text }}</p>
        <details v-if="status.raw" class="status-details">
          <summary>{{ $t('compose.status.technical') }}</summary>
          <pre>{{ status.raw }}</pre>
        </details>
      </div>
      <p v-if="scheduledFor" class="schedule-info">
        {{ $t('compose.schedule.scheduled', { time: formatScheduled(scheduledFor) }) }}
        <AppButton size="sm" variant="ghost" @click="scheduledFor = null"><template #icon><AppIcon :icon="X" /></template>{{ $t('compose.schedule.remove') }}</AppButton>
        <br>
        {{ $t('compose.schedule.keepRunning') }}
      </p>
      <p v-if="followUpAt" class="schedule-info">
        {{ $t('compose.schedule.followUp', { time: formatScheduled(followUpAt) }) }}
        <AppButton size="sm" variant="ghost" @click="followUpAt = null"><template #icon><AppIcon :icon="X" /></template>{{ $t('compose.schedule.remove') }}</AppButton>
      </p>
      <div class="footer-actions">
        <!-- The attachment label folds away when the composer is narrow. -->
        <AppButton variant="ghost" class="tool-button" :title="attachTitle" :aria-label="attachTitle" @click="attachmentZoneRef?.openPicker()">
          <template #icon><AppIcon :icon="Paperclip" size="lg" /></template>
          <span class="tool-label">{{ $t('compose.toolbar.attachShort') }}</span>
          <span v-if="attachments.length > 0" class="tool-count" aria-hidden="true">{{ attachments.length }}</span>
        </AppButton>
        <IconButton size="lg" v-if="supportsBackend" :title="$t('compose.toolbar.template')" :aria-label="$t('compose.toolbar.template')" @click="showTemplatePicker = true">
          <AppIcon :icon="FileText" size="lg" />
        </IconButton>
        <IconButton size="lg" v-if="supportsBackend && !isPhone" :title="$t('availability.insert.button')" :aria-label="$t('availability.insert.button')" :disabled="sending" data-testid="compose-insert-availability" @click="showAvailability = true">
          <AppIcon :icon="CalendarCheck" size="lg" />
        </IconButton>
        <details ref="moreSettingsRef" class="more-settings" @toggle="measureOptionsSpace">
          <summary class="more-summary" :title="$t('compose.toolbar.more')" :aria-label="$t('compose.toolbar.more')">
            <AppIcon :icon="Ellipsis" size="lg" /><span v-if="advancedActive" class="tool-dot" aria-hidden="true" />
          </summary>
          <div class="advanced-panel">
            <div v-if="isPhone && supportsBackend && availableSignatures.length > 0" class="panel-row">
              <span class="panel-label">{{ $t('compose.signature.title') }}</span>
              <AppButton
                variant="ghost"
                class="panel-signature"
                aria-haspopup="menu"
                :disabled="sending"
                :title="$t('compose.signature.switch')"
                data-testid="compose-signature-choice"
                @click="openSignatureMenu"
              >
                <span class="panel-signature-name">{{ signatureName }}</span>
                <AppIcon :icon="ChevronDown" size="sm" />
              </AppButton>
            </div>
            <!-- A phone gets the words, not just an icon in the dock. -->
            <div v-if="isPhone && supportsBackend" class="panel-row">
              <AppButton
                variant="ghost"
                class="panel-signature"
                :disabled="sending"
                data-testid="compose-insert-availability-panel"
                @click="openAvailabilityFromPanel"
              >
                <template #icon><AppIcon :icon="CalendarCheck" /></template>
                {{ $t('availability.insert.button') }}
              </AppButton>
            </div>
            <div class="panel-row">
              <span class="panel-label">{{ $t('compose.options.priority') }}</span>
              <SegmentedControl
                :options="priorityOptions"
                :model-value="priority"
                :aria-label="$t('compose.options.priorityAriaLabel')"
                @update:model-value="priority = $event as 'high' | 'normal' | 'low'"
              />
            </div>
            <div class="panel-row">
              <span class="panel-label">{{ $t('compose.options.format') }}</span>
              <label class="panel-check">
                <input v-model="plainTextCompose" type="checkbox" />
                {{ $t('compose.options.plainText') }}
              </label>
            </div>
            <div class="panel-row">
              <span class="panel-label">{{ $t('compose.options.followUp') }}</span>
              <div class="panel-field">
                <input
                  v-model.lazy="followUpLocal"
                  class="follow-input"
                  type="datetime-local" step="60"
                  :aria-label="$t('compose.options.followUpAriaLabel')"
                />
                <small class="panel-note">{{ $t('compose.options.followUpNote') }}</small>
              </div>
            </div>
            <div class="panel-sep" role="separator" />
            <div class="panel-row">
              <span class="panel-label">{{ $t('compose.options.security') }}</span>
              <SegmentedControl
                :options="cryptoOptions"
                :model-value="cryptoMethod"
                :aria-label="$t('compose.options.securityAriaLabel')"
                @update:model-value="cryptoMethod = $event as ComposerCryptoMethod"
              />
            </div>
            <div v-if="cryptoMethod !== 'none'" class="panel-row">
              <span class="panel-label" aria-hidden="true" />
              <div class="panel-field">
                <label class="panel-check">
                  <input v-model="cryptoSign" type="checkbox" :disabled="!canSignSelected" />
                  {{ $t('compose.crypto.sign') }}
                </label>
                <label class="panel-check">
                  <input v-model="cryptoEncrypt" type="checkbox" :disabled="!canEncryptSelected" />
                  {{ $t('compose.crypto.encrypt') }}
                </label>
                <small v-if="cryptoHint" class="panel-note">{{ cryptoHint }}</small>
              </div>
            </div>
            <template v-if="supportsBackend && !contextThreadId && !mergeSource">
              <div class="panel-sep" role="separator" />
              <AppButton size="sm" variant="ghost" class="panel-merge" :disabled="sending" data-testid="compose-mail-merge" @click="openMailMerge">
                <template #icon><AppIcon :icon="Mails" /></template>
                {{ $t('mailMerge.menuItem') }}
              </AppButton>
            </template>
            <template v-if="draftId">
              <div class="panel-sep" role="separator" />
              <AppButton size="sm" variant="danger"
                :disabled="sending || discarding"
                @click="discardDraft()"
              >
                <template #icon><AppIcon :icon="Trash2" /></template>
                {{ $t('compose.discardDraft') }}
              </AppButton>
            </template>
          </div>
        </details>
        <span class="footer-spacer" />
        <!-- From sits with Send: it is the last thing checked before sending,
             and a row of its own above To cost the answer a line. -->
        <ComposerSenderField
          v-if="!isPhone"
          :id="senderFieldId"
          class="footer-sender"
          :choices="identityChoices"
          :value="currentIdentityKey"
          :needs-selection="missingBackupSender !== null"
          :disabled="sending"
          @change="onIdentitySelected"
        />
        <AppButton
          v-if="!props.embedded && supportsBackend"
          variant="ghost"
          :disabled="sending || discarding"
          @click="persistDraft({})"
        >
          <template #icon><AppIcon :icon="Save" /></template>
          {{ $t('common.save') }}
        </AppButton>
        <!-- A disabled button gets no hover of its own; the wrapper carries the tooltip. -->
        <span v-if="mergeSource" class="send-wrap" :title="sendBlockedHint ?? undefined">
          <AppButton
            variant="primary"
            :disabled="!canSend || mergeBusy"
            :shortcut="canSend ? sendShortcut : null"
            data-testid="compose-merge-review"
            @click="send"
          >
            <template #icon><AppIcon :icon="Send" /></template>
            {{ $t('mailMerge.reviewAndSend') }}
          </AppButton>
        </span>
        <span v-else class="send-wrap" :title="sendBlockedHint ?? undefined" data-testid="compose-send-wrap">
          <SplitButton
            :secondary-label="$t('compose.sendLater.title')"
            :expanded="showSendLater"
            popup="menu"
            :title="sendBlockedHint ?? (sending ? $t('compose.sending') : scheduledFor ? $t('compose.schedule.submit') : $t('compose.send'))"
            :shortcut="canSend ? sendShortcut : null"
            :disabled="!canSend"
            :secondary-disabled="!canSend && sendBlocker?.reason !== 'invalidSchedule'"
            :description-id="sendBlockedHint ? sendHintId : undefined"
            @click="send"
            @open="openSendLater"
          >
            <template #icon>
              <AppIcon v-if="scheduledFor" :icon="CalendarClock" />
              <AppIcon v-else :icon="Send" />
            </template>
            {{
              sending
                ? $t('compose.sending')
                : scheduledFor
                ? $t('compose.schedule.submit')
                : $t('compose.send')
            }}
          </SplitButton>
          <span v-if="sendBlockedHint" :id="sendHintId" class="sr-only">{{ sendBlockedHint }}</span>
        </span>
      </div>
    </footer>

    </template>

    <MailMergeSourceDialog
      v-if="showMergeSource"
      :current="mergeSource"
      @apply="applyMergeSource"
      @close="showMergeSource = false"
    />
    <MailMergeReviewDialog
      v-if="showMergeReview && mergeSource && activeAccount"
      :source="mergeSource"
      :template="mergeTemplate"
      :signature="mergeSignature"
      :account-id="activeAccount.id"
      :from-address="fromAddress"
      :encrypt="pgpEncrypt || smimeEncrypt"
      :busy="mergeBusy"
      :error="mergeError"
      @start="startMailMerge"
      @change-list="changeMergeList"
      @close="showMergeReview = false"
    />
    <TemplatePicker
      v-if="showTemplatePicker"
      @apply="onTemplateApply"
      @close="showTemplatePicker = false"
    />
    <InsertAvailabilityDialog
      v-if="showAvailability"
      @insert="onAvailabilityInsert"
      @close="showAvailability = false"
    />
    <SendLaterMenu
      v-if="sendLaterAnchor"
      :open="showSendLater"
      :anchor="sendLaterAnchor"
      :value="scheduledFor"
      @select="onSendLaterChosen"
      @close="showSendLater = false"
    />
  </section>
</template>

<style scoped>
.history-control {
  display: flex;
  flex: none;
  align-items: center;
  gap: var(--space-xs);
  margin-bottom: var(--space-xs);
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
}

.compose .history-toggle {
  height: 20px;
  min-height: 20px;
  padding-inline: var(--space-sm);
  border-radius: var(--radius-full);
  color: var(--text-secondary);
}

.plain-editor {
  width: 100%;
  flex: 1 1 auto;
  min-height: 120px;
  padding: 2px 0;
  resize: none;
  border: 0;
  background: transparent;
  color: var(--text-primary);
  font-family: var(--font-mono, ui-monospace, monospace);
  font-size: var(--font-size-md);
  line-height: var(--leading-editable);
}

/* The plain-text editor fills the body, which is its frame. On the phone the
   subject's row draws where typing goes — accent rule and label, as for To —
   so a ring on the field itself stacked a square box on that rule. */
.plain-editor,
.compose--phone .compose-subject {
  outline: none;
}

.plain-editor::placeholder {
  opacity: 1;
  color: var(--text-secondary);
}

.compose {
  position: relative;
  display: grid;
  gap: 12px;
  padding: 24px;
  height: 100%;
  overflow: auto;
  align-content: start;
  background: var(--bg-base);
}

.compose-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-lg);
  /* With the page's 16px padding the title's line box starts 24px down. The
     header exists only on the page, so the embedded composer keeps its edge. */
  padding-block: var(--space-sm) var(--space-lg);
  border-bottom: 1px solid var(--border-color-muted);
}

h2 {
  margin: 0;
  font-size: var(--font-size-2xl);
  font-weight: var(--weight-bold);
  color: var(--text-primary);
}

.row {
  display: grid;
  grid-template-columns: 80px 1fr;
  gap: 12px;
  align-items: center;
}

.label {
  font-size: var(--font-size-xs);
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--text-secondary);
}

.field {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
  flex: 1;
}

input,
select,
textarea {
  width: 100%;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-surface);
  padding: 9px 12px;
  font-size: var(--font-size-md);
  color: var(--text-primary);
  font-family: inherit;
}

input:focus,
select:focus,
textarea:focus {
  border-color: var(--accent-primary);
}

.body textarea {
  min-height: 320px;
  resize: vertical;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, monospace);
  line-height: var(--leading-editable);
}

.footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 12px;
  padding-top: 12px;
  border-top: 1px solid var(--border-color-muted);
}

.status-block {
  display: flex;
  min-width: 0;
  flex-direction: column;
  gap: var(--space-2xs);
}

.status {
  margin: 0;
  font-size: var(--font-size-sm);
  color: var(--text-secondary);
}

/* Info and success keep the neutral line — a closing window is the success
   signal. Only the two outcomes the user has to act on carry a colour, and
   they use the soft accents: saturated body text vibrates on a grey pane. */
.status--warning {
  color: var(--accent-amber-soft);
}

.status--error {
  color: var(--accent-red-soft);
  font-weight: var(--weight-semibold);
}

.status-details {
  font-size: var(--font-size-xs);
  color: var(--text-tertiary);
}

.status-details summary {
  cursor: pointer;
}

.status-details pre {
  margin: var(--space-2xs) 0 0;
  padding: var(--space-sm);
  border-radius: var(--radius-sm);
  background: var(--bg-raised);
  font-family: var(--font-mono);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.schedule-info {
  margin: 0;
  font-size: var(--font-size-sm);
  color: var(--text-accent);
}

.footer-actions {
  display: flex;
  gap: 8px;
  margin-left: auto;
  flex-wrap: wrap;
  justify-content: flex-end;
}


/* Banners sit in the composer's flow, inset like the fields below them. */
.compose-notices,
.compose-after-send {
  flex: none;
  display: grid;
  /* An auto track grows to the banner's longest line and pushes its actions
     past the composer's edge, out of reach. */
  grid-template-columns: minmax(0, 1fr);
  gap: var(--space-xs);
  margin-bottom: var(--space-sm);
}

.compose-notices :deep(.banner),
.compose-after-send :deep(.banner) {
  border: var(--border-muted);
  border-radius: var(--radius-sm);
}

/* The detail says what is at stake; cut off with an ellipsis it says nothing. */
.compose-notices :deep(.banner__detail) {
  white-space: normal;
}

/* Too narrow for copy and actions side by side, the actions take a row of
   their own instead of squeezing the title to a word or two per line. */
.compose-notices :deep(.banner) {
  flex-wrap: wrap;
}

.compose-notices :deep(.banner__copy) {
  flex: 1 1 22rem;
}

.compose-notices :deep(.banner__actions) {
  flex-wrap: wrap;
  justify-content: flex-end;
  margin-left: auto;
}

/* Composer window layout */
.compose {
  /* Field labels sit in a column of their own. The body does not: indenting
     the answer to line up with field values left a blank strip beside it. */
  --compose-label-w: 64px;
  display: flex;
  flex-direction: column;
  gap: 0;
  min-height: 0;
  width: 100%;
  max-width: calc(48rem + var(--space-xl) * 2);
  margin-inline: auto;
  padding: var(--space-lg) var(--space-xl) var(--space-3-5);
  overflow: hidden;
  background: transparent;
}

.compose--embedded {
  height: 100%;
}

/* A contact over the body: it goes to To, which lights up as well. A pill,
   not a cover, so the recipient fields stay visible as the other targets. */
.compose-recipient-drop {
  position: absolute;
  inset-inline: 0;
  bottom: var(--space-xl);
  z-index: 5;
  justify-self: center;
  width: max-content;
  max-width: calc(100% - 2 * var(--space-md));
  margin-inline: auto;
  padding: var(--space-xs) var(--space-md);
  border: 1px solid var(--accent-primary);
  border-radius: var(--radius-full);
  background: color-mix(in srgb, var(--accent-primary) 12%, var(--bg-surface));
  color: var(--text-accent);
  font-size: var(--font-size-sm);
  font-weight: 600;
  box-shadow: var(--shadow-lg);
  pointer-events: none;
}

/* Covers the composer while a thread from the list hovers it; events pass
   through so the drop still lands on the composer root. */
.compose-eml-drop {
  position: absolute;
  inset: var(--space-xs);
  z-index: 5;
  display: grid;
  place-items: center;
  border: 1px dashed var(--accent-primary);
  border-radius: var(--radius-md);
  background: color-mix(in srgb, var(--accent-primary) 8%, var(--bg-base));
  color: var(--text-accent);
  font-size: var(--font-size-sm);
  font-weight: 600;
  pointer-events: none;
}

.compose-subject {
  width: 100%;
  min-width: 0;
  min-height: 36px;
  padding: var(--space-sm) 0;
  border: 0;
  border-radius: 0;
  background: transparent;
  color: var(--text-primary);
  font-size: var(--font-size-lg);
  font-weight: var(--weight-semibold);
}

.compose-subject::placeholder { color: var(--text-tertiary); font-weight: var(--weight-regular); }
.compose-subject:focus { border-color: var(--border-color-muted); box-shadow: none; }
/* A long inherited subject ends in an ellipsis instead of being cut at the edge. */
.compose-subject:not(:focus) { text-overflow: ellipsis; }

.compose .row {
  flex: none;
  grid-template-columns: var(--compose-label-w) minmax(0, 1fr);
  min-height: 44px;
  gap: var(--space-sm);
  padding: var(--space-xs) 0;
  border-bottom: 1px solid var(--border-color);
}

/* The folded addressing of a reply: one line, the names in the accent, the
   whole line the way into the fields. */
.compose .compose-addressing {
  flex: none;
  justify-content: flex-start;
  gap: var(--space-xs);
  min-width: 0;
  max-width: 100%;
  margin-inline: calc(-1 * var(--space-xs));
  padding-inline: var(--space-xs);
  font-size: var(--font-size-sm);
  font-weight: var(--weight-regular);
}

.compose-addressing__label {
  flex: none;
  color: var(--text-secondary);
}

.compose-addressing__names {
  min-width: 0;
  overflow: hidden;
  color: var(--text-accent);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.compose-addressing__names + .compose-addressing__label {
  margin-inline-start: var(--space-sm);
}

/* From beside Send: quiet, and giving way before the tools do. */
.compose .footer-sender {
  flex: 0 1 auto;
  min-width: 0;
  max-width: 15rem;
  margin-inline-end: var(--space-xs);
}

.compose .footer-sender :deep(.sender-select) {
  min-height: 32px;
  padding-block: 0;
  color: var(--text-secondary);
  text-align: right;
  text-align-last: right;
}

/* Where typing goes: the focused field's rule and label take the accent. */
.compose .row:focus-within {
  border-bottom-color: var(--accent-primary);
}

.compose .row:focus-within .label {
  color: var(--text-accent);
}

.compose .recipient-row {
  grid-template-columns: var(--compose-label-w) minmax(0, 1fr) auto;
}

.compose .label {
  align-self: center;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
  font-weight: var(--weight-medium);
  letter-spacing: 0;
  text-transform: none;
}

.compose .cc-link {
  align-self: center;
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 5px 3px;
  color: var(--text-secondary);
}

.compose .cc-link:hover { color: var(--text-primary); }

.compose .cc-link svg { transition: transform var(--duration-normal) var(--ease-out); }
.compose .cc-link .cc-link-icon--open { transform: rotate(180deg); }

.compose :deep(.chips) {
  min-height: 31px;
  padding: 2px 0;
  border: 0;
  background: transparent;
}

.compose :deep(.chips:focus-within) { border-color: transparent; box-shadow: none; }
.compose :deep(.chip) { padding-block: 3px; }

/* The body has no scroller of its own: it grows with its text inside the
   column, which scrolls as a whole. A body box that scrolled inside a column
   that scrolled as well gave two scrollbars once a banner and attachments
   took the room. Whatever else claims the height, a few lines of the answer
   stay in view. */
.compose .body {
  flex: 1 0 auto;
  min-height: min(8.5rem, 30vh);
  display: flex;
  flex-direction: column;
  padding: var(--space-md) 0 var(--space-xl);
  cursor: text;
}

/* On the page, the writing area grows with the text and the action bar
   follows right under it, instead of waiting at the bottom of the window.
   The floating composer keeps filling its frame. */
.compose:not(.compose--embedded) .body {
  flex: 0 0 auto;
  min-height: min(18rem, 40vh);
}

/* The editor grows to fill leftover space but must not claim the full
   container height — signature block and thread history render below it
   and have to stay visible without scrolling. */
.compose .body :deep(.rt-editor) {
  flex: 1 0 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 0;
  padding: 0;
  border: 0;
  background: transparent;
}

/* Reserve three writing lines so the signature also fits at minimum height. */
.compose .body > .plain-editor {
  min-height: calc(3em * var(--leading-editable));
}

/* The signature follows the answer's last line, including in plain-text mode. */
.compose .body--with-history > :deep(.rt-editor),
.compose .body--with-history > .plain-editor {
  flex: none;
}

.compose .body--with-history .plain-editor {
  min-height: 0;
  resize: none;
}

.quoted-history {
  flex: none;
  margin-top: var(--space-lg);
}

.compose .body :deep(.content) {
  flex: 1;
  padding: 2px 0;
  cursor: text;
  font-size: var(--font-size-lg);
  line-height: var(--leading-editable);
}

/* The answer is what is being written; the history under it is reference.
   At the answer's size it took most of the body and buried a short draft. */
.compose .body .quoted-history :deep(.content) {
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
  line-height: var(--leading-editable);
}

/* Part of the column, not a box that scrolls on its own: the column already
   scrolls, and the count on Attach says they are there. */
.compose .compose-attachments {
  flex: none;
  margin: 0;
  padding: var(--space-xs) 0;
  border: 0;
  border-bottom: var(--border-muted);
  border-radius: 0;
  background: transparent;
}

.compose .compose-attachments.over {
  border-radius: var(--radius-sm);
  outline: 1px dashed var(--accent-primary);
}

.compose .compose-attachments :deep(.empty) {
  justify-content: center;
  min-height: 20px;
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
}

.compose .footer {
  flex: none;
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 5px;
  padding-top: var(--space-sm);
  border-top-color: var(--border-color);
}

.compose .footer-actions {
  container-type: inline-size;
  width: 100%;
  align-items: center;
  flex-wrap: nowrap;
  gap: var(--space-2xs);
  margin: 0;
}

/* Labelled tools sit flush with the icon-only ones beside them. */
.tool-button {
  position: relative;
  padding-inline: var(--space-2-5) var(--space-3-5);
}

/* How many files ride along, also once the tray has scrolled out of view.
   Neutral, not accent: Send is the one accented control in this bar. */
.tool-count {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  align-self: center;
  min-width: 20px;
  height: 20px;
  margin-left: var(--space-xs);
  padding-inline: 6px;
  border-radius: var(--radius-full);
  background: color-mix(in srgb, var(--text-primary) 12%, transparent);
  color: var(--text-primary);
  font-size: var(--font-size-xs);
  font-weight: var(--weight-semibold);
  line-height: 1;
  font-variant-numeric: tabular-nums;
  pointer-events: none;
}

@container (max-width: 34rem) {
  .tool-label { display: none; }
  .tool-button { width: 38px; padding: 0; }
  /* Without the label the count rides on the icon's corner. */
  .tool-count {
    position: absolute;
    top: 0;
    right: -2px;
    min-width: 16px;
    height: 16px;
    margin: 0;
    padding-inline: 4px;
    background: var(--bg-raised);
    box-shadow: 0 0 0 1px var(--border-color-muted);
    font-size: var(--font-size-3xs);
  }
  .tool-button :deep(.app-button__icon) { margin: 0; }
}

/* A fingertip, not a cursor: the footer's tools reach the 44pt target on
   touch, like the template button (IconButton) beside them already does. */
@media (pointer: coarse) {
  .tool-button { min-width: var(--touch-target); min-height: var(--touch-target); }
  .compose .more-summary { width: var(--touch-target); height: var(--touch-target); }
}

.more-summary {
  width: 38px;
  height: 38px;
  display: grid;
  flex: none;
  place-items: center;
  padding: 0;
  border: 0;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
}

.more-summary:hover { background: var(--bg-hover); color: var(--text-primary); }

.more-settings {
  position: relative;
  flex: none;
}

.more-settings > summary { list-style: none; letter-spacing: 1px; }
.more-settings > summary::-webkit-details-marker { display: none; }

.advanced-panel {
  position: absolute;
  left: 0;
  bottom: calc(100% + 10px);
  z-index: 40;
  width: min(380px, var(--compose-options-width, calc(100vw - 60px)));
  max-block-size: max(0px, calc(var(--compose-options-height, 50dvh) - 2 * var(--space-sm)));
  overflow-y: auto;
  overscroll-behavior: contain;
  display: grid;
  gap: 10px;
  padding: 14px;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-md);
  background: var(--bg-overlay);
  box-shadow: var(--shadow-lg);
}

.panel-row {
  display: grid;
  grid-template-columns: 84px minmax(0, 1fr);
  gap: 12px;
  align-items: center;
  min-height: 30px;
}

.panel-label {
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
  font-weight: var(--weight-semibold);
}

.panel-field {
  display: grid;
  gap: 7px;
  justify-items: start;
}

.panel-check {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  color: var(--text-primary);
  cursor: pointer;
  font-size: var(--font-size-sm);
}

.panel-check:has(input:disabled) {
  color: var(--text-tertiary);
  cursor: not-allowed;
}

.panel-check input {
  width: 14px;
  height: 14px;
  margin: 0;
  padding: 0;
  accent-color: var(--accent-primary);
}

.panel-note {
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
  line-height: 1.45;
}

.panel-merge {
  justify-self: start;
}

.panel-signature {
  justify-self: start;
  max-width: 100%;
  min-height: 44px;
  padding-inline: 0;
}

.panel-signature-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
}

.panel-sep {
  height: 1px;
  margin: 2px 0;
  background: var(--border-color-muted);
}

.follow-input {
  width: 200px;
  padding: 7px 9px;
  font-size: var(--font-size-sm);
}

.more-summary {
  position: relative;
}

.tool-dot {
  position: absolute;
  top: 5px;
  right: 5px;
  width: 6px;
  height: 6px;
  border-radius: var(--radius-full, 999px);
  background: var(--accent-primary);
}


.footer-spacer { flex: 1; }

.send-wrap { display: inline-flex; }

.send-wrap :deep(.split-button button:disabled) {
  opacity: 1;
  background: color-mix(in srgb, var(--accent-primary) 75%, var(--bg-raised));
  color: var(--text-on-accent);
}


.compose .status,
.compose .schedule-info { font-size: var(--font-size-xs); }

/* Fields, body and attachments share one column between the notices and the
   footer, which scrolls as a whole when they do not fit. Pinned fields over
   a body that scrolled on its own let a banner and a few attachments push
   Send and Attach out of the floating frame and squeeze the body to two
   lines. */
.compose-scroll {
  flex: 0 1 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow-x: hidden;
  overflow-y: auto;
  overscroll-behavior: contain;
  /* Room inside the clip for the fields' focus rings, given back outside. */
  padding-inline: var(--space-2xs);
  margin-inline: calc(-1 * var(--space-2xs));
}

.compose--embedded .compose-scroll {
  flex: 1 1 auto;
}

.compose-fold {
  display: contents;
}

/* Phone: fields and body scroll as one column between the navigation bar and
   the docked toolbar, so the text being written gets the whole height. */
.compose--phone .compose-scroll {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow-x: hidden;
  overflow-y: auto;
  overscroll-behavior: contain;
  /* Room inside the clip for the body's focus edge, given back outside. */
  padding-inline: var(--space-md);
  margin-inline: calc(-1 * var(--space-md));
}

.compose--phone .compose-fold {
  display: flex;
  flex: none;
  flex-direction: column;
}

/* Folded, not hidden: the Cc field has to take focus inside the tap. */
.compose--phone .compose-fold--closed {
  height: 0;
  overflow: hidden;
}

/* The ⋯ panel hangs from the toolbar's left edge, not from the ⋯ button,
   which would push it off the right edge of the screen. */
.compose--phone .footer {
  position: relative;
}

.compose--phone .more-settings {
  position: static;
}

.compose--phone .advanced-panel {
  bottom: calc(100% + var(--space-sm));
  width: min(380px, 100%);
}

.compose--phone .panel-field {
  min-width: 0;
}

.compose--phone .follow-input {
  width: min(200px, 100%);
  min-width: 0;
}

.compose--phone .recipient-row {
  grid-template-columns: var(--compose-label-w) minmax(0, 1fr);
}

/* The body is part of the column now: it grows with its text instead of
   scrolling in a box of its own, and fills what is left below a short one. */
.compose--phone .body {
  flex: 1 0 auto;
  overflow: visible;
  -webkit-mask-image: none;
  mask-image: none;
}

/* Where typing goes, as for the fields above: the body has no rule of its
   own, so a thin accent edge marks it while it holds the focus. */
.compose--phone .body {
  position: relative;
}

/* 2px wide, 8px clear of the text, 4px short of the body's ends. */
.compose--phone .body:focus-within::before {
  content: '';
  position: absolute;
  inset-block: var(--space-xs);
  left: calc(-1 * var(--space-2-5));
  width: 2px;
  border-radius: var(--radius-full);
  background: var(--accent-primary);
  pointer-events: none;
}

/* The signature follows the last written line, not the bottom of the screen;
   the empty space under it still focuses the editor (focusComposeBody). */
.compose--phone .body > :deep(.rt-editor),
.compose--phone .body > .plain-editor {
  flex: none;
}

.compose--phone .body > .plain-editor {
  min-height: calc(3em * var(--leading-editable));
}

.compose .compose-fold-summary {
  flex: none;
  display: grid;
  grid-template-columns: auto minmax(0, 1fr) auto;
  justify-content: start;
  align-items: center;
  gap: var(--space-xs);
  width: 100%;
  min-height: 44px;
  padding: var(--space-xs) 0;
  border-bottom: 1px solid var(--border-color);
  border-radius: 0;
  color: var(--text-secondary);
  font-weight: var(--weight-regular);
  text-align: left;
}

.compose .compose-fold-summary:hover {
  background: transparent;
}

.compose-fold-chevron {
  color: var(--text-tertiary);
}

.compose-fold-from {
  min-width: 0;
  overflow: hidden;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
  text-overflow: ellipsis;
  white-space: nowrap;
}

@media (max-width: 620px) {
  .compose { padding: var(--space-3-5) var(--space-3-5) var(--space-2-5); }
  /* The recipient suggestions span the whole row, label column included, so
     the row below is covered whole instead of cut off mid-word. */
  .compose .row:has(:deep(.chips-wrap)) { position: relative; }
  .compose .row :deep(.chips-wrap) { position: static; }
  /* As in iOS Mail, the suggestions own the column below the To row: the
     fields under them are covered whole, not left peeking out beneath. */
  .compose .row :deep(.suggestions) {
    box-shadow: 0 0 0 100vmax var(--bg-surface);
    clip-path: inset(0 -100vmax -100vmax -100vmax);
    /* A list in the column, not a card on it: with the column covered, its
       frame and the chosen row's outline drew two boxes around one name. */
    padding-inline: 0;
    border-color: transparent;
  }
  .compose .row :deep(.suggestions button.active) { box-shadow: none; }
  /* A phone has no width to spare for an empty label column. */
  .compose .body { padding-left: 0; }
  .compose .compose-attachments { margin-left: 0; }
  .compose .compose-attachments :deep(.empty) > span { display: none; }
  .composer-header { display: none; }
}
</style>
