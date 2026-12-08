/*
 * The search operators the user can type, for the help panel and the
 * suggestions under the search field. The syntax itself lives in
 * satchel-core (`parse_search_query`, `search_expr`); keep the two in step.
 */

export interface SearchOperatorHelp {
  /** What the chip inserts; also what suggestions are matched against. */
  example: string;
  description: string;
}

type Translate = (key: string) => string;

/** Fixed order: sender and recipient first, then content, size, time, logic. */
export function searchOperatorHelp(t: Translate): SearchOperatorHelp[] {
  return [
    { example: 'from:name@example.com', description: t('search.operators.from') },
    { example: 'to:name@example.com', description: t('search.operators.to') },
    { example: 'cc:name@example.com', description: t('search.operators.cc') },
    { example: t('search.hints.subject'), description: t('search.operators.subject') },
    { example: 'in:sent', description: t('search.operators.in') },
    { example: 'account:work', description: t('search.operators.account') },
    { example: 'list:news.example.com', description: t('search.operators.list') },
    { example: 'has:attachment', description: t('search.operators.attachment') },
    { example: 'filename:*.pdf', description: t('search.operators.filename') },
    { example: 'larger:5M', description: t('search.operators.larger') },
    { example: 'smaller:100K', description: t('search.operators.smaller') },
    { example: 'is:unread', description: t('search.operators.is') },
    { example: 'is:starred', description: t('search.operators.starred') },
    { example: 'is:done', description: t('search.operators.done') },
    { example: 'after:7d', description: t('search.operators.after') },
    { example: 'before:2026-01-31', description: t('search.operators.before') },
    { example: 'newer_than:2w', description: t('search.operators.newerThan') },
    { example: 'older_than:1y', description: t('search.operators.olderThan') },
    { example: '-newsletter', description: t('search.operators.exclude') },
    { example: 'from:ann OR from:bob', description: t('search.operators.or') },
    { example: '(invoice OR receipt) is:unread', description: t('search.operators.group') },
  ];
}

/** The completion values behind `is:` and `in:`, offered once the colon is typed. */
const VALUE_COMPLETIONS = [
  'is:unread', 'is:read', 'is:starred', 'is:done', 'is:snoozed',
  'in:inbox', 'in:todo', 'in:waiting', 'in:done', 'in:snoozed', 'in:sent', 'in:drafts', 'in:trash', 'in:archive', 'in:spam',
];

/** The word being typed, when it is the start of an operator. */
export function lastSearchWord(query: string): string {
  if (/\s$/.test(query) || query.includes('"') && query.split('"').length % 2 === 0) return '';
  return query.split(/\s+/).at(-1) ?? '';
}

/**
 * Operators that continue the word at the end of the query. Needs two
 * characters (or a colon) so ordinary typing is not met with noise.
 */
export function operatorSuggestions(query: string, help: SearchOperatorHelp[], limit = 6): string[] {
  const word = lastSearchWord(query);
  if (word.length < 2 && !word.includes(':')) return [];
  const lower = word.toLowerCase();
  const names = help.map((entry) => entry.example).filter((example) => /^[a-z_]+:/.test(example));
  const out: string[] = [];
  for (const candidate of [...names, ...VALUE_COMPLETIONS, 'OR']) {
    const matches = candidate === 'OR' ? lower === 'or' && word !== 'OR' : candidate.toLowerCase().startsWith(lower);
    if (matches && candidate !== word && !out.includes(candidate)) out.push(candidate);
  }
  return out.slice(0, limit);
}

/** Replaces the word being typed with a suggestion. */
export function applyOperatorSuggestion(query: string, suggestion: string): string {
  const word = lastSearchWord(query);
  const head = word ? query.slice(0, query.length - word.length) : query;
  return `${head}${suggestion}`;
}
