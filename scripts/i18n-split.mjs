/**
 * Splits the main window's catalogue into what startup needs and what can
 * load with the lazy code that uses it.
 *
 * The rule is derived from the module graph, not from a list of part files:
 *
 * - Startup carries every key a module in the static import graph of
 *   `src/main.ts` mentions, the keys Rust sends (`backend.*`, any key literal
 *   in the Rust sources), and keys no module of the window mentions at all —
 *   a key nobody writes down may still be built at runtime, so it stays.
 * - Every dynamic import target (`defineAsyncComponent`, router routes,
 *   `await import()`) is a boundary. Its chunk holds the keys its static
 *   closure mentions that are not in startup. Chunks overlap where views share
 *   components; subtracting what a parent chunk already loaded saved 2.8 KiB
 *   over all chunks and was the hardest part to get right, so it is gone.
 * - Boundaries in `FIRST_PAINT` mount on every start; their keys ship in
 *   startup instead of costing a chunk round trip before the first frame.
 *
 * "Mentions" is deliberately broad (see `keyMentions`): a key kept in a table
 * or assembled from a literal head counts in the module that holds the
 * literal. Such a string cannot reach `t()` before that module has loaded,
 * and loading the module loads its chunk first (`withMessages` in
 * `src/i18n/runtime.ts`, wired in by `scripts/vite-i18n-chunks.mjs`).
 *
 * What the analysis cannot see is a key whose text appears nowhere, e.g.
 * `` t(`${prefix}.label`) `` or `t(prefix + '.label')`. `unanchoredKeyCalls`
 * rejects both shapes;
 * `STARTUP.prefixes` is the explicit home for keys that must ship at startup
 * although no startup module names them.
 */
import { readdirSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import {
  keyIndex,
  keyMentions,
  messageKeys,
  moduleEdges,
  repoRelative,
  repoRoot,
  staticClosure,
} from './i18n-graph.mjs';

export const MAIN_ENTRY = 'src/main.ts';

/** The other windows' entries. Keys only they mention stay out of main. */
export const OTHER_ENTRIES = ['src/viewer/main.ts', 'src/tray/main.ts'];

// The production graph cannot see tray-only strings in the swapped transport.
export const TRAY_MOCK_MESSAGE_PREFIX = 'tray.demo';

export const STARTUP = {
  /*
   * Command errors arrive from Rust as `{ key, params }`, and any command,
   * including one a lazy view sends, reports through the startup toast stack.
   * The namespace ships at startup by default. A command with only lazy
   * callers can register its key with them (`LAZY_COMMAND_KEYS`).
   */
  prefixes: ['backend'],
  /** Rust trees whose key literals (`"mail.foo"`, `"errors.x.{}"`) ship at startup. */
  rustSources: ['src-tauri/src', 'crates/satchel-core/src'],
};

const settings = (/** @type {string[]} */ ...names) => names.map((name) => `src/components/settings/${name}.vue`);
const ONBOARDING = 'src/components/onboarding/OnboardingFlow.vue';
const ACCOUNT_SETUP = [ONBOARDING, ...settings('AccountDetail')];
const CONNECTION_FORMS = settings('AccountDetail', 'AccountSecuritySettings');
const SERVER_RULES = settings('ServerRulesSettings', 'ApiServerRules', 'VacationSettings', 'RuleBuilder');
/** The queue's own server-rule sync reports into these lists. */
const SERVER_RULES_QUEUE = [...SERVER_RULES, 'src/components/layout/SyncFailures.vue', 'src/views/OutboxView.vue'];
const BACKUP = settings('BackupExport');
const PGP_KEYS = settings('PgpKeysSettings');
const PGP_UNLOCK = [...PGP_KEYS, 'src/composables/useMessageSecurityActions.ts'];
const SIGNATURE_FORMS = [ONBOARDING, ...settings('SignaturesEditor')];
const TASK_WRITES = [
  'src/components/tasks/TaskEditorDialog.vue',
  'src/components/tasks/TasksSidebar.vue',
  'src/components/tasks/taskActions.ts',
  'src/views/TasksView.vue',
];

/** @param {string | string[]} owners @param {string[]} names */
const owned = (owners, ...names) => Object.fromEntries(names.map((name) => [`backend.errors.${name}`, owners]));

/** Command errors whose callers load their own catalogue before invoking them.
 * An owner is a module that sends such a command or shows its stored failure;
 * list every one, since the key ships only with them. A key any startup or
 * background path can report stays out of this table.
 * @type {Record<string, string | string[]>}
 */
export const LAZY_COMMAND_KEYS = {
  'backend.errors.archiveUnreadable': 'src/components/mail/ArchivePreview.vue',
  'backend.errors.archiveEntryEncrypted': 'src/components/mail/ArchivePreview.vue',
  'backend.errors.archiveEntryTooLarge': 'src/components/mail/ArchivePreview.vue',
  'backend.errors.archiveEntryUnsupported': 'src/components/mail/ArchivePreview.vue',
  'backend.errors.outboxMailCannotBeRequeued': 'src/views/OutboxView.vue',
  // Only the calendar's own writes can fail with these.
  'backend.errors.calendarOccurrenceInvalid': 'src/views/CalendarView.vue',
  'backend.errors.calendarScopeRequired': 'src/views/CalendarView.vue',
  'backend.errors.calendarSplitPending': 'src/views/CalendarView.vue',
  'backend.errors.calendarSplitAttention': 'src/views/CalendarView.vue',
  'backend.errors.calendarSeriesLocked': 'src/views/CalendarView.vue',
  'backend.errors.calendarRecurrenceInvalid': 'src/views/CalendarView.vue',
  'backend.errors.calendarReminderInvalid': 'src/views/CalendarView.vue',
  'backend.errors.calendarReminderOutlookLimit': 'src/views/CalendarView.vue',
  'backend.errors.calendarReminderGoogleLimit': 'src/views/CalendarView.vue',
  'backend.errors.notificationSettingsUnavailable': 'src/components/settings/CalendarSettings.vue',
  'backend.errors.exactAlarmSettingsUnavailable': 'src/components/settings/CalendarSettings.vue',
  'backend.errors.calendarTimeZoneInvalid': 'src/views/CalendarView.vue',
  'backend.errors.googleCalendarWriteAccessMissing': 'src/views/CalendarView.vue',
  'backend.errors.googleEventChangedRemotely': 'src/views/CalendarView.vue',
  'backend.errors.calendarEventReadOnly': 'src/views/CalendarView.vue',
  'backend.errors.calendarRichDescriptionReadOnly': 'src/views/CalendarView.vue',
  // Raised only by a dialog's own command; the queue and OAuth recovery keys stay in startup.
  'backend.errors.contactExportFormatInvalid': 'src/components/contacts/ContactTransferDialog.vue',
  'backend.errors.contactEmpty': 'src/components/contacts/ContactEditorDialog.vue',
  'backend.errors.contactEmailInUse': 'src/components/contacts/ContactEditorDialog.vue',
  'backend.errors.contactGraphEmailLimit': 'src/components/contacts/ContactEditorDialog.vue',
  'backend.errors.contactGraphAddressLimit': 'src/components/contacts/ContactEditorDialog.vue',
  'backend.errors.contactBelongsToCard': 'src/views/ContactsView.vue',
  'backend.errors.contactCreateUncertain': 'src/views/ContactsView.vue',
  'backend.errors.contactChangedMeanwhile': 'src/components/contacts/ContactEditorDialog.vue',
  'backend.errors.contactGroupName': 'src/components/contacts/ContactGroupsDialog.vue',
  'backend.errors.contactGroupMissing': 'src/components/contacts/ContactGroupsDialog.vue',
  'backend.errors.contactGroupReadOnly': ['src/components/contacts/ContactGroupsDialog.vue', 'src/components/contacts/ContactEditorDialog.vue'],
  'backend.errors.contactGroupConflict': 'src/components/contacts/ContactGroupsDialog.vue',
  'backend.errors.contactGroupFailed': 'src/components/contacts/ContactGroupsDialog.vue',
  // Server rules and automatic replies use the same provider grant.
  ...owned(settings('ApiServerRules', 'VacationSettings'), 'oauthRulesPermissionRequired'),
  ...owned(settings('ApiServerRules'), 'serverRules.noConflict',
    'serverRules.forwardHeld', 'serverRules.forwardRefused'),
  ...owned(settings('RuleBuilder'), 'serverRules.forwardChanged'),
  ...owned(SERVER_RULES_QUEUE, 'serverRules.changed', 'serverRules.remoteRejected', 'serverRules.scopeMissing',
    'serverRules.syncFailed', 'serverRules.unsupported'),
  ...owned(SERVER_RULES, 'serverRules.authFailed', 'serverRules.consentNeeded', 'serverRules.gmailMatchingUnconfirmed',
    'serverRules.hostUnconfirmed', 'serverRules.includeUnavailable', 'serverRules.invalidChoice', 'serverRules.invalidHost', 'serverRules.invalidPort',
    'serverRules.invalidTls', 'serverRules.nameTaken', 'serverRules.noMechanism', 'serverRules.notConfigured',
    'serverRules.persistence', 'serverRules.protocol', 'serverRules.quota', 'serverRules.refused', 'serverRules.scriptChanged', 'serverRules.tls',
    'serverRules.turnOffFirst', 'serverRules.unreachable', 'serverRules.unverified', 'serverRules.vacationUnsupported'),
  ...owned(settings('VacationSettings'), 'vacationPersistenceFailed', 'vacationRemoteUpdateFailed',
    'vacationInvalidDateTime', 'vacationInvalidWindowOrder', 'vacationOutlookWindowRequired',
    'vacationPermissionRequired', 'vacationUnsupportedProvider'),
  ...owned(ACCOUNT_SETUP, 'accountPasswordRequired', 'accountPasswordUnavailable', 'groupwareCredentialsRejected',
    'imapConnectionFailed', 'imapCredentialsRejected', 'imapPresetLoginRejected', 'serverHostAndPortRequired'),
  ...owned(CONNECTION_FORMS, 'connectionSecurityCheckFailed', 'passwordCheckFailed'),
  ...owned([...CONNECTION_FORMS, ...SERVER_RULES], 'accountHasNoPassword', 'accountNotImap'),
  ...owned(BACKUP, 'backupPassphraseOrAcknowledgementRequired', 'backupPassphraseRejected', 'backupPassphraseRequired',
    'backupPassphraseTooShort', 'backupPublicationFailed', 'exportMailboxChanged', 'importAccountConfigRejected',
    'importCancelled',
    'restoreActiveKeyChanged', 'restoreAdoptKeyRequired',
    'restoreAdoptPlainKeyRequired', 'restoreDatabaseInvalid', 'restoreKeyMismatch', 'restoreKeyUnavailable',
    'restoreSchemaTooNew', 'restoreSearchIndexInvalid', 'restoreStagingChanged'),
  ...owned(PGP_KEYS, 'pgpEmailInvalid', 'pgpKeyBlockInvalid', 'pgpKeyNotForAddress', 'pgpNameRequired',
    'pgpNoKeyBlocks', 'pgpPassphraseRequired'),
  ...owned(PGP_UNLOCK, 'pgpKeyNotFound', 'pgpNoPrivateKeys', 'pgpPrivateKeyRequired', 'pgpStoredPassphraseRejected'),
  ...owned([...PGP_UNLOCK, 'src/components/chats/ChatConversation.vue'], 'pgpPassphraseMismatch'),
  ...owned(SIGNATURE_FORMS, 'signatureAssetContentIdDuplicate', 'signatureAssetContentInvalid',
    'signatureAssetIdentityInvalid', 'signatureAssetMimeInvalid', 'signatureAssetTooLarge', 'signatureAssetsTooLarge',
    'signatureIdentityEmailInvalid', 'signatureIdentityNotOwned'),
  // Reading tasks happens on every start; only writes can fail with these.
  ...owned(TASK_WRITES, 'taskChanged', 'taskCompletedInvalid', 'taskDueInvalid', 'taskListNameRequired',
    'taskListNotLocal', 'taskListReadOnly', 'taskNotFound', 'taskPriorityInvalid', 'taskReminderInvalid',
    'taskTitleRequired'),
  ...owned('src/composables/useAvailability.ts', 'availabilityDurationInvalid', 'availabilityRangeInvalid',
    'availabilityTimeZoneInvalid', 'availabilityWorkingHoursInvalid'),
  ...owned('src/stores/sweepRules.ts', 'senderSweepActionInvalid', 'senderSweepFolderInvalid',
    'senderSweepRuleNotFound', 'senderSweepTrashNeedsAge'),
  // A consent that adds access; the plain sign-in (banner, transfer) never raises it.
  ...owned([...settings('PermissionHint', 'ApiServerRules', 'GoogleConnections'), 'src/components/onboarding/AlsoConnectStep.vue',
    'src/views/CalendarView.vue', 'src/stores/contactCards.ts'], 'oauthRefreshTokenMissing'),
  ...owned(settings('AccountTransfer'), 'accountTransfer', 'transferSignIn'),
  ...owned(settings('DiagnosticsPane'), 'logsFolderUnavailable'),
  ...owned(settings('InlineImageBackfill'), 'inlineBackfillAlreadyRunning'),
  ...owned(settings('PluginManager'), 'pluginPermissionPersistenceFailed', 'pluginsFolderUnavailable'),
  'backend.errors.webhookEventInvalid': 'src/components/settings/WebhooksEditor.vue',
  'backend.errors.webhookFilterInvalid': 'src/components/settings/WebhooksEditor.vue',
  'backend.errors.webhookNameInvalid': 'src/components/settings/WebhooksEditor.vue',
  'backend.errors.webhookPersistenceFailed': 'src/components/settings/WebhooksEditor.vue',
  'backend.errors.webhookTestConnect': 'src/components/settings/WebhooksEditor.vue',
  'backend.errors.webhookTestFailed': 'src/components/settings/WebhooksEditor.vue',
  'backend.errors.webhookTestRejected': 'src/components/settings/WebhooksEditor.vue',
  'backend.errors.webhookTestTimeout': 'src/components/settings/WebhooksEditor.vue',
  'backend.errors.webhookUrlInvalid': 'src/components/settings/WebhooksEditor.vue',
};

/** @type {Map<string, string[]>} */
const KEYS_BY_OWNER = new Map();
for (const [key, owners] of Object.entries(LAZY_COMMAND_KEYS)) {
  for (const owner of [owners].flat()) KEYS_BY_OWNER.set(owner, [...(KEYS_BY_OWNER.get(owner) ?? []), key]);
}

/**
 * Call sites whose key has no literal head. Each needs an explicit home:
 * list the file with the key prefixes it can produce; those prefixes ship at
 * startup. Prefer rewriting the call so the key starts with a literal.
 *
 * @type {Record<string, string[]>}
 */
export const UNANCHORED_KEYS = {};

/**
 * Files whose key-shaped literals are not message keys handed to `t()`. Only
 * their `t('…')` calls count. Each entry says why.
 *
 * @type {Record<string, string>}
 */
export const NOT_KEYS = {
  // Section prefixes for the settings search, matched against the parts it
  // imports itself; listing them would put every settings string in the
  // sidebar's chunk.
  'src/components/settings/settingsSearch.ts': 'search index prefixes, read from the parts directly',
};

/**
 * Lazy components that mount on every start, before anyone clicks: the
 * sidebar's account rows and agenda, the connection banner, and the phone's
 * sync line and compose button. Their keys ship in startup. The raw-key crawl
 * (`tests/i18n-chunks.pw.ts`) fails when a cold start requests a chunk that is
 * not in `IDLE_PREFETCH` or explained there, which is how this list stays true.
 */
export const FIRST_PAINT = [
  'src/components/layout/ConnectionBanner.vue',
  'src/components/layout/SidebarAccounts.vue',
  'src/components/layout/SidebarAgenda.vue',
  'src/components/layout/ShellStatusChip.vue',
  'src/components/layout/ComposeFab.vue',
  // Inbox section whenever new senders wait; lazy for its spoofing table, not its strings.
  'src/components/mail/ThreadListNewSenders.vue',
];

/**
 * Lazy code `bootstrap.ts` warms once the Inbox is usable (reader and command
 * palette, the two most common first actions). Their chunks load then, with
 * the code, after the first frame; `check-entry-bundles.mjs` reports them as
 * "after idle prefetch".
 */
export const IDLE_PREFETCH = [
  'src/components/mail/ThreadView.vue',
  'src/components/navigation/OmniSearch.vue',
];

const SRC = path.join(repoRoot, 'src');

/** @param {string} rel */
const abs = (rel) => path.join(repoRoot, rel);

/**
 * The keys a module can hand to `t()`: its mentions, or only its `t('…')`
 * calls for files in `NOT_KEYS`.
 *
 * @param {string} file absolute path
 * @param {ReturnType<typeof keyIndex>} index
 * @returns {Iterable<string>}
 */
export function moduleKeys(file, index) {
  const relative = repoRelative(file);
  const mentioned = relative in NOT_KEYS
    ? [...messageKeys([file])].flatMap((key) => index.expand(key, false))
    : keyMentions(file, index);
  const keys = [...mentioned].filter((key) => !(key in LAZY_COMMAND_KEYS));
  for (const key of KEYS_BY_OWNER.get(relative) ?? []) if (index.has(key)) keys.push(key);
  return keys;
}

/** @param {string} file absolute path of a boundary module */
export function chunkId(file) {
  return path.relative(SRC, file).replace(/\.(vue|ts)$/, '').split(path.sep).join('.');
}

/** @param {string} dir @returns {string[]} */
function rustFiles(dir) {
  /** @type {string[]} */
  const out = [];
  for (const name of readdirSync(dir)) {
    const full = path.join(dir, name);
    if (statSync(full).isDirectory()) out.push(...rustFiles(full));
    else if (name.endsWith('.rs')) out.push(full);
  }
  return out;
}

const RUST_KEY_RE = /"([a-z][A-Za-z0-9_-]*(?:\.[A-Za-z0-9_-]+)+\.?)(?:"|(\{))/g;

/** @param {ReturnType<typeof keyIndex>} index */
function rustKeys(index) {
  /** @type {Set<string>} */
  const keys = new Set();
  for (const dir of STARTUP.rustSources) {
    for (const file of rustFiles(abs(dir))) {
      for (const match of readFileSync(file, 'utf8').matchAll(RUST_KEY_RE)) {
        const literal = match[1];
        const open = match[2] !== undefined || literal.endsWith('.');
        for (const key of index.expand(literal, open)) keys.add(key);
      }
    }
  }
  return keys;
}

/**
 * @param {string[]} entries absolute paths
 * @returns {{ modules: Set<string>, importers: Map<string, Set<string>> }}
 */
function windowGraph(entries) {
  /** @type {Set<string>} */
  const modules = new Set();
  /** @type {Map<string, Set<string>>} */
  const importers = new Map();
  const queue = [...entries];
  while (queue.length) {
    const file = /** @type {string} */ (queue.pop());
    if (modules.has(file)) continue;
    modules.add(file);
    const edges = moduleEdges(file);
    for (const next of edges.static) queue.push(next);
    for (const next of edges.dynamic) {
      if (!importers.has(next)) importers.set(next, new Set());
      /** @type {Set<string>} */ (importers.get(next)).add(file);
      queue.push(next);
    }
  }
  return { modules, importers };
}

/**
 * @typedef {{ id: string, file: string, keys: string[] }} Chunk
 * @typedef {{
 *   startupKeys: string[],
 *   startupModules: Set<string>,
 *   modules: Set<string>,
 *   chunks: Map<string, Chunk>,
 *   closures: Map<string, Set<string>>,
 *   unmentioned: string[],
 * }} Split
 */

/**
 * @param {Iterable<string>} allKeys every key of the full catalogue
 * @param {{ startupRoots?: string[] }} [options] extra modules that load at
 *   startup, repo-relative; `dev:mock` passes the mock transport, which Vite
 *   swaps in for `services/backend/transport.ts`.
 * @returns {Split}
 */
export function computeSplit(allKeys, options = {}) {
  const keys = [...allKeys];
  const index = keyIndex(keys);
  /** @param {Iterable<string>} files */
  const mentions = (files) => {
    /** @type {Set<string>} */
    const out = new Set();
    for (const file of files) for (const key of moduleKeys(file, index)) out.add(key);
    return out;
  };

  const roots = [MAIN_ENTRY, ...(options.startupRoots ?? [])].map(abs);
  const { modules, importers } = windowGraph(roots);
  const startupModules = staticClosure(roots);
  const mainMentions = mentions(modules);
  const elsewhere = mentions([...windowGraph(OTHER_ENTRIES.map(abs)).modules]);
  for (const key of index.expand(TRAY_MOCK_MESSAGE_PREFIX, false)) elsewhere.add(key);

  const startup = mentions(startupModules);
  const rust = rustKeys(index);
  const unmentioned = [];
  for (const key of keys) {
    if (!(key in LAZY_COMMAND_KEYS) && (
      rust.has(key) || STARTUP.prefixes.some((prefix) => key === prefix || key.startsWith(`${prefix}.`))
    )) startup.add(key);
    if (!mainMentions.has(key) && !elsewhere.has(key)) {
      unmentioned.push(key);
      startup.add(key);
    }
  }
  for (const prefixes of Object.values(UNANCHORED_KEYS)) {
    for (const prefix of prefixes) for (const key of index.expand(prefix, true)) startup.add(key);
  }

  for (const file of FIRST_PAINT) {
    const boundary = abs(file);
    if (!importers.has(boundary)) throw new Error(`FIRST_PAINT names no dynamic import: ${file}`);
    for (const key of mentions(staticClosure([boundary]))) startup.add(key);
  }

  /** @type {Map<string, Set<string>>} */
  const closures = new Map();
  /** @type {Map<string, Chunk>} */
  const chunks = new Map();
  for (const boundary of importers.keys()) {
    const closure = staticClosure([boundary]);
    closures.set(boundary, closure);
    const own = [...mentions(closure)].filter((key) => !startup.has(key)).sort();
    chunks.set(boundary, { id: chunkId(boundary), file: boundary, keys: own });
  }

  return {
    startupKeys: [...startup].filter((key) => index.has(key)).sort(),
    startupModules,
    modules,
    chunks,
    closures,
    unmentioned: unmentioned.sort(),
  };
}

/** A call of `t`, `tc`, `te` or `$t`, bare or as a method (`i18n.global.t(`). */
const KEY_CALL_RE = /(?:\$t|(?<![\w$])(?:t|tc|te))\(/g;
/** A key head: at least one segment and a dot, e.g. `thread.state.`. */
const KEY_HEAD_RE = /^[a-z][A-Za-z0-9_-]*\./;

/**
 * The first argument of a call whose `(` ends at `start`, as source text.
 *
 * @param {string} source
 * @param {number} start
 */
function firstArgument(source, start) {
  let depth = 0;
  let index = start;
  while (index < source.length) {
    const char = source[index];
    if (char === '"' || char === "'") {
      index += 1;
      while (index < source.length && source[index] !== char) index += source[index] === '\\' ? 2 : 1;
      index += 1;
      continue;
    }
    if (char === '`') {
      index = templateEnd(source, index) + 1;
      continue;
    }
    if ('([{'.includes(char)) depth += 1;
    else if (')]}'.includes(char)) {
      if (depth === 0) break;
      depth -= 1;
    } else if (char === ',' && depth === 0) break;
    index += 1;
  }
  return source.slice(start, index).trim();
}

/** @param {string} source @param {number} open index of the opening backtick */
function templateEnd(source, open) {
  let index = open + 1;
  let depth = 0;
  while (index < source.length) {
    const char = source[index];
    if (char === '\\') index += 2;
    else if (char === '$' && source[index + 1] === '{') { depth += 1; index += 2; }
    else if (char === '}' && depth > 0) { depth -= 1; index += 1; }
    else if (char === '`' && depth === 0) return index;
    else index += 1;
  }
  return index;
}

/**
 * Why a key argument hides its text from the analysis, or null when it does
 * not. A string literal or a template with a literal head names the key
 * itself. An identifier, member, table lookup, helper call or ternary carries
 * a literal written somewhere else, where the mention scan finds it. What is
 * left is a key assembled here from parts that are not a head: `p + '.title'`,
 * `` `${p}.title` ``, `[p, 'title'].join('.')`.
 *
 * @param {string} argument
 * @returns {string | null}
 */
export function unanchoredReason(argument) {
  let index = 0;
  while (index < argument.length) {
    const char = argument[index];
    if (char === '"' || char === "'") {
      index += 1;
      while (index < argument.length && argument[index] !== char) index += argument[index] === '\\' ? 2 : 1;
      index += 1;
      continue;
    }
    if (char === '`') {
      const end = templateEnd(argument, index);
      const body = argument.slice(index + 1, end);
      if (body.includes('${') && !KEY_HEAD_RE.test(body)) return 'template without a literal key head';
      index = end + 1;
      continue;
    }
    if (char === '+' && argument[index + 1] !== '+' && argument[index - 1] !== '+') return 'key built with + (write a template with a literal head instead)';
    if (char === '.' && /^\.(?:join|concat)\(/.test(argument.slice(index))) return 'key built with join/concat (write a template with a literal head instead)';
    index += 1;
  }
  return null;
}

/**
 * `t()` calls whose key the analysis cannot place: see `unanchoredReason`.
 * Files listed in `UNANCHORED_KEYS` are accepted, since their prefixes ship
 * at startup.
 *
 * @param {Iterable<string>} files absolute paths
 * @returns {string[]} `path:line: reason` of each offending call
 */
export function unanchoredKeyCalls(files) {
  /** @type {string[]} */
  const findings = [];
  for (const file of files) {
    const rel = repoRelative(file);
    if (rel in UNANCHORED_KEYS) continue;
    const source = readFileSync(file, 'utf8');
    for (const match of source.matchAll(KEY_CALL_RE)) {
      const start = /** @type {number} */ (match.index) + match[0].length;
      const reason = unanchoredReason(firstArgument(source, start));
      if (!reason) continue;
      const line = source.slice(0, match.index).split('\n').length;
      findings.push(`${rel}:${line}: ${reason}`);
    }
  }
  return findings;
}

if (process.argv[1] && import.meta.url === `file://${process.argv[1]}`) {
  // The generated full catalogue; importing i18n-merge here would be circular.
  const en = JSON.parse(readFileSync(abs('src/i18n/en.json'), 'utf8'));
  /** @param {unknown} value @param {string[]} trail @returns {string[]} */
  const leaves = (value, trail = []) => (typeof value === 'object' && value !== null
    ? Object.entries(value).flatMap(([key, child]) => leaves(child, [...trail, key]))
    : [trail.join('.')]);
  const split = computeSplit(leaves(en));
  process.stdout.write(`startup: ${split.startupKeys.length} keys (${split.startupModules.size} modules)\n`);
  const rows = [...split.chunks.values()].filter((chunk) => chunk.keys.length).sort((a, b) => b.keys.length - a.keys.length);
  for (const chunk of rows) process.stdout.write(`${chunk.keys.length}\t${chunk.id}\n`);
}
