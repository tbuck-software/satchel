/*
 * Mock of the contact-card commands. It follows the Rust rules: one primary
 * address, an address belongs to one card, every card address is a row of the
 * address table, a provider-backed card needs the write grant, and a card's
 * personal note stays on its address rows.
 *
 * The queue is simulated: a provider write stays `pending` for two list reads,
 * then the fake server answers. A name containing `[conflict]`, `[gone]` or
 * `[failed]` makes the first answer a changed-on-server conflict, a
 * deleted-on-server conflict or a rejection; deleting a card named
 * `[changed]` is contested. Each token fires once, so resolving or retrying
 * then succeeds, like the real queue.
 *
 * Like the real model it never merges: a save made on a revision the card has
 * moved on from parks the card as a changed-on-server conflict.
 */
import type {
  BackendContact,
  BackendContactCard,
  BackendContactCardDetail,
  BackendContactDestination,
  BackendContactGroup,
  CardFields,
} from '@/types/contacts';
import { isContactEmail } from '@/utils/contactIdentity';

export interface ContactCardMockEnv {
  contacts: BackendContact[];
  accounts: () => Array<{ id: string; email: string; provider: string }>;
  scopes: (accountId: string) => string[];
}

const GOOGLE_WRITE = 'https://www.googleapis.com/auth/contacts';
const WRITE_KEY = 'backend.errors.contactsWritePermissionRequired';

const clean = (value: string | null | undefined) => value?.trim() || null;
const bare = (scope: string) => scope.slice(scope.lastIndexOf('/') + 1).toLowerCase();

function normalizeKind(kind: string | null | undefined): string | null {
  const value = kind?.trim().toLowerCase();
  if (!value) return null;
  if (value === 'business') return 'work';
  if (value === 'cell') return 'mobile';
  return ['home', 'work', 'mobile', 'fax'].includes(value) ? value : 'other';
}

export function normalizeCardFields(raw: CardFields): CardFields {
  const seen = new Set<string>();
  const emails = raw.emails.flatMap((item) => {
    const value = item.value.trim().toLowerCase();
    if (!isContactEmail(value) || seen.has(value)) return [];
    seen.add(value);
    return [{ value, kind: normalizeKind(item.kind), primary: item.primary }];
  });
  const primary = emails.findIndex((item) => item.primary);
  emails.forEach((item, index) => { item.primary = index === (primary < 0 ? 0 : primary); });
  const categories: string[] = [];
  for (const category of raw.categories.map((value) => value.trim()).filter(Boolean)) {
    if (!categories.some((existing) => existing.toLowerCase() === category.toLowerCase())) categories.push(category);
  }
  return {
    display_name: clean(raw.display_name),
    given_name: clean(raw.given_name),
    family_name: clean(raw.family_name),
    organization: clean(raw.organization),
    job_title: clean(raw.job_title),
    birthday: /^(\d{4}|-)-\d{2}-\d{2}$/.test(raw.birthday ?? '') ? raw.birthday : null,
    notes: clean(raw.notes),
    emails,
    phones: raw.phones.flatMap((phone) => clean(phone.value)
      ? [{ value: phone.value.trim(), kind: normalizeKind(phone.kind) }] : []),
    addresses: raw.addresses
      .map((address) => ({
        kind: normalizeKind(address.kind), street: clean(address.street), city: clean(address.city),
        region: clean(address.region), postal_code: clean(address.postal_code), country: clean(address.country),
      }))
      .filter((address) => address.street || address.city || address.region || address.postal_code || address.country),
    categories,
    groups: [...new Set((raw.groups ?? []).filter(Boolean))].sort(),
  };
}

function label(fields: CardFields): string | null {
  return fields.display_name || [fields.given_name, fields.family_name].filter(Boolean).join(' ') || null;
}

const FAILURE_KEY = 'backend.errors.contactWriteFailed';
const SETTLE_AFTER = 2;

export function createContactCardHandlers(env: ContactCardMockEnv) {
  const cards: BackendContactCard[] = [];
  let sequence = 0;
  /** Writes the fake queue has not answered yet, with the list reads they wait for. */
  const waiting = new Map<string, { op: 'upsert' | 'delete'; ticks: number }>();
  /** Settled writes, each of which gives its card a new etag. */
  let writes = 0;
  /** Cards whose one-off server answer (see the header) has been given. */
  const spent = new Set<string>();
  /** Each Google account's groups, made on first use. */
  const groupsByAccount = new Map<string, BackendContactGroup[]>();

  function groupsOf(accountId: string): BackendContactGroup[] {
    let list = groupsByAccount.get(accountId);
    if (!list) {
      list = [['book-club', 'Book club'], ['team', 'Team'], ['starred', 'Starred']].map(([id, name]) => ({
        account_id: accountId, resource_name: `contactGroups/${id}`, name: name!, system: id === 'starred', etag: `${id}-1`,
      }));
      groupsByAccount.set(accountId, list);
    }
    return list;
  }

  /** The account a group change goes to, with the checks the backend makes first. */
  function groupAccount(accountId: unknown): BackendContactGroup[] {
    const destination = target(String(accountId));
    if (destination?.provider !== 'google') throw new Error('backend.errors.contactAccountUnsupported');
    if (!destination.canWrite) throw new Error(WRITE_KEY);
    return groupsOf(String(accountId));
  }

  function groupName(list: BackendContactGroup[], name: unknown, own?: string): string {
    const value = String(name ?? '').trim();
    if (!value) throw new Error('backend.errors.contactGroupName');
    if (list.some((group) => group.resource_name !== own && group.name.toLowerCase() === value.toLowerCase())) {
      throw new Error('backend.errors.contactGroupConflict');
    }
    return value;
  }

  function userGroup(list: BackendContactGroup[], resourceName: unknown): BackendContactGroup {
    const group = list.find((item) => item.resource_name === resourceName);
    if (!group) throw new Error('backend.errors.contactGroupMissing');
    if (group.system) throw new Error('backend.errors.contactGroupReadOnly');
    return group;
  }

  /** Something happened to the card on the "server": the next edit opened earlier is stale. */
  function touch(card: BackendContactCard) {
    card.revision += 1;
  }

  function target(accountId: string): { provider: string; canWrite: boolean } | null {
    const account = env.accounts().find((item) => item.id === accountId);
    if (!account) return null;
    const scopes = env.scopes(accountId);
    if (account.provider === 'gmail') return { provider: 'google', canWrite: scopes.includes(GOOGLE_WRITE) };
    if (account.provider === 'outlook') {
      return { provider: 'graph', canWrite: scopes.some((scope) => bare(scope) === 'contacts.readwrite') };
    }
    return null;
  }

  /** `known` are the addresses the card held before; only a new one may not belong to another card. */
  function link(card: BackendContactCard, known: string[] = []) {
    const now = new Date().toISOString();
    for (const email of card.fields.emails) {
      const row = env.contacts.find((contact) => contact.email === email.value);
      if (row?.card_id && row.card_id !== card.id && !known.includes(email.value)) {
        throw new Error('backend.errors.contactEmailInUse');
      }
    }
    const linked = new Set<string>();
    for (const email of card.fields.emails) {
      const row = env.contacts.find((contact) => contact.email === email.value);
      if (row?.card_id && row.card_id !== card.id) continue;
      if (row) {
        row.display_name = label(card.fields) ?? (row.card_id === card.id ? null : row.display_name);
        row.card_id = card.id;
        row.updated_at = now;
      } else {
        env.contacts.push({
          id: `contact-${email.value}`, email: email.value, display_name: label(card.fields), avatar_url: null,
          avatar_source: null, avatar_locked: 0, avatar_updated_at: null, frequency: 0, last_contacted: null,
          notes: null, card_id: card.id, created_at: now, updated_at: now,
        });
      }
      linked.add(email.value);
    }
    for (const row of env.contacts) {
      if (row.card_id === card.id && !linked.has(row.email)) row.card_id = null;
    }
  }

  function drop(card: BackendContactCard) {
    waiting.delete(card.id);
    for (let index = env.contacts.length - 1; index >= 0; index -= 1) {
      const row = env.contacts[index]!;
      if (row.card_id !== card.id) continue;
      if (row.frequency === 0 && !row.last_contacted && !row.notes) env.contacts.splice(index, 1);
      else row.card_id = null;
    }
    cards.splice(cards.indexOf(card), 1);
  }

  const hasToken = (card: BackendContactCard, token: string) =>
    !spent.has(card.id) && (card.fields.display_name ?? '').includes(token);

  function serverCopy(card: BackendContactCard) {
    const name = (card.fields.display_name ?? '').replace(/\s*\[\w+\]/g, '');
    return { ...structuredClone(card.fields), display_name: `${name} (server)`, organization: 'Server Corp' };
  }

  /** What the fake server answers to the oldest waiting write of a card. */
  function answer(card: BackendContactCard, op: 'upsert' | 'delete') {
    waiting.delete(card.id);
    if (op === 'delete') {
      if (hasToken(card, '[changed]')) {
        spent.add(card.id);
        card.sync_state = 'conflict';
        card.conflict_kind = 'changed';
        card.conflict = serverCopy(card);
        return;
      }
      drop(card);
      return;
    }
    if (hasToken(card, '[failed]')) {
      spent.add(card.id);
      card.sync_state = 'failed';
      card.sync_error = FAILURE_KEY;
    } else if (hasToken(card, '[gone]')) {
      spent.add(card.id);
      card.sync_state = 'conflict';
      card.conflict_kind = 'deleted';
      card.conflict = null;
    } else if (hasToken(card, '[conflict]')) {
      spent.add(card.id);
      card.sync_state = 'conflict';
      card.conflict_kind = 'changed';
      card.conflict = serverCopy(card);
    } else {
      card.sync_state = 'synced';
      card.etag = `mock-${++writes}`;
    }
  }

  /** One list read passes: writes that have waited long enough are answered. */
  function tick() {
    for (const [id, entry] of waiting) {
      const card = cards.find((item) => item.id === id);
      if (!card) { waiting.delete(id); continue; }
      entry.ticks -= 1;
      if (entry.ticks <= 0) answer(card, entry.op);
    }
  }

  function queue(card: BackendContactCard, op: 'upsert' | 'delete') {
    card.sync_state = 'pending';
    card.sync_error = null;
    card.conflict = null;
    card.conflict_kind = null;
    card.deleting = op === 'delete';
    waiting.set(card.id, { op, ticks: SETTLE_AFTER });
  }

  function remove(card: BackendContactCard) {
    if (!card.account_id) {
      drop(card);
      return;
    }
    queue(card, 'delete');
  }

  function find(id: string): BackendContactCard {
    const card = cards.find((item) => item.id === id);
    if (!card) throw new Error('backend.errors.contactNotFound');
    return card;
  }

  const CHANGE_KEYS = [
    'display_name', 'given_name', 'family_name', 'organization', 'job_title', 'birthday', 'notes',
    'emails', 'phones', 'addresses', 'categories', 'groups',
  ] as const;

  function save(input: {
    id?: string | null;
    account_id?: string | null;
    fields: CardFields;
    changed?: string[] | null;
    base_revision?: number | null;
    base_etag?: string | null;
  }): BackendContactCard {
    const existing = input.id ? find(input.id) : null;
    if (existing?.sync_state === 'conflict') throw new Error('backend.errors.contactConflictUnresolved');
    if (existing?.deleting && existing.sync_state === 'pending') throw new Error('backend.errors.contactNotFound');
    let fields = normalizeCardFields(input.fields);
    if (existing && input.changed) {
      const merged = structuredClone(existing.fields) as Record<string, unknown>;
      for (const key of CHANGE_KEYS) {
        if (input.changed.includes(key)) merged[key] = structuredClone(fields[key]);
      }
      fields = normalizeCardFields(merged as unknown as CardFields);
    }
    // A display name that only joined the name parts follows them.
    if (existing && fields.display_name && fields.display_name === existing.fields.display_name) {
      const joined = (value: CardFields) => label({ ...value, display_name: null });
      if (existing.fields.display_name === joined(existing.fields) && joined(fields) !== joined(existing.fields)) {
        fields.display_name = joined(fields);
      }
    }
    if (!label(fields) && !fields.emails.length) throw new Error('backend.errors.contactEmpty');
    const now = new Date().toISOString();
    const accountId = existing ? existing.account_id ?? null : input.account_id ?? null;
    let provider = existing?.provider ?? 'local';
    if (accountId) {
      const destination = target(accountId);
      if (!destination) throw new Error('backend.errors.contactAccountUnsupported');
      if (!destination.canWrite) throw new Error(WRITE_KEY);
      provider = destination.provider;
    }
    // The user chooses among their own groups; Google's stay as the card holds them.
    if (accountId && provider === 'google') {
      const list = groupsOf(accountId);
      const held = existing?.fields.groups ?? [];
      const own = (name: string) => list.some((group) => group.resource_name === name && !group.system);
      if (fields.groups.some((name) => !held.includes(name) && list.some((group) => group.resource_name === name && group.system))) {
        throw new Error('backend.errors.contactGroupReadOnly');
      }
      fields.groups = [...new Set([...fields.groups.filter(own), ...held.filter((name) => !own(name))])].sort();
    } else {
      fields.groups = [];
    }
    const card: BackendContactCard = existing ?? {
      id: `card-${++sequence}`, account_id: accountId, provider, fields, revision: 1, sync_state: 'local',
      sync_error: null, conflict: null, conflict_kind: null, deleting: false, created_at: now, updated_at: now,
    };
    const stale = !!existing && !!accountId && input.base_revision != null
      && (input.base_revision !== existing.revision || (input.base_etag ?? null) !== (existing.etag ?? null));
    const before = structuredClone(card);
    const server = structuredClone(card.fields);
    card.fields = fields;
    card.updated_at = now;
    card.sync_state = 'local';
    try {
      link(card, existing?.fields.emails.map((item) => item.value) ?? []);
    } catch (error) {
      Object.assign(card, before);
      throw error;
    }
    if (existing) touch(card);
    if (!existing) cards.push(card);
    if (stale) {
      card.sync_state = 'conflict';
      card.conflict_kind = 'changed';
      card.conflict = server;
      waiting.delete(card.id);
    } else if (accountId) {
      queue(card, 'upsert');
    }
    return structuredClone(card);
  }

  function resolve(card: BackendContactCard, keepLocal: boolean, seen?: number | null): BackendContactCard {
    if (card.sync_state !== 'conflict' || (seen != null && seen !== card.revision)) return structuredClone(card);
    const kind = card.conflict_kind;
    const deleting = card.deleting === true;
    const theirs = card.conflict;
    if (keepLocal) {
      touch(card);
      queue(card, deleting ? 'delete' : 'upsert');
    } else if (kind === 'deleted' || (deleting && !theirs)) {
      const copy = structuredClone(card);
      drop(card);
      return copy;
    } else {
      card.fields = theirs ?? card.fields;
      card.conflict = null;
      card.conflict_kind = null;
      card.deleting = false;
      card.sync_state = 'synced';
      touch(card);
      link(card);
    }
    return structuredClone(card);
  }

  return {
    cards,
    save,
    handlers: {
      list_contact_cards: () => {
        tick();
        return structuredClone(cards.filter((card) => !(card.deleting && card.sync_state === 'pending')));
      },
      get_contact_card: ({ id }: { id?: unknown }): BackendContactCardDetail => {
        const card = find(String(id));
        const destination = card.account_id ? target(card.account_id) : null;
        const account = card.account_id ? env.accounts().find((item) => item.id === card.account_id) : null;
        return {
          card: structuredClone(card),
          destination: destination && account
            ? { account_id: account.id, email: account.email, provider: destination.provider, can_write: destination.canWrite }
            : null,
        };
      },
      list_contact_destinations: (): BackendContactDestination[] => env.accounts().flatMap((account) => {
        const destination = target(account.id);
        return destination
          ? [{ account_id: account.id, email: account.email, provider: destination.provider, can_write: destination.canWrite }]
          : [];
      }),
      save_contact_card: ({ input }: { input?: unknown }) =>
        save(input as Parameters<typeof save>[0]),
      delete_contact_card: ({ id }: { id?: unknown }) => {
        const card = find(String(id));
        const destination = card.account_id ? target(card.account_id) : null;
        if (destination && !destination.canWrite) throw new Error(WRITE_KEY);
        if (card.account_id && card.sync_state === 'conflict') throw new Error('backend.errors.contactConflictUnresolved');
        remove(card);
      },
      resolve_contact_card_conflict: ({ id, keepLocal, revision }: { id?: unknown; keepLocal?: unknown; revision?: unknown }) =>
        resolve(find(String(id)), keepLocal === true, typeof revision === 'number' ? revision : null),
      retry_contact_card: ({ id }: { id?: unknown }) => {
        const card = find(String(id));
        if (card.sync_state === 'failed') { touch(card); queue(card, card.deleting ? 'delete' : 'upsert'); }
        return structuredClone(card);
      },
      list_contact_groups: (): BackendContactGroup[] => structuredClone(env.accounts()
        .filter((account) => account.provider === 'gmail')
        .flatMap((account) => groupsOf(account.id))),
      create_contact_group: ({ accountId, name }: { accountId?: unknown; name?: unknown }) => {
        const list = groupAccount(accountId);
        const group = {
          account_id: String(accountId), resource_name: `contactGroups/${++sequence}`,
          name: groupName(list, name), system: false, etag: `mock-${++writes}`,
        };
        list.push(group);
        return structuredClone(group);
      },
      rename_contact_group: ({ accountId, resourceName, name, baseEtag }: { accountId?: unknown; resourceName?: unknown; name?: unknown; baseEtag?: unknown }) => {
        const list = groupAccount(accountId);
        const group = userGroup(list, resourceName);
        if ((group.etag ?? null) !== (baseEtag ?? null)) throw new Error('backend.errors.contactGroupConflict');
        group.name = groupName(list, name, group.resource_name);
        group.etag = `mock-${++writes}`;
        return structuredClone(group);
      },
      delete_contact_group: ({ accountId, resourceName }: { accountId?: unknown; resourceName?: unknown }) => {
        const list = groupAccount(accountId);
        list.splice(list.indexOf(userGroup(list, resourceName)), 1);
        for (const card of cards.filter((item) => item.account_id === accountId)) {
          for (const state of [card.fields, card.conflict]) {
            if (state) state.groups = state.groups.filter((item) => item !== resourceName);
          }
        }
      },
      choose_open_file: () => '/mock/contacts.vcf',
      choose_save_path: ({ suggestedName }: { suggestedName?: unknown }) => `/mock/${String(suggestedName ?? 'export')}`,
      // The mock has no file system: an import brings two fixed cards.
      import_contacts_vcard: ({ accountId }: { accountId?: unknown }) => {
        const result = { imported: 0, skipped: 0, failed: 0, oversized: 0, truncated: false };
        for (const [name, email] of [['Imported Alex', 'alex.import@example.test'], ['Imported Sam', 'sam.import@example.test']]) {
          try {
            save({
              account_id: accountId ? String(accountId) : null,
              fields: {
                display_name: name, emails: [{ value: email!, kind: 'work', primary: true }],
                phones: [], addresses: [], categories: [], groups: [],
              },
            });
            result.imported += 1;
          } catch (error) {
            if (String(error).includes('contactEmailInUse')) result.skipped += 1;
            else throw error;
          }
        }
        return result;
      },
      // Visible cards and, on request, the correspondents that belong to no card.
      export_contacts: ({ includeCorrespondents }: { includeCorrespondents?: unknown } = {}) => ({
        count: cards.filter((card) => !(card.deleting && card.sync_state === 'pending')).length
          + (includeCorrespondents === true ? env.contacts.filter((contact) => !contact.card_id).length : 0),
      }),
    },
  };
}
