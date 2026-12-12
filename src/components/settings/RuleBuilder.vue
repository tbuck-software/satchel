<script setup lang="ts">
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { ArrowRight, Minus, Workflow } from 'lucide';
import { useI18n } from 'vue-i18n';
import { useConfirm } from '@/composables/useConfirm';
import { useGmailMatchingConsent } from '@/composables/useGmailMatchingConsent';
import { listenToBackend } from '@/services/appEvents';
import {
  backendDeleteRule,
  backendGetServerRulesOverview,
  backendListMailboxes,
  backendListRules,
  backendResumeRuleForwarding,
  backendRunRulesForThread,
  backendRunRulesForThreads,
  backendUpsertRule,
  type BackendMailbox,
  type BackendRule,
  type BackendServerRulesOverview,
} from '@/services/backend';
import { backendConfirmServerForward, backendSyncApiServerRules } from '@/services/backend/providerRules';
import { useAccountsStore } from '@/stores/accounts';
import { useAliasesStore } from '@/stores/aliases';
import { useThreadsStore } from '@/stores/threads';
import { openExternalUrl } from '@/utils/openExternalUrl';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import IconButton from '@/components/ui/IconButton.vue';
import ToggleSwitch from '@/components/ui/ToggleSwitch.vue';

type ConditionField = 'from_contains' | 'to_contains' | 'subject_contains' | 'body_contains';
type ActionKind = 'set_state' | 'set_priority' | 'set_category' | 'mark_read'
  | 'star' | 'move_to_folder' | 'forward';

interface ConditionDraft { field: ConditionField; value: string }
/** `keepCopy` only matters for a forward (`forward` vs `forward_no_copy`). */
interface ActionDraft { kind: ActionKind; value: string; keepCopy: boolean }

/** Where Gmail's forwarding addresses are added and verified. */
const GMAIL_FORWARDING_URL = 'https://mail.google.com/mail/u/0/#settings/fwdandpop';
/** Mirrors `satchel_core::rules::FORWARDS_PER_HOUR`, for the notice. */
const FORWARDS_PER_HOUR = 20;
/** Actions that take no value of their own. */
const VALUELESS: ActionKind[] = ['mark_read', 'star'];
/** Folder types a rule never moves into; the backend checks the same. */
const NOT_A_MOVE_TARGET = new Set(['inbox', 'sent', 'drafts']);
/** One plain address, the only form the backend accepts (`is_forward_address`). */
const FORWARD_ADDRESS = /^[^\s<>()[\]\\,;:"@]{1,64}@(?![.-])[^\s<>()[\]\\,;:"@]*[^\s<>()[\]\\,;:"@.-]$/;

function isForwardAddress(value: string): boolean {
  const address = value.trim();
  if (address.length > 254 || !FORWARD_ADDRESS.test(address)) return false;
  const domain = address.slice(address.lastIndexOf('@') + 1);
  return domain.includes('.') && !domain.includes('..');
}

const { t } = useI18n();
const { ask } = useConfirm();
const { confirmGmailMatching } = useGmailMatchingConsent();

const conditionFields: ConditionField[] = [
  'from_contains',
  'to_contains',
  'subject_contains',
  'body_contains',
];
const actionKinds: ActionKind[] = [
  'set_state',
  'set_priority',
  'set_category',
  'mark_read',
  'star',
  'move_to_folder',
  'forward',
];

const conditionLabels = computed<Record<ConditionField, string>>(() => ({
  from_contains: t('settings.rules.conditions.fromContains'),
  to_contains: t('settings.rules.conditions.toContains'),
  subject_contains: t('settings.rules.conditions.subjectContains'),
  body_contains: t('settings.rules.conditions.bodyContains'),
}));

const actionLabels = computed<Record<ActionKind, string>>(() => ({
  set_state: t('settings.rules.actions.setState'),
  set_priority: t('settings.rules.actions.setPriority'),
  set_category: t('settings.rules.actions.setCategory'),
  mark_read: t('settings.rules.actions.markRead'),
  star: t('settings.ruleActions.kinds.star'),
  move_to_folder: t('settings.ruleActions.kinds.moveToFolder'),
  forward: t('settings.ruleActions.kinds.forward'),
}));

const threads = useThreadsStore();
const accountsStore = useAccountsStore();
const aliasesStore = useAliasesStore();
const rules = ref<BackendRule[]>([]);
/** Folders of every account, for the move target. */
const mailboxes = ref<BackendMailbox[]>([]);
/** Where each rule runs, once an account has server rules (Sieve) on. */
const serverRules = ref<BackendServerRulesOverview | null>(null);
const loading = ref(true);
const loadError = ref('');
const listReady = computed(() => !loading.value && !loadError.value);
const saving = ref(false);
const error = ref('');
const notice = ref('');
const editingId = ref<string | null>(null);
const editorOpen = ref(false);
const name = ref('');
const description = ref('');
const matchMode = ref<'all' | 'any'>('all');
const priority = ref(0);
const active = ref(true);
/** The one account the rule applies to; '' for every account. */
const ruleAccount = ref('');
const conditions = ref<ConditionDraft[]>([{ field: 'from_contains', value: '' }]);
const actions = ref<ActionDraft[]>([draft('set_category', 'updates')]);

function draft(kind: ActionKind, value = '', keepCopy = true): ActionDraft {
  return { kind, value, keepCopy };
}

const emailAccounts = computed(() => accountsStore.accounts.filter((account) => account.kind === 'email'));
/** `me+tag@example.com` reaches `me@example.com`: compared without the tag, like the backend. */
function mailboxKey(address: string): string {
  const lower = address.trim().toLowerCase();
  const at = lower.lastIndexOf('@');
  if (at < 0) return lower;
  return `${lower.slice(0, at).split('+')[0]}${lower.slice(at)}`;
}
/** Every account address and alias, as the backend refuses them as a target. */
const ownAddresses = computed(() => new Set([
  ...emailAccounts.value.map((account) => mailboxKey(account.email)),
  ...aliasesStore.items.map((alias) => mailboxKey(alias.email)),
]));
const folderOptions = computed(() => mailboxes.value.filter((mailbox) =>
  mailbox.account_id === ruleAccount.value && !NOT_A_MOVE_TARGET.has(mailbox.mailbox_type)));
const hasMove = computed(() => actions.value.some((action) => action.kind === 'move_to_folder'));
/** More than one move or forward: Save stays off, and the editor says why. */
const tooManyTargets = computed(() =>
  actions.value.filter((action) => action.kind === 'move_to_folder').length > 1
  || actions.value.filter((action) => action.kind === 'forward').length > 1);

/** Why a forward address cannot be saved, or ''. Empty input is not an error yet. */
function addressError(action: ActionDraft): string {
  const value = action.value.trim();
  if (action.kind !== 'forward' || !value) return '';
  if (!isForwardAddress(value)) return t('settings.ruleActions.addressInvalid');
  if (ownAddresses.value.has(mailboxKey(value))) return t('settings.ruleActions.addressOwn');
  return '';
}

function actionReady(action: ActionDraft): boolean {
  if (VALUELESS.includes(action.kind)) return true;
  if (action.value.trim().length === 0) return false;
  if (action.kind === 'forward') return addressError(action) === '';
  if (action.kind === 'move_to_folder') {
    return folderOptions.value.some((folder) => folder.id === action.value);
  }
  return true;
}

const unusedCondition = computed(() => conditionFields.find((field) =>
  !conditions.value.some((condition) => condition.field === field)));
const uniqueConditions = computed(() =>
  new Set(conditions.value.map((condition) => condition.field)).size === conditions.value.length);
const keepsNoAction = ref(false);
const canSave = computed(() =>
  uniqueConditions.value
  && (actions.value.length > 0 || keepsNoAction.value)
  && name.value.trim().length > 0
  && conditions.value.some((condition) => condition.value.trim().length > 0)
  && actions.value.every(actionReady)
  && actions.value.filter((action) => action.kind === 'move_to_folder').length <= 1
  && actions.value.filter((action) => action.kind === 'forward').length <= 1,
);

let loadSequence = 0;
async function load() {
  const sequence = ++loadSequence;
  loading.value = true;
  try {
    const [loadedRules, loadedMailboxes] = await Promise.all([
      backendListRules(),
      backendListMailboxes(),
    ]);
    if (sequence !== loadSequence) return;
    rules.value = loadedRules;
    mailboxes.value = loadedMailboxes ?? [];
    loadError.value = '';
  } catch (err) {
    if (sequence === loadSequence) loadError.value = backendErrorLabel(err);
    return;
  } finally {
    if (sequence === loadSequence) loading.value = false;
  }
  await loadPlacements();
}

async function loadPlacements() {
  try {
    serverRules.value = await backendGetServerRulesOverview();
  } catch {
    // The badges are extra information; the rule list works without them.
    serverRules.value = null;
  }
}

/** A saved rule reaches the server in the background; look again shortly. */
let placementTimer: number | undefined;

/** Edits reach the servers a few seconds after the last one; look again then. */
function refreshPlacementsSoon() {
  if (!serverRulesOn.value) return;
  window.clearTimeout(placementTimer);
  placementTimer = window.setTimeout(() => void loadPlacements(), 6000);
}

let unlistenServerRules: (() => void) | undefined;
let unmounted = false;

onMounted(async () => {
  // The provider worker announces its result; the badges read it then.
  const stop = await listenToBackend('server-rules:changed', () => void loadPlacements());
  if (unmounted) stop();
  else unlistenServerRules = stop;
});

onBeforeUnmount(() => {
  unmounted = true;
  unlistenServerRules?.();
  window.clearTimeout(placementTimer);
});

const serverRulesOn = computed(() => (serverRules.value?.accounts.some((account) => account.enabled) ?? false)
  || (serverRules.value?.api_accounts.some((account) => account.enabled) ?? false));

function accountName(id: string): string {
  const overview = serverRules.value;
  return overview?.accounts.find((account) => account.account_id === id)?.display_name
    ?? overview?.api_accounts.find((account) => account.account_id === id)?.display_name
    ?? id;
}

/** What the provider said about a rule it refused, per account. */
function serverErrors(rule: BackendRule): string[] {
  const placement = placementOf(rule);
  // A held forward has its own notice.
  const errors = (placement?.errors ?? [])
    .filter((entry) => entry.message_key !== 'backend.errors.serverRules.forwardHeld');
  return errors.map((entry) => t('settings.rules.placement.refused', {
    account: accountName(entry.account_id),
    reason: entry.message_key === 'backend.errors.serverRules.remoteRejected'
      ? t('settings.rules.placement.refusedByProvider')
      : entry.message_key === 'backend.errors.serverRules.forwardRefused'
        ? t('settings.rules.placement.refusedForward')
        : t('settings.rules.placement.refusedRetry'),
  }));
}

/** A copy at the provider that needs a decision, per account. */
function serverConflicts(rule: BackendRule): string[] {
  return (placementOf(rule)?.conflicts ?? []).map((entry) => {
    const account = accountName(entry.account_id);
    if (entry.kind === 'unresolvedForward') {
      return t('settings.rules.placement.conflictUnresolvedForward', { account });
    }
    if (entry.kind === 'driftedForward') {
      return t('settings.rules.placement.conflictDriftedForward', { account });
    }
    return entry.kind === 'unresolved'
      ? t('settings.rules.placement.conflictUnresolved', { account })
      : t('settings.rules.placement.conflictDrifted', { account });
  });
}

function placementOf(rule: BackendRule): Placement | undefined {
  return serverRules.value?.rules.find((entry) => entry.rule_id === rule.id);
}

/** Why the rule cannot also run at the provider, or null when it can. */
function serverUnsupported(rule: BackendRule): string | null {
  const reason = placementOf(rule)?.api_unsupported;
  return reason ? reasonText(reason) : null;
}

/**
 * Gmail matches a sender by its own words, so the first rule for a Gmail
 * account is confirmed once for that account: other mail can match than in
 * Satchel. Without it the backend uploads nothing.
 */
async function confirmRunOnServer(rule: BackendRule, next: boolean): Promise<boolean> {
  if (!next) return true;
  try {
    const overview = await backendGetServerRulesOverview();
    const scope = overview.api_accounts.filter((account) => account.enabled
      && (!rule.account_id || rule.account_id === account.account_id));
    return await confirmGmailMatching(scope) && await confirmForwardAtProvider(rule);
  } catch (err) {
    error.value = backendErrorLabel(err);
    return false;
  }
}

/** The rule's forward as stored (`forward:addr`), if it has one. */
function forwardOf(rule: BackendRule): string | null {
  return rule.actions.find((action) => /^forward(_no_copy)?:/.test(action)) ?? null;
}

/** A provider forwards without Satchel's limits, so it is confirmed per address. */
async function confirmForwardAtProvider(rule: BackendRule): Promise<boolean> {
  const forward = forwardOf(rule);
  if (!forward) return true;
  const address = forward.slice(forward.indexOf(':') + 1);
  return ask({
    title: t('settings.rules.serverForward.title'),
    body: t('settings.rules.serverForward.body', { address }),
    detail: t('settings.rules.serverForward.detail'),
    confirmLabel: t('settings.rules.serverForward.confirm'),
    tone: 'danger',
  });
}

/** The rule runs at the provider, but this forward was not confirmed yet. */
function forwardWaiting(rule: BackendRule): boolean {
  return rule.run_on_server && placementOf(rule)?.local_reason?.detail === 'forwardUnconfirmed';
}

async function confirmWaitingForward(rule: BackendRule) {
  const forward = forwardOf(rule);
  if (!forward || !(await confirmRunOnServer(rule, true))) return;
  try {
    await backendConfirmServerForward(rule.id, forward);
    await load();
    refreshPlacementsSoon();
  } catch (err) {
    error.value = backendErrorLabel(err);
  }
}

function forwardUnverified(rule: BackendRule): boolean {
  return placementOf(rule)?.api_unsupported?.detail === 'forwardUnverified';
}

/** Read Gmail's verified forwarding addresses again. */
async function checkForwarding(rule: BackendRule) {
  try {
    const overview = await backendGetServerRulesOverview();
    for (const account of overview.api_accounts) {
      if (account.provider === 'gmail' && account.enabled
        && (!rule.account_id || rule.account_id === account.account_id)) {
        await backendSyncApiServerRules(account.account_id);
      }
    }
    refreshPlacementsSoon();
  } catch (err) {
    error.value = backendErrorLabel(err);
  }
}

async function toggleRunOnServer(rule: BackendRule, next: boolean) {
  try {
    await backendUpsertRule({ ...ruleInput(rule), run_on_server: next });
    const forward = forwardOf(rule);
    if (next && forward) await backendConfirmServerForward(rule.id, forward);
    await load();
    refreshPlacementsSoon();
  } catch (err) {
    error.value = t('settings.rules.saveFailed', { error: backendErrorLabel(err) });
  }
}

/** The rule runs at Gmail, on Gmail's own matching. */
function runsWithGmailMatching(rule: BackendRule): boolean {
  return rule.run_on_server && placementOf(rule)?.api_inexact === true;
}

const editingGmailMatching = computed(() => {
  const saved = rules.value.find((rule) => rule.id === editingId.value);
  return saved !== undefined && runsWithGmailMatching(saved);
});

interface RuleBadge { server: boolean; label: string; title: string }

function placementBadge(rule: BackendRule): RuleBadge | null {
  if (!serverRulesOn.value || !rule.is_active) return null;
  const placement = serverRules.value?.rules.find((entry) => entry.rule_id === rule.id);
  if (placement && placement.server_account_ids.length > 0) {
    const names = placement.server_account_ids.map(accountName).join(', ');
    return {
      server: true,
      label: t('settings.rules.placement.server'),
      title: t('settings.rules.placement.serverOn', { accounts: names }),
    };
  }
  // A forward that may still run at the provider outranks the plain "local".
  if (placement?.forward_held || (placement?.conflicts ?? []).some((entry) => entry.kind.endsWith('Forward'))) {
    return {
      server: false,
      label: t('settings.rules.placement.forwardHeldBadge'),
      title: t('settings.rules.placement.forwardHeldTitle'),
    };
  }
  return { server: false, label: t('settings.rules.placement.local'), title: localReason(placement) };
}

type Placement = BackendServerRulesOverview['rules'][number];
type LocalReason = NonNullable<Placement['local_reason']>;

function localReason(placement: Placement | undefined): string {
  const reason = placement?.local_reason;
  if (!reason) {
    return placement?.pending ? t('settings.rules.placement.pending') : t('settings.rules.placement.reasonOther');
  }
  return reasonText(reason);
}

function reasonText(reason: LocalReason): string {
  if (reason.kind === 'folder') return t('settings.ruleActions.reasonFolder');
  if (reason.kind === 'action' && reason.detail === 'forward_no_copy') {
    return t('settings.rules.placement.reasonForwardNoCopy');
  }
  if (reason.detail === 'forwardUnverified') return t('settings.rules.placement.reasonForwardUnverified');
  if (reason.detail === 'forwardUnconfirmed') return t('settings.rules.placement.reasonForwardUnconfirmed');
  if (reason.detail === 'forwardLoop') return t('settings.rules.placement.reasonForwardLoop');
  if (reason.detail === 'forwardAllAccounts') return t('settings.rules.placement.reasonForwardAllAccounts');
  if (reason.kind === 'action') {
    const kind = reason.detail as ActionKind | null;
    const action = kind && kind in actionLabels.value ? actionLabels.value[kind] : reason.detail ?? '';
    return t('settings.rules.placement.reasonAction', { action });
  }
  if (reason.kind === 'extension') {
    return t('settings.rules.placement.reasonExtension', { extension: reason.detail ?? '' });
  }
  if (reason.kind === 'condition' && reason.detail === 'any') return t('settings.rules.placement.reasonAnyCondition');
  if (reason.kind === 'condition' && reason.detail === 'characters') return t('settings.rules.placement.reasonCharacters');
  if (reason.kind === 'condition' && reason.detail === 'substring') return t('settings.rules.placement.reasonSubstring');
  if (reason.kind === 'condition' && reason.detail === 'recipient') return t('settings.rules.placement.reasonRecipient');
  if (reason.kind === 'condition' && reason.detail === 'body') return t('settings.rules.placement.reasonBody');
  if (reason.kind === 'condition' && reason.detail === 'released') return t('settings.rules.placement.reasonReleased');
  if (reason.kind === 'condition' && reason.detail === 'overlap') return t('settings.rules.placement.reasonOverlap');
  if (reason.kind === 'condition') return t('settings.rules.placement.reasonCondition');
  return t('settings.rules.placement.reasonOther');
}

/**
 * Whether one action of a saved rule can run on the server, for the badge
 * beside it in the editor. Only for an action that is still what was saved:
 * the server's answer is about that version.
 */
function actionBadge(index: number): RuleBadge | null {
  if (!serverRulesOn.value || !editingId.value) return null;
  const saved = rules.value.find((rule) => rule.id === editingId.value);
  const action = actions.value[index];
  // Same sequence the backend places: retired kinds are skipped there.
  const savedActions = saved?.actions.filter((entry) => !RETIRED_ACTION.test(entry));
  if (!saved || !action || savedActions?.[index] !== serializeAction(action)) return null;
  const placement = serverRules.value?.rules.find((entry) => entry.rule_id === saved.id);
  const entry = placement?.actions[index];
  if (!entry) return null;
  if (entry.state === 'server') {
    return { server: true, label: t('settings.ruleActions.actionServer'), title: t('settings.ruleActions.actionServerTitle') };
  }
  if (entry.state === 'pending') {
    return { server: false, label: t('settings.ruleActions.actionPending'), title: t('settings.rules.placement.pending') };
  }
  return {
    server: false,
    label: t('settings.ruleActions.actionLocal'),
    title: entry.reason ? reasonText(entry.reason) : t('settings.rules.placement.reasonOther'),
  };
}

/** A move whose folder is gone, or a rule whose account was removed. */
function brokenReason(rule: BackendRule): string {
  if (rule.account_id && !emailAccounts.value.some((account) => account.id === rule.account_id)) {
    return t('settings.ruleActions.accountMissing');
  }
  const missing = parseActions(rule.actions).some((action) =>
    action.kind === 'move_to_folder' && !mailboxes.value.some((mailbox) => mailbox.id === action.value));
  return missing ? t('settings.ruleActions.folderMissing') : '';
}

/**
 * Turning the server copy off means the server keeps nothing of a forwarded
 * message; it is asked once, at the switch.
 */
async function confirmNoCopy(next: boolean): Promise<boolean> {
  if (next) return true;
  return ask({
    title: t('settings.ruleActions.noCopyConfirmTitle'),
    body: t('settings.ruleActions.noCopyConfirm'),
    confirmLabel: t('settings.ruleActions.noCopyConfirmAction'),
    tone: 'danger',
  });
}

async function resumeForwarding(rule: BackendRule) {
  try {
    await backendResumeRuleForwarding(rule.id);
    notice.value = t('settings.ruleActions.forwardResumed');
    await load();
  } catch (err) {
    error.value = t('settings.rules.saveFailed', { error: backendErrorLabel(err) });
  }
}

function ruleInput(rule: BackendRule) {
  return {
    id: rule.id,
    name: rule.name,
    description: rule.description,
    trigger_type: rule.trigger_type,
    trigger_config: rule.trigger_config,
    actions: rule.actions.filter((action) => !RETIRED_ACTION.test(action)),
    is_active: rule.is_active,
    priority: rule.priority,
    account_id: rule.account_id,
    run_on_server: rule.run_on_server,
  };
}

function resetEditor() {
  keepsNoAction.value = false;
  editingId.value = null;
  name.value = '';
  description.value = '';
  matchMode.value = 'all';
  priority.value = 0;
  active.value = true;
  ruleAccount.value = '';
  conditions.value = [{ field: 'from_contains', value: '' }];
  actions.value = [draft('set_category', 'updates')];
}

function startCreate() {
  resetEditor();
  editorOpen.value = true;
  notice.value = '';
}

function startFromActiveThread() {
  startCreate();
  const activeThread = threads.find(threads.activeThreadId);
  const sender = activeThread?.participants[0];
  if (!sender) return;
  name.value = t('settings.rules.nameFromSender', { sender: sender.name || sender.email });
  conditions.value = [{ field: 'from_contains', value: sender.email }];
}

function editRule(rule: BackendRule) {
  editingId.value = rule.id;
  name.value = rule.name;
  description.value = rule.description ?? '';
  priority.value = rule.priority;
  active.value = rule.is_active;
  ruleAccount.value = rule.account_id ?? '';
  matchMode.value = rule.trigger_config.match === 'any' ? 'any' : 'all';
  conditions.value = conditionFields
    .filter((field) => typeof rule.trigger_config[field] === 'string')
    .map((field) => ({ field, value: String(rule.trigger_config[field]) }));
  if (conditions.value.length === 0) conditions.value = [{ field: 'from_contains', value: '' }];
  actions.value = parseActions(rule.actions);
  // A rule whose only action was retired stays without one until the user picks.
  keepsNoAction.value = actions.value.length === 0 && rule.actions.length > 0;
  if (actions.value.length === 0 && !keepsNoAction.value) actions.value = [draft('set_category', 'updates')];
  editorOpen.value = true;
  notice.value = '';
}

/** A stored action the editor offers; kinds it no longer knows (a removed tag action) are null. */
/** Kinds that no longer exist (ADR 0024); the backend skips them the same way. */
const RETIRED_ACTION = /^\s*add_tag:/;

function parseAction(action: string): ActionDraft | null {
  if (action === 'mark_read' || action === 'star') return draft(action);
  const [kind, ...rest] = action.split(':');
  const value = rest.join(':');
  if (kind === 'forward_no_copy') return draft('forward', value, false);
  if (kind && actionKinds.includes(kind as ActionKind)) return draft(kind as ActionKind, value);
  return null;
}

function parseActions(stored: string[]): ActionDraft[] {
  return stored.map(parseAction).filter((action): action is ActionDraft => action !== null);
}

function serializeAction(action: ActionDraft): string {
  if (VALUELESS.includes(action.kind)) return action.kind;
  if (action.kind === 'forward') {
    return `${action.keepCopy ? 'forward' : 'forward_no_copy'}:${action.value.trim()}`;
  }
  return `${action.kind}:${action.value.trim()}`;
}

/** The action as the rule list reads it: with its folder or address. */
function actionSummary(action: ActionDraft): string {
  if (action.kind === 'move_to_folder') {
    const folder = mailboxes.value.find((mailbox) => mailbox.id === action.value);
    return folder
      ? t('settings.ruleActions.moveSummary', { folder: folder.name })
      : t('settings.ruleActions.moveSummaryMissing');
  }
  if (action.kind === 'forward') return t('settings.ruleActions.forwardSummary', { address: action.value });
  return actionLabels.value[action.kind];
}

function actionDefault(kind: ActionKind): string {
  if (kind === 'set_state') return 'done';
  if (kind === 'set_priority') return '2';
  if (kind === 'set_category') return 'updates';
  return '';
}

function changeActionKind(action: ActionDraft, event: Event) {
  action.kind = (event.target as HTMLSelectElement).value as ActionKind;
  action.value = actionDefault(action.kind);
}

function addCondition() {
  if (unusedCondition.value) conditions.value.push({ field: unusedCondition.value, value: '' });
}

function addAction() {
  actions.value.push(draft('mark_read'));
}

async function save() {
  if (!uniqueConditions.value) {
    error.value = t('settings.rules.duplicateCondition');
    return;
  }
  if (!listReady.value || !canSave.value || saving.value) return;
  saving.value = true;
  error.value = '';
  const triggerConfig: Record<string, string> = { match: matchMode.value };
  for (const condition of conditions.value) {
    const value = condition.value.trim();
    if (value) triggerConfig[condition.field] = value;
  }
  try {
    await backendUpsertRule({
      id: editingId.value,
      name: name.value.trim(),
      description: description.value.trim() || null,
      trigger_type: 'on_receive',
      trigger_config: triggerConfig,
      actions: actions.value.map(serializeAction),
      is_active: active.value,
      priority: priority.value,
      account_id: ruleAccount.value || null,
      run_on_server: rules.value.find((rule) => rule.id === editingId.value)?.run_on_server ?? false,
    });
    editorOpen.value = false;
    notice.value = t('settings.rules.saved');
    await load();
    refreshPlacementsSoon();
  } catch (err) {
    error.value = t('settings.rules.saveFailed', { error: backendErrorLabel(err) });
  } finally {
    saving.value = false;
  }
}

async function toggleRule(rule: BackendRule) {
  await backendUpsertRule({ ...ruleInput(rule), is_active: !rule.is_active });
  await load();
  refreshPlacementsSoon();
}

async function removeRule(rule: BackendRule) {
  const confirmed = await ask({
    title: t('settings.rules.deleteConfirm', { name: rule.name }),
    confirmLabel: t('common.delete'),
    tone: 'danger',
  });
  if (!confirmed) return;
  await backendDeleteRule(rule.id);
  await load();
  refreshPlacementsSoon();
}

async function runNow() {
  if (!threads.activeThreadId) return;
  try {
    const applied = await backendRunRulesForThread(threads.activeThreadId);
    notice.value = applied.length > 0
      ? t('settings.rules.appliedCount', applied.length)
      : t('settings.rules.noRuleMatched');
    await threads.load();
  } catch (err) {
    error.value = t('settings.rules.runFailed', { error: backendErrorLabel(err) });
  }
}

async function runVisible() {
  const threadIds = threads.visibleThreads.map((thread) => thread.id);
  if (threadIds.length === 0) return;
  const confirmed = await ask({
    title: t('settings.rules.applyVisibleConfirm', threadIds.length),
    confirmLabel: t('common.apply'),
  });
  if (!confirmed) return;
  try {
    const applied = await backendRunRulesForThreads(threadIds);
    notice.value = t('settings.rules.appliedCount', applied.length);
    await threads.load();
  } catch (err) {
    error.value = t('settings.rules.runFailed', { error: backendErrorLabel(err) });
  }
}

function ruleSummary(rule: BackendRule): string {
  const summary = conditionFields
    .filter((field) => rule.trigger_config[field])
    .map((field) => t('settings.rules.summaryCondition', {
      label: conditionLabels.value[field],
      value: rule.trigger_config[field],
    }));
  return summary.join(t(rule.trigger_config.match === 'any'
    ? 'settings.rules.summaryOr'
    : 'settings.rules.summaryAnd'));
}

const hasActiveRule = computed(() => rules.value.some((rule) => rule.is_active));

onMounted(() => {
  void load();
  // The forward address check knows the aliases as well as the accounts.
  if (aliasesStore.items.length === 0) void aliasesStore.load().catch(() => undefined);
});
</script>

<template>
  <section class="rules-section">
    <header class="section-header">
      <div>
        <h3 class="settings-page-title">{{ $t('settings.sections.rules.label') }}</h3>
        <p>{{ $t('settings.rules.description') }}</p>
      </div>
      <AppButton variant="primary" :disabled="!listReady" @click="startCreate">{{ $t('settings.rules.newRule') }}</AppButton>
    </header>

    <p v-if="error" role="alert" class="message error">{{ error }}</p>
    <p v-if="notice" class="message notice">{{ notice }}</p>
    <p v-if="loading" class="empty" role="status">{{ $t('settings.rules.loading') }}</p>
    <div v-else-if="loadError">
      <p role="alert" class="message error">{{ $t('settings.rules.loadFailed', { error: loadError }) }}</p>
      <AppButton size="sm" @click="load">{{ $t('common.retry') }}</AppButton>
    </div>
    <!-- An empty list says what rules are for and how to start, in one place. -->
    <div v-else-if="rules.length === 0 && !editorOpen" class="rules-empty">
      <EmptyState :title="$t('settings.rules.emptyTitle')" :description="$t('settings.rules.emptyHint')">
        <template #icon>
          <AppIcon size="lg" :icon="Workflow" />
        </template>
      </EmptyState>
      <AppButton v-if="threads.activeThreadId" variant="secondary" size="sm" @click="startFromActiveThread">
        {{ $t('settings.rules.createFromOpenMail') }}
      </AppButton>
    </div>

    <div v-else class="rule-list">
      <article v-for="rule in rules" :key="rule.id" class="rule-card">
        <div class="rule-copy">
          <div class="rule-title">
            <span :class="['status', { active: rule.is_active }]">{{ rule.is_active ? $t('common.enabled') : $t('settings.rules.paused') }}</span>
            <strong>{{ rule.name }}</strong>
            <span
              v-if="placementBadge(rule)"
              :class="['status', 'placement', { server: placementBadge(rule)!.server }]"
              :title="placementBadge(rule)!.title"
              data-testid="rule-placement"
            >{{ placementBadge(rule)!.label }}</span>
            <span v-if="brokenReason(rule)" class="status broken" data-testid="rule-broken">{{ brokenReason(rule) }}</span>
          </div>
          <div class="rule-flow-preview">
            <span class="flow-kicker condition">{{ $t('settings.rules.when') }}</span>
            <span class="flow-copy">{{ ruleSummary(rule) }}</span>
            <AppIcon class="flow-arrow" :icon="ArrowRight" />
            <span class="flow-kicker action">{{ $t('settings.rules.then') }}</span>
            <span class="flow-copy">{{ parseActions(rule.actions).map(actionSummary).join(' · ') || $t('settings.rules.noAction') }}</span>
          </div>
          <div v-if="placementOf(rule)?.api_eligible && rule.is_active" class="rule-server" data-testid="rule-server-choice">
            <ToggleSwitch
              :model-value="rule.run_on_server"
              :disabled="!rule.run_on_server && serverUnsupported(rule) !== null"
              :before-change="(next: boolean) => confirmRunOnServer(rule, next)"
              @update:model-value="(next: boolean) => void toggleRunOnServer(rule, next)"
            >{{ $t('settings.rules.runOnServer') }}</ToggleSwitch>
            <span v-if="serverUnsupported(rule)" class="field-hint" data-testid="rule-server-unsupported">{{ serverUnsupported(rule) }}</span>
            <span v-else-if="(placementOf(rule)?.server_account_ids.length ?? 0) > 0" class="field-hint" data-testid="rule-server-live">{{ $t('settings.rules.runOnServerHint') }}</span>
            <span v-else-if="rule.run_on_server" class="field-hint" data-testid="rule-server-pending">{{ $t('settings.rules.runOnServerPendingHint') }}</span>
            <span v-if="runsWithGmailMatching(rule)" class="badge-gmail" data-testid="rule-gmail-matching">{{ $t('settings.rules.gmailMatching.label') }}</span>
            <div v-if="forwardUnverified(rule)" class="rule-server-actions" data-testid="rule-forward-unverified">
              <AppButton size="sm" @click="void openExternalUrl(GMAIL_FORWARDING_URL)">{{ $t('settings.rules.serverForward.openGmail') }}</AppButton>
              <AppButton size="sm" @click="void checkForwarding(rule)">{{ $t('settings.rules.serverForward.checkAgain') }}</AppButton>
            </div>
            <template v-if="forwardWaiting(rule)">
              <span class="field-hint">{{ $t('settings.rules.placement.reasonForwardUnconfirmed') }}</span>
              <AppButton size="sm" data-testid="rule-forward-confirm" @click="void confirmWaitingForward(rule)">{{ $t('settings.rules.serverForward.confirmAction') }}</AppButton>
            </template>
          </div>
          <p v-if="rule.forward_paused_at" role="alert" class="rule-notice" data-testid="rule-forward-paused">
            {{ $t('settings.ruleActions.forwardPaused', { count: FORWARDS_PER_HOUR }) }}
            <AppButton size="sm" @click="void resumeForwarding(rule)">{{ $t('settings.ruleActions.forwardResume') }}</AppButton>
          </p>
          <p v-if="placementOf(rule)?.forward_held" role="alert" class="rule-notice" data-testid="rule-forward-held">
            {{ $t('settings.rules.serverForward.held', { address: placementOf(rule)?.forward_held }) }}
          </p>
          <p v-for="conflict in serverConflicts(rule)" :key="conflict" role="alert" class="rule-notice" data-testid="rule-server-conflict">
            {{ conflict }}
          </p>
          <p v-for="refusal in serverErrors(rule)" :key="refusal" role="alert" class="rule-notice" data-testid="rule-server-error">
            {{ refusal }}
          </p>
          <p v-if="rule.server_forward_skips > 0" class="field-hint" data-testid="rule-server-skips">
            {{ $t('settings.ruleActions.serverSkips', rule.server_forward_skips) }}
          </p>
        </div>
        <div class="rule-actions">
          <AppButton size="sm" @click="void toggleRule(rule)">
            {{ rule.is_active ? $t('settings.rules.pause') : $t('settings.rules.activate') }}
          </AppButton>
          <AppButton size="sm" @click="editRule(rule)">{{ $t('common.edit') }}</AppButton>
          <AppButton variant="danger" size="sm" @click="void removeRule(rule)">{{ $t('common.delete') }}</AppButton>
        </div>
      </article>
    </div>

    <form v-if="editorOpen" class="editor" @submit.prevent="save">
      <div class="editor-heading">
        <h4>{{ editingId ? $t('settings.rules.editTitle') : $t('settings.rules.createTitle') }}</h4>
        <ToggleSwitch v-model="active">{{ $t('common.enabled') }}</ToggleSwitch>
      </div>
      <p v-if="editingGmailMatching" class="field-hint" data-testid="editor-gmail-matching">{{ $t('settings.rules.gmailMatching.label') }}: {{ $t('settings.rules.gmailMatching.detail') }}</p>
      <label>{{ $t('common.name') }} <input v-model="name" maxlength="160" required /></label>
      <label>{{ $t('common.description') }} <input v-model="description" maxlength="500" /></label>
      <label>{{ $t('settings.rules.priority') }} <input v-model.number="priority" type="number" min="-1000" max="1000" /></label>
      <label>{{ $t('settings.ruleActions.account') }}
        <select v-model="ruleAccount" data-testid="rule-account">
          <option value="">{{ $t('settings.ruleActions.allAccounts') }}</option>
          <option v-for="account in emailAccounts" :key="account.id" :value="account.id">{{ account.email }}</option>
        </select>
        <span v-if="hasMove" class="field-hint">{{ $t('settings.ruleActions.accountHint') }}</span>
      </label>

      <fieldset>
        <legend>{{ $t('settings.rules.conditionsLegend') }}</legend>
        <label class="inline">{{ $t('settings.rules.matchMode') }}
          <select v-model="matchMode"><option value="all">{{ $t('settings.rules.matchAll') }}</option><option value="any">{{ $t('settings.rules.matchAny') }}</option></select>
        </label>
        <div v-for="(condition, index) in conditions" :key="index" class="flow-row">
          <select v-model="condition.field">
            <option v-for="(label, field) in conditionLabels" :key="field" :value="field" :disabled="conditions.some((other, otherIndex) => otherIndex !== index && other.field === field)">{{ label }}</option>
          </select>
          <input v-model="condition.value" :placeholder="$t('settings.rules.valuePlaceholder')" />
          <IconButton
            :title="$t('settings.rules.removeCondition')"
            :disabled="conditions.length === 1"
            @click="conditions.splice(index, 1)"
          >
            <AppIcon size="sm" :icon="Minus" />
          </IconButton>
        </div>
        <AppButton size="sm" :disabled="!unusedCondition" @click="addCondition">{{ $t('settings.rules.addCondition') }}</AppButton>
      </fieldset>

      <fieldset>
        <legend>{{ $t('settings.rules.actionsLegend') }}</legend>
        <p v-if="actions.length === 0" class="field-hint" data-testid="rule-no-action">{{ $t('settings.rules.noAction') }}</p>
        <div v-for="(action, index) in actions" :key="index" class="flow-row">
          <select :value="action.kind" @change="changeActionKind(action, $event)">
            <option v-for="(label, kind) in actionLabels" :key="kind" :value="kind">{{ label }}</option>
          </select>
          <select v-if="action.kind === 'set_state'" v-model="action.value"><option value="inbox">{{ $t('settings.rules.states.inbox') }}</option><option value="todo">{{ $t('settings.rules.states.todo') }}</option><option value="waiting">{{ $t('settings.rules.states.waiting') }}</option><option value="aside">{{ $t('settings.rules.states.aside') }}</option><option value="done">{{ $t('settings.rules.states.done') }}</option></select>
          <select v-else-if="action.kind === 'set_priority'" v-model="action.value"><option value="0">{{ $t('common.none') }}</option><option value="1">{{ $t('settings.rules.priorities.low') }}</option><option value="2">{{ $t('settings.rules.priorities.medium') }}</option><option value="3">{{ $t('settings.rules.priorities.high') }}</option></select>
          <select v-else-if="action.kind === 'set_category'" v-model="action.value"><option value="personal">{{ $t('settings.rules.categories.personal') }}</option><option value="updates">{{ $t('settings.rules.categories.updates') }}</option><option value="promotions">{{ $t('settings.rules.categories.promotions') }}</option><option value="social">{{ $t('settings.rules.categories.social') }}</option><option value="none">{{ $t('common.none') }}</option></select>
          <template v-else-if="action.kind === 'move_to_folder'">
            <select
              v-if="ruleAccount && folderOptions.length > 0"
              v-model="action.value"
              :aria-label="$t('settings.ruleActions.folderLabel')"
              data-testid="rule-folder"
            >
              <option value="" disabled>{{ $t('settings.ruleActions.folderPlaceholder') }}</option>
              <option v-for="folder in folderOptions" :key="folder.id" :value="folder.id">{{ folder.name }}</option>
            </select>
            <span v-else class="action-hint">{{ ruleAccount ? $t('settings.ruleActions.noFolders') : $t('settings.ruleActions.chooseAccountFirst') }}</span>
          </template>
          <div v-else-if="action.kind === 'forward'" class="forward-fields">
            <input
              v-model="action.value"
              type="email"
              inputmode="email"
              autocomplete="email"
              maxlength="254"
              :aria-label="$t('settings.ruleActions.addressLabel')"
              :aria-invalid="addressError(action) ? 'true' : undefined"
              :aria-describedby="`rule-forward-hint-${index}`"
              :placeholder="$t('settings.ruleActions.addressPlaceholder')"
              data-testid="rule-forward-address"
            />
            <p v-if="addressError(action)" role="alert" class="field-error">{{ addressError(action) }}</p>
            <ToggleSwitch v-model="action.keepCopy" :before-change="confirmNoCopy">{{ $t('settings.ruleActions.keepCopy') }}</ToggleSwitch>
            <p :id="`rule-forward-hint-${index}`" class="field-hint">
              {{ $t('settings.ruleActions.forwardHint') }}
              <template v-if="!action.keepCopy"> {{ $t('settings.ruleActions.keepCopyHint') }}</template>
            </p>
          </div>
          <span v-else class="action-hint">{{ $t('settings.rules.noExtraInput') }}</span>
          <span
            :class="['status', 'placement', { server: actionBadge(index)?.server }]"
            :title="actionBadge(index)?.title"
            data-testid="action-placement"
          >{{ actionBadge(index)?.label }}</span>
          <IconButton
            :title="$t('settings.rules.removeAction')"
            :disabled="actions.length === 1"
            @click="actions.splice(index, 1)"
          >
            <AppIcon size="sm" :icon="Minus" />
          </IconButton>
        </div>
        <p v-if="hasMove" class="field-hint">{{ $t('settings.ruleActions.oneMoveHint') }}</p>
        <AppButton size="sm" @click="addAction">{{ $t('settings.rules.addAction') }}</AppButton>
      </fieldset>

      <p v-if="tooManyTargets" class="field-hint save-hint" data-testid="rule-one-target">{{ $t('settings.ruleActions.onePerRule') }}</p>
      <div class="editor-actions">
        <AppButton @click="editorOpen = false">{{ $t('common.cancel') }}</AppButton>
        <AppButton variant="primary" type="submit" :disabled="!listReady || !canSave || saving">
          {{ saving ? $t('common.saving') : $t('common.save') }}
        </AppButton>
      </div>
    </form>

    <!-- Applying needs a rule to apply; the empty list offered both anyway. -->
    <div v-if="listReady && rules.length > 0 && (threads.activeThreadId || hasActiveRule)" class="run-actions">
      <AppButton v-if="threads.activeThreadId" size="sm" @click="startFromActiveThread">
        {{ $t('settings.rules.createFromOpenMail') }}
      </AppButton>
      <AppButton v-if="threads.activeThreadId && hasActiveRule" size="sm" @click="void runNow">
        {{ $t('settings.rules.applyToOpenMail') }}
      </AppButton>
      <AppButton v-if="hasActiveRule" size="sm" @click="void runVisible">{{ $t('settings.rules.applyToVisibleMails') }}</AppButton>
    </div>
  </section>
</template>

<style scoped>
.rules-section { display: grid; gap: 16px; }
.rule-server { display: grid; gap: var(--space-xs); justify-items: start; }
.rule-server-actions { display: flex; flex-wrap: wrap; gap: var(--space-sm); }
.badge-gmail {
  padding: var(--space-2xs) var(--space-1-5);
  border-radius: var(--radius-full);
  background: color-mix(in srgb, var(--accent-amber) 14%, transparent);
  color: var(--accent-amber);
  font-size: var(--font-size-2xs);
}
.rules-empty :deep(.empty) {
  padding: var(--space-sm) var(--space-md) 0;
}

.rules-empty {
  display: grid;
  justify-items: center;
  gap: var(--space-sm);
  padding: var(--space-lg);
  border: 1px solid var(--border-color-muted);
  border-radius: var(--radius-md);
  background: var(--bg-surface);
}
.section-header, .editor-heading, .rule-card, .rule-title, .rule-actions, .editor-actions, .inline { display: flex; align-items: center; }
.section-header, .editor-heading, .rule-card { justify-content: space-between; gap: 16px; }
h3, h4, p { margin: 0; }
.section-header p, .empty { color: var(--text-tertiary); }
.section-header p { margin-top: 4px; font-size: var(--font-size-sm); }
input, select { border: 1px solid var(--border-color-muted); border-radius: var(--radius-sm); background: var(--bg-raised); color: var(--text-primary); padding: 7px 10px; }
.message.error { color: var(--accent-red); }
.message { padding: 10px 12px; border-radius: var(--radius-sm); background: var(--bg-raised); }
.message.notice { color: var(--accent-green); }
.rule-list { display: grid; gap: 8px; }
.rule-card, .editor { padding: 14px; border: 1px solid var(--border-color-muted); border-radius: var(--radius-md); background: var(--bg-surface); }
.rule-copy { min-width: 0; display: grid; gap: 5px; }
.rule-title, .rule-actions, .editor-actions { gap: 8px; }
.status { padding: 2px 7px; border-radius: var(--radius-full); background: var(--bg-overlay); color: var(--text-tertiary); font-size: var(--font-size-2xs); text-transform: uppercase; }
.status.active { color: var(--accent-green); background: color-mix(in srgb, var(--accent-green) 14%, transparent); }
.status.placement { text-transform: none; }
.status.broken { text-transform: none; color: var(--accent-red); background: color-mix(in srgb, var(--accent-red) 12%, transparent); }
.rule-notice { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; margin: 4px 0 0; color: var(--accent-amber); font-size: var(--font-size-xs); }
.status.placement.server { color: var(--text-accent); background: color-mix(in srgb, var(--accent-primary) 14%, transparent); }
.rule-flow-preview { display: grid; grid-template-columns: auto minmax(0, 1fr) auto auto minmax(0, 1fr); align-items: center; gap: 8px; margin-top: 3px; }
.flow-kicker { padding: 3px 7px; border-radius: var(--radius-full); font-size: var(--font-size-2xs); font-weight: var(--weight-bold); letter-spacing: .035em; text-transform: uppercase; }
.flow-kicker.condition { color: var(--accent-amber); background: color-mix(in srgb, var(--accent-amber) 12%, transparent); }
.flow-kicker.action { color: var(--accent-green); background: color-mix(in srgb, var(--accent-green) 12%, transparent); }
.flow-copy { min-width: 0; overflow: hidden; color: var(--text-secondary); font-size: var(--font-size-xs); line-height: 1.45; text-overflow: ellipsis; white-space: nowrap; }
.flow-arrow { color: var(--text-tertiary); }
.editor { display: grid; gap: 12px; }
.editor > label { display: grid; gap: 5px; font-size: var(--font-size-sm); }
fieldset { display: grid; gap: 9px; margin: 0; padding: 12px; border: 1px solid var(--border-color-muted); border-radius: var(--radius-sm); }
legend { padding: 0 6px; font-weight: var(--weight-semibold); }
.inline { justify-content: flex-start; gap: 8px; }
.flow-row { display: grid; grid-template-columns: minmax(150px, .8fr) minmax(180px, 1fr) auto auto; align-items: start; gap: 8px; }
.flow-row .status.placement:empty { display: none; }
.flow-row .status.placement { align-self: center; }
.forward-fields { display: grid; gap: 6px; min-width: 0; }
.save-hint { text-align: right; }
.field-hint { margin: 0; color: var(--text-tertiary); font-size: var(--font-size-xs); line-height: 1.45; }
.field-error { margin: 0; color: var(--accent-red); font-size: var(--font-size-xs); }
.editor > label > select { width: 100%; }
.action-hint { padding: 8px 10px; color: var(--text-tertiary); }
.editor-actions { justify-content: flex-end; }
.run-actions { display: flex; flex-wrap: wrap; gap: 8px; }
@media (max-width: 700px) { .section-header, .rule-card { align-items: stretch; flex-direction: column; } .flow-row { grid-template-columns: 1fr; } .rule-actions { flex-wrap: wrap; } .rule-flow-preview { grid-template-columns: auto minmax(0, 1fr); } .flow-arrow { display: none; } }
</style>
