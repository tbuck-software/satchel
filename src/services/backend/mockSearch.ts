import type { Message, Thread } from '@/types/mail';

/*
 * The mock backend's search language. It mirrors `search_pred.rs` and
 * `search_expr.rs` in satchel-core: operators (each constraint kept, each
 * negatable), `OR`, groups, and the same limits and fallbacks.
 */

export interface MockSearchWarning { operator: string; value: string }
export interface MockConstraint { negated: boolean; operator: string; value: string }
export interface MockSearchBranch {
  text: string[];
  excluded: string[];
  ops: MockConstraint[];
}
export interface MockSearchPlan { branches: MockSearchBranch[]; warnings: MockSearchWarning[] }
export interface MockSearchContext {
  message: Message;
  thread: Thread;
  /** Address, display name and label of the message's account, lowercased. */
  accountText: string;
  /** The mailing list's id, as the real store would keep it from `List-Id`. */
  listId?: string;
  inWorkflowFilter: (state: string, filter: string) => boolean;
}

const MAX_BRANCHES = 16;
const MAX_DEPTH = 8;
const WORKFLOW_IN = ['inbox', 'todo', 'waiting', 'aside', 'done', 'snoozed', 'later'];
const FOLDER_IN = ['sent', 'drafts', 'trash', 'archive', 'spam'];
const OPERATORS = ['from', 'to', 'cc', 'subject', 'in', 'is', 'has', 'before', 'after', 'account', 'filename', 'list', 'larger', 'smaller', 'newer_than', 'older_than'];
const DAY_MS = 86_400_000;

type Tok = { kind: 'atom'; value: string } | { kind: 'or' } | { kind: 'open'; negated: boolean } | { kind: 'close' } | { kind: 'stray' };

function words(raw: string): string[] {
  const out: string[] = [];
  let current = '';
  let quoted = false;
  for (const ch of raw) {
    if (ch === '"') { quoted = !quoted; current += ch; }
    else if (/\s/.test(ch) && !quoted) { if (current) out.push(current); current = ''; }
    else current += ch;
  }
  if (current) out.push(current);
  return out;
}

function lex(raw: string): Tok[] {
  const out: Tok[] = [];
  let depth = 0;
  for (const word of words(raw)) {
    if (word === 'OR') { out.push({ kind: 'or' }); continue; }
    let rest = word;
    for (;;) {
      const negated = rest.startsWith('-(');
      if (!negated && !rest.startsWith('(')) break;
      out.push({ kind: 'open', negated });
      depth += 1;
      rest = rest.slice(negated ? 2 : 1);
    }
    let closes = 0;
    // An odd number of quotes: the word ends inside a phrase, no `)` closes a group.
    if ((rest.match(/"/g)?.length ?? 0) % 2 === 0) {
      while (depth > closes && rest.endsWith(')')) { rest = rest.slice(0, -1); closes += 1; }
    }
    // A `)` left over right behind a real close, as in `(a OR b))`.
    let strays = 0;
    if (closes > 0 && (rest.match(/"/g)?.length ?? 0) % 2 === 0) {
      while (rest.endsWith(')') && !rest.includes('(')) { rest = rest.slice(0, -1); strays += 1; }
    }
    if (rest) out.push({ kind: 'atom', value: rest });
    for (; closes > 0; closes -= 1) { out.push({ kind: 'close' }); depth -= 1; }
    for (; strays > 0; strays -= 1) out.push({ kind: 'stray' });
  }
  return out;
}

function expand(raw: string, warnings: MockSearchWarning[]): string[] {
  const tokens = lex(raw);
  if (!tokens.some((tok) => tok.kind === 'or' || tok.kind === 'open')) return [raw];
  let pos = 0;
  let depth = 0;
  let unbalanced = false;
  let tooDeep = false;
  const warn = (value: string) => {
    if (!warnings.some((entry) => entry.value === value)) warnings.push({ operator: 'or', value });
  };
  const parseOr = (): string[][] => {
    let branches: string[][] = [];
    for (;;) {
      branches = branches.concat(parseAnd().filter((conj) => conj.length > 0));
      if (branches.length > MAX_BRANCHES) { branches = branches.slice(0, MAX_BRANCHES); warn('too_complex'); }
      if (tokens[pos]?.kind === 'or') pos += 1; else break;
    }
    return branches;
  };
  const negate = (inner: string[][]): string[][] => {
    if (inner.every((conj) => conj.length === 1)) {
      const atoms = inner.map((conj) => conj[0]!.startsWith('-') ? conj[0]!.slice(1) : `-${conj[0]}`);
      return atoms.length ? [atoms] : [];
    }
    warn('negated_group');
    return [];
  };
  const parseAnd = (): string[][] => {
    let acc: string[][] = [[]];
    for (let tok = tokens[pos]; tok && tok.kind !== 'or' && tok.kind !== 'close'; tok = tokens[pos]) {
      pos += 1;
      if (tok.kind === 'atom') { acc = acc.map((conj) => [...conj, tok.value]); continue; }
      if (tok.kind === 'stray') { unbalanced = true; continue; }
      if (depth >= MAX_DEPTH) { tooDeep = true; pos = tokens.length; break; }
      depth += 1;
      let inner = parseOr();
      depth -= 1;
      if (tokens[pos]?.kind === 'close') pos += 1; else unbalanced = true;
      if ((tok as { negated: boolean }).negated) inner = negate(inner);
      if (!inner.length) continue;
      const next: string[][] = [];
      for (const left of acc) for (const right of inner) {
        if (next.length >= MAX_BRANCHES) { warn('too_complex'); break; }
        next.push([...left, ...right]);
      }
      acc = next;
    }
    return acc;
  };
  const branches = parseOr();
  if (unbalanced || tooDeep) {
    warn(tooDeep ? 'too_complex' : 'unbalanced');
    return [tokens.flatMap((tok) => tok.kind === 'atom' ? [tok.value] : []).join(' ')];
  }
  return (branches.length ? branches : [[]]).map((conj) => conj.join(' '));
}

function parseSize(raw: string): number | null {
  const match = raw.trim().toLowerCase().replace(/b$/, '').match(/^(\d+(?:\.\d+)?)([kmg]?)$/);
  if (!match) return null;
  const bytes = Math.floor(Number(match[1]) * ({ '': 1, k: 1024, m: 1024 ** 2, g: 1024 ** 3 }[match[2] as '' | 'k' | 'm' | 'g']));
  return Number.isFinite(bytes) && bytes < 9e15 ? bytes : null;
}

/** A day `YYYY-MM-DD`, or null when the age leaves the calendar. */
function dayOf(ms: number): string | null {
  const date = new Date(ms);
  return Number.isNaN(date.getTime()) || date.getUTCFullYear() < 1 ? null : date.toISOString().slice(0, 10);
}

function relativeDay(value: string): string | null {
  const match = value.match(/^(\d+)([dwmy])$/);
  if (!match) return null;
  const days = Number(match[1]) * { d: 1, w: 7, m: 30, y: 365 }[match[2] as 'd' | 'w' | 'm' | 'y'];
  return dayOf(Date.now() - days * DAY_MS);
}

function parseBranch(raw: string, warnings: MockSearchWarning[]): MockSearchBranch {
  const branch: MockSearchBranch = { text: [], excluded: [], ops: [] };
  const warn = (operator: string, value: string) => {
    if (!warnings.some((entry) => entry.operator === operator && entry.value === value)) warnings.push({ operator, value });
  };
  for (const token of words(raw.toLowerCase())) {
    const negated = token.startsWith('-');
    const body = negated ? token.slice(1) : token;
    if (!body) continue;
    const colon = body.indexOf(':');
    const operator = colon < 0 ? '' : body.slice(0, colon);
    if (!OPERATORS.includes(operator)) {
      const value = body.replaceAll('"', '');
      if (!value) continue;
      (negated ? branch.excluded : branch.text).push(value);
      continue;
    }
    let value = body.slice(colon + 1).replaceAll('"', '');
    if (!value) continue;
    let valid = true;
    let key = operator;
    if (operator === 'in') valid = [...WORKFLOW_IN, ...FOLDER_IN].includes(value);
    if (operator === 'is') valid = ['unread', 'read', 'starred', 'flagged', 'done', 'snoozed'].includes(value);
    if (operator === 'has') valid = value === 'attachment';
    if (operator === 'before' || operator === 'after') {
      const parsed = Date.parse(value);
      // A time of day stays a full timestamp, as the real parser keeps it.
      const timed = value.includes('t') && Number.isFinite(parsed) && parsed % DAY_MS !== 0;
      const day = relativeDay(value) ?? (Number.isFinite(parsed) ? dayOf(parsed) : null);
      valid = day !== null;
      if (day) value = timed ? new Date(parsed).toISOString().replace('.000Z', 'Z') : day;
    }
    if (operator === 'newer_than' || operator === 'older_than') {
      const day = relativeDay(value);
      valid = day !== null;
      if (day) value = day;
      key = operator === 'newer_than' ? 'after' : 'before';
    }
    if (operator === 'larger' || operator === 'smaller') {
      const size = parseSize(value);
      valid = size !== null;
      if (size !== null) value = String(size);
    }
    if (valid) branch.ops.push({ negated, operator: key, value });
    else warn(operator, body.slice(colon + 1).replaceAll('"', ''));
  }
  return branch;
}

export function planMockSearch(query: string): MockSearchPlan {
  const warnings: MockSearchWarning[] = [];
  let branches = expand(query, warnings).map((raw) => parseBranch(raw, warnings));
  if (branches.length > 1) branches = branches.filter((b) => b.text.length || b.ops.length || b.excluded.length);
  return { branches, warnings };
}

/** A lone AND query needs text or an operator; exclusions alone select nothing. */
export function planIsEmpty(plan: MockSearchPlan): boolean {
  if (plan.branches.length === 0) return true;
  return plan.branches.length === 1 && plan.branches[0]!.text.length === 0 && plan.branches[0]!.ops.length === 0;
}

function personText(person: { name: string; email: string }): string {
  return `${person.name} ${person.email}`.toLowerCase();
}

/** The attachments' total; a message without any has no known size. */
function messageSize(message: Message): number | null {
  return message.attachments.length ? message.attachments.reduce((sum, att) => sum + att.size, 0) : null;
}

function filenameRegex(pattern: string): RegExp {
  const escaped = pattern.replace(/[.+^${}()|[\]\\]/g, '\\$&');
  return /[*?]/.test(pattern)
    ? new RegExp(`^${escaped.replaceAll('*', '.*').replaceAll('?', '.')}$`, 'i')
    : new RegExp(escaped, 'i');
}

function matchesOp({ operator, value }: MockConstraint, ctx: MockSearchContext): boolean {
  const { message, thread } = ctx;
  switch (operator) {
    case 'subject': return message.subject.toLowerCase().includes(value);
    case 'from': return personText(message.from).includes(value);
    case 'to': return message.to.some((person) => personText(person).includes(value));
    case 'cc': return message.cc?.some((person) => personText(person).includes(value)) ?? false;
    case 'account': return ctx.accountText.includes(value);
    case 'list': return (ctx.listId ?? '').includes(value);
    case 'filename': return message.attachments.some((att) => filenameRegex(value).test(att.filename));
    case 'larger': { const size = messageSize(message); return size !== null && size > Number(value); }
    case 'smaller': { const size = messageSize(message); return size !== null && size < Number(value); }
    case 'is':
      if (value === 'unread') return !message.isRead;
      if (value === 'read') return message.isRead;
      if (value === 'done' || value === 'snoozed') return thread.workflowState === value;
      return Boolean(thread.isStarred);
    case 'has': return Boolean(thread.hasAttachments) || message.attachments.length > 0;
    case 'in': return WORKFLOW_IN.includes(value)
      ? ctx.inWorkflowFilter(thread.workflowState, value) : thread.mailboxNames.some((name) => name.toLowerCase() === value);
    case 'before': return message.timestamp < value;
    case 'after': return message.timestamp >= value;
    default: return true;
  }
}

function matchesBranch(branch: MockSearchBranch, ctx: MockSearchContext): boolean {
  const { message } = ctx;
  const text = `${message.subject} ${message.bodyText} ${message.from.name} ${message.from.email}`.toLowerCase();
  if (!branch.text.every((term) => text.includes(term))) return false;
  if (branch.excluded.some((term) => text.includes(term))) return false;
  return branch.ops.every((op) => matchesOp(op, ctx) !== op.negated);
}

export function matchesMockSearch(plan: MockSearchPlan, ctx: MockSearchContext): boolean {
  return plan.branches.some((branch) => matchesBranch(branch, ctx));
}

export interface MockRemoteAccount {
  /** Address, display name and label, lowercased. */
  accountText: string;
  provider: 'gmail' | 'outlook';
  /** Satchel's own Done/Snoozed labels hold the workflow state (Gmail only). */
  workflowLabels: boolean;
}

/** Whether the provider can state this condition; mirrors `render_remote`. */
function remoteCan(op: MockConstraint, account: MockRemoteAccount): boolean {
  const { operator, value } = op;
  if (operator === 'before' || operator === 'after') return account.provider === 'gmail' || value.length === 10;
  if (['from', 'to', 'cc', 'subject', 'has', 'filename', 'larger', 'smaller'].includes(operator)) return true;
  if (account.provider !== 'gmail') return false;
  if (operator === 'list') return true;
  if (operator === 'is') return ['unread', 'read', 'starred', 'flagged'].includes(value) || account.workflowLabels;
  if (operator === 'in') return ['inbox', 'sent', 'drafts', 'trash', 'spam'].includes(value)
    || (['done', 'snoozed'].includes(value) && account.workflowLabels);
  return false;
}

/** How the user wrote a condition; mirrors `operator_name`. */
function operatorName({ operator, value }: MockConstraint): string {
  if (operator === 'is') return `is:${value === 'flagged' ? 'starred' : value}`;
  if (operator === 'in') return `in:${value}`;
  return `${operator}:`;
}

export interface MockRemoteSearch {
  /** Null when no request may be sent. */
  plan: MockSearchPlan | null;
  /** Operators the provider cannot check. */
  unsupported: string[];
}

/**
 * The alternatives a provider search would carry for one account. Mirrors
 * `plan_remote_search`: any warning sends nothing, alternatives naming
 * another account or using a condition the provider cannot state are
 * dropped, and exclusions alone select nothing.
 */
export function planMockRemoteSearch(plan: MockSearchPlan, account: MockRemoteAccount): MockRemoteSearch {
  if (plan.warnings.length > 0) return { plan: null, unsupported: [] };
  const branches: MockSearchBranch[] = [];
  const unsupported = new Set<string>();
  for (const branch of plan.branches) {
    const accountOps = branch.ops.filter((op) => op.operator === 'account');
    const rest = branch.ops.filter((op) => op.operator !== 'account');
    if (accountOps.some((op) => account.accountText.includes(op.value) === op.negated)) continue;
    const refused = rest.filter((op) => !remoteCan(op, account));
    refused.forEach((op) => unsupported.add(operatorName(op)));
    if (refused.length) continue;
    const words = branch.text.filter((term) => /[\p{L}\p{N}]/u.test(term));
    if (rest.length === 0 && words.length === 0) continue;
    branches.push({ text: branch.text, excluded: branch.excluded, ops: branch.ops });
  }
  return { plan: branches.length ? { branches, warnings: [] } : null, unsupported: [...unsupported] };
}
