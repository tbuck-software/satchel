import { shallowRef } from 'vue';

/*
 * `tldts` carries the public-suffix table — around a third of the viewer
 * window's initial JavaScript, and ~46 KiB gzip the main window used to fetch
 * and parse during startup, because this module sits behind the settings
 * store. It is loaded on first use, or warmed once the app is idle, and until
 * it arrives a display/target mismatch counts as a mismatch: the confirmation
 * prompt, never silent approval.
 */
type SuffixOptions = { allowPrivateDomains: boolean; extractHostname: boolean };
type GetDomain = (host: string, options: SuffixOptions) => string | null;
type ParseHost = (host: string, options: SuffixOptions) => { isIcann: boolean | null; isPrivate: boolean | null };
export type SuffixTable = { getDomain: GetDomain; parseHost: ParseHost };

let table: SuffixTable | null = null;
let publicSuffixTable: Promise<void> | null = null;
/** Reactive, so a view that answered without the table renders again once it is there. */
const tableLoaded = shallowRef(false);
let provisionalAnswers = 0;

/** Starts loading the public-suffix table; resolves once it is usable. */
export function loadPublicSuffixTable(): Promise<void> {
  publicSuffixTable ??= import('tldts').then((module) => {
    table = { getDomain: module.getDomain as GetDomain, parseHost: module.parse as ParseHost };
    tableLoaded.value = true;
  });
  return publicSuffixTable;
}

/** Whether the table is usable. A reactive read: computeds and renders track it. */
export function publicSuffixTableLoaded(): boolean {
  return tableLoaded.value;
}

/**
 * Counts answers given without the table. A caller that caches what it built
 * from assessments compares the count before and after to learn whether the
 * result has to be redone once `publicSuffixTableLoaded()` turns true.
 */
export function provisionalLinkAnswers(): number {
  return provisionalAnswers;
}

/**
 * The table, or null while it is loading. Link assessment asks for it to be
 * loaded; `linkRegistrableDomain` does not, because the settings store
 * normalizes stored hosts with it at startup, and its other callers act on a
 * link that was assessed first.
 */
export function suffixTable(load = true): SuffixTable | null {
  if (tableLoaded.value) return table;
  if (load) void loadPublicSuffixTable();
  provisionalAnswers += 1;
  return null;
}

/**
 * The registrable (eTLD+1) domain of a hostname, the unit an "always open
 * without asking" decision can meaningfully cover: confirming `shop.example.com`
 * stands for `example.com`, because senders rotate subdomains freely. Hosts
 * without a registrable domain — IPs, localhost — fall back to themselves so
 * they stay individually addressable, as does a host the table cannot yet be
 * asked about: a narrower permission than intended, never a wider one.
 */
export function linkRegistrableDomain(hostname: string): string {
  const normalized = hostname.trim().toLowerCase();
  if (!normalized) return '';
  const suffixes = suffixTable(false);
  if (!suffixes) return normalized;
  return suffixes.getDomain(normalized, { allowPrivateDomains: true, extractHostname: false }) ?? normalized;
}
