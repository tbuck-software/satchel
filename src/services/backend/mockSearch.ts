import type { Message, Thread } from '@/types/mail';

/*
 * The mock backend's search language. It mirrors `parse_search_query` and
 * `search_expr.rs` in satchel-core: operators, `OR`, groups and negation.
 */

export interface MockSearchWarning { operator: string; value: string }
export interface MockSearchBranch {
  text: string[];
  excluded: string[];
  ops: Array<{ operator: string; value: string }>;
}
export interface MockSearchPlan { branches: MockSearchBranch[]; warnings: MockSearchWarning[] }
export interface MockSearchContext {
  message: Message;
  thread: Thread;
  /** Address and display name of the message's account, lowercased. */
  accountText: string;
  inWorkflowFilter: (state: string, filter: string) => boolean;
}

const MAX_BRANCHES = 16;
const WORKFLOW_IN = ['inbox', 'todo', 'waiting', 'aside', 'done', 'snoozed', 'later'];
const FOLDER_IN = ['sent', 'drafts', 'trash', 'archive', 'spam'];
const DAY_MS = 86_400_000;

type Tok = { kind: 'atom'; value: string } | { kind: 'or' } | { kind: 'open'; negated: boolean } | { kind: 'close' };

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
    while (depth > closes && rest.endsWith(')') && !rest.endsWith('")')) { rest = rest.slice(0, -1); closes += 1; }
    if (rest) out.push({ kind: 'atom', value: rest });
    for (; closes > 0; closes -= 1) { out.push({ kind: 'close' }); depth -= 1; }
  }
  return out;
}

function expand(raw: string, warnings: MockSearchWarning[]): string[] {
  const tokens = lex(raw);
  if (!tokens.some((tok) => tok.kind === 'or' || tok.kind === 'open')) return [raw];
  let pos = 0;
  const warn = (value: string) => {
    if (!warnings.some((entry) => entry.value === value)) warnings.push({ operator: 'or', value });
  };
  const parseOr = (): string[][] => {
    let branches: string[][] = [];
    for (;;) {
      branches = branches.concat(parseAnd());
      if (tokens[pos]?.kind === 'or') pos += 1; else break;
    }
    branches = branches.filter((conj) => conj.length > 0);
    if (branches.length > MAX_BRANCHES) { branches = branches.slice(0, MAX_BRANCHES); warn('too_complex'); }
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
      let inner = parseOr();
      if (tokens[pos]?.kind === 'close') pos += 1;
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
  return (branches.length ? branches : [[]]).map((conj) => conj.join(' '));
}

function parseSize(raw: string): number | null {
  const match = raw.trim().toLowerCase().replace(/b$/, '').match(/^(\d+(?:\.\d+)?)([kmg]?)$/);
  if (!match) return null;
  return Math.floor(Number(match[1]) * ({ '': 1, k: 1024, m: 1024 ** 2, g: 1024 ** 3 }[match[2] as '' | 'k' | 'm' | 'g']));
}

function relativeDay(value: string): string | null {
  const match = value.match(/^(\d+)([dwmy])$/);
  if (!match) return null;
  const days = Number(match[1]) * { d: 1, w: 7, m: 30, y: 365 }[match[2] as 'd' | 'w' | 'm' | 'y'];
  return new Date(Date.now() - days * DAY_MS).toISOString().slice(0, 10);
}

function parseBranch(raw: string, warnings: MockSearchWarning[]): MockSearchBranch {
  const branch: MockSearchBranch = { text: [], excluded: [], ops: [] };
  const warn = (operator: string, value: string) => {
    if (!warnings.some((entry) => entry.operator === operator && entry.value === value)) warnings.push({ operator, value });
  };
  for (const token of words(raw.toLowerCase())) {
    if (token.startsWith('-')) {
      const value = token.slice(1).replaceAll('"', '');
      if (value) branch.excluded.push(value);
      continue;
    }
    const colon = token.indexOf(':');
    const operator = colon < 0 ? '' : token.slice(0, colon);
    const known = ['from', 'to', 'cc', 'subject', 'in', 'is', 'has', 'before', 'after', 'account', 'filename', 'larger', 'smaller', 'newer_than', 'older_than'];
    if (!known.includes(operator)) {
      const value = token.replaceAll('"', '');
      if (value) branch.text.push(value);
      continue;
    }
    let value = token.slice(colon + 1).replaceAll('"', '');
    if (!value) continue;
    let valid = true;
    let key = operator;
    if (operator === 'in') valid = [...WORKFLOW_IN, ...FOLDER_IN].includes(value);
    if (operator === 'is') valid = ['unread', 'read', 'starred', 'flagged', 'done', 'snoozed'].includes(value);
    if (operator === 'has') valid = value === 'attachment';
    if (operator === 'before' || operator === 'after') {
      const day = relativeDay(value) ?? (Number.isFinite(Date.parse(value)) ? new Date(Date.parse(value)).toISOString().slice(0, 10) : null);
      valid = day !== null;
      if (day) value = day;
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
    if (valid) branch.ops.push({ operator: key, value });
    else warn(operator, token.slice(colon + 1).replaceAll('"', ''));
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

/** Stand-in for the stored message size: body plus attachments. */
function messageSize(message: Message): number {
  return message.bodyText.length + message.attachments.reduce((sum, att) => sum + att.size, 0);
}

function filenameRegex(pattern: string): RegExp {
  const escaped = pattern.replace(/[.+^${}()|[\]\\]/g, '\\$&');
  return /[*?]/.test(pattern)
    ? new RegExp(`^${escaped.replaceAll('*', '.*').replaceAll('?', '.')}$`, 'i')
    : new RegExp(escaped, 'i');
}

function matchesBranch(branch: MockSearchBranch, ctx: MockSearchContext): boolean {
  const { message, thread } = ctx;
  const text = `${message.subject} ${message.bodyText} ${message.from.name} ${message.from.email}`.toLowerCase();
  if (!branch.text.every((term) => text.includes(term))) return false;
  if (branch.excluded.some((term) => text.includes(term))) return false;
  return branch.ops.every(({ operator, value }) => {
    switch (operator) {
      case 'subject': return message.subject.toLowerCase().includes(value);
      case 'from': return personText(message.from).includes(value);
      case 'to': return message.to.some((person) => personText(person).includes(value));
      case 'cc': return message.cc?.some((person) => personText(person).includes(value)) ?? false;
      case 'account': return ctx.accountText.includes(value);
      case 'filename': return message.attachments.some((att) => filenameRegex(value).test(att.filename));
      case 'larger': return messageSize(message) > Number(value);
      case 'smaller': return messageSize(message) < Number(value);
      case 'is':
        if (value === 'unread') return !message.isRead;
        if (value === 'read') return message.isRead;
        if (value === 'done' || value === 'snoozed') return thread.workflowState === value;
        return thread.isStarred;
      case 'has': return thread.hasAttachments || message.attachments.length > 0;
      case 'in': return WORKFLOW_IN.includes(value)
        ? ctx.inWorkflowFilter(thread.workflowState, value) : thread.mailboxNames.some((name) => name.toLowerCase() === value);
      case 'before': return message.timestamp < value;
      case 'after': return message.timestamp > value;
      default: return true;
    }
  });
}

export function matchesMockSearch(plan: MockSearchPlan, ctx: MockSearchContext): boolean {
  return plan.branches.some((branch) => matchesBranch(branch, ctx));
}
