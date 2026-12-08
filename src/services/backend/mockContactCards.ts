/*
 * Mock of the contact-card commands. It follows the Rust rules: one primary
 * address, an address belongs to one card, every card address is a row of the
 * address table, and a provider-backed card needs the write grant. The queue
 * is not simulated, so a write reaches the provider at once (`synced`).
 */
import type {
  BackendContact,
  BackendContactCard,
  BackendContactDestination,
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
  };
}

function label(fields: CardFields): string | null {
  return fields.display_name || [fields.given_name, fields.family_name].filter(Boolean).join(' ') || null;
}

export function createContactCardHandlers(env: ContactCardMockEnv) {
  const cards: BackendContactCard[] = [];
  let sequence = 0;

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

  function link(card: BackendContactCard) {
    const now = new Date().toISOString();
    for (const email of card.fields.emails) {
      const row = env.contacts.find((contact) => contact.email === email.value);
      if (row?.card_id && row.card_id !== card.id) throw new Error('backend.errors.contactEmailInUse');
    }
    const linked = new Set<string>();
    for (const email of card.fields.emails) {
      const row = env.contacts.find((contact) => contact.email === email.value);
      if (row) {
        row.display_name = label(card.fields) ?? row.display_name;
        row.notes = card.fields.notes ?? null;
        row.card_id = card.id;
        row.updated_at = now;
      } else {
        env.contacts.push({
          id: `contact-${email.value}`, email: email.value, display_name: label(card.fields), avatar_url: null,
          avatar_source: null, avatar_locked: 0, avatar_updated_at: null, frequency: 0, last_contacted: null,
          notes: card.fields.notes ?? null, card_id: card.id, created_at: now, updated_at: now,
        });
      }
      linked.add(email.value);
    }
    for (const row of env.contacts) {
      if (row.card_id === card.id && !linked.has(row.email)) row.card_id = null;
    }
  }

  function remove(card: BackendContactCard) {
    for (let index = env.contacts.length - 1; index >= 0; index -= 1) {
      const row = env.contacts[index]!;
      if (row.card_id !== card.id) continue;
      if (row.frequency === 0 && !row.last_contacted) env.contacts.splice(index, 1);
      else row.card_id = null;
    }
    cards.splice(cards.indexOf(card), 1);
  }

  function find(id: string): BackendContactCard {
    const card = cards.find((item) => item.id === id);
    if (!card) throw new Error('backend.errors.contactNotFound');
    return card;
  }

  function save(input: { id?: string | null; account_id?: string | null; fields: CardFields }): BackendContactCard {
    const fields = normalizeCardFields(input.fields);
    if (!label(fields) && !fields.emails.length) throw new Error('backend.errors.contactEmpty');
    const now = new Date().toISOString();
    const existing = input.id ? find(input.id) : null;
    if (existing?.sync_state === 'conflict') throw new Error('backend.errors.contactConflictUnresolved');
    const accountId = existing ? existing.account_id ?? null : input.account_id ?? null;
    let provider = existing?.provider ?? 'local';
    if (accountId) {
      const destination = target(accountId);
      if (!destination) throw new Error('backend.errors.contactAccountUnsupported');
      if (!destination.canWrite) throw new Error(WRITE_KEY);
      provider = destination.provider;
    }
    const card: BackendContactCard = existing ?? {
      id: `card-${++sequence}`, account_id: accountId, provider, fields, sync_state: 'local',
      sync_error: null, conflict: null, created_at: now, updated_at: now,
    };
    const before = { ...card, fields: card.fields };
    card.fields = fields;
    card.updated_at = now;
    card.sync_state = accountId ? 'synced' : 'local';
    try {
      link(card);
    } catch (error) {
      Object.assign(card, before);
      throw error;
    }
    if (!existing) cards.push(card);
    return structuredClone(card);
  }

  return {
    cards,
    save,
    deleteCard: (id: string) => remove(find(id)),
    handlers: {
      list_contact_cards: () => structuredClone(cards),
      list_contact_destinations: (): BackendContactDestination[] => env.accounts().flatMap((account) => {
        const destination = target(account.id);
        return destination
          ? [{ account_id: account.id, email: account.email, provider: destination.provider, can_write: destination.canWrite }]
          : [];
      }),
      save_contact_card: ({ input }: { input?: unknown }) =>
        save(input as { id?: string | null; account_id?: string | null; fields: CardFields }),
      delete_contact_card: ({ id }: { id?: unknown }) => remove(find(String(id))),
      resolve_contact_card_conflict: ({ id }: { id?: unknown }) => structuredClone(find(String(id))),
      retry_contact_card: ({ id }: { id?: unknown }) => structuredClone(find(String(id))),
      choose_open_file: () => '/mock/contacts.vcf',
      choose_save_path: ({ suggestedName }: { suggestedName?: unknown }) => `/mock/${String(suggestedName ?? 'export')}`,
      // The mock has no file system: an import brings two fixed cards.
      import_contacts_vcard: ({ accountId }: { accountId?: unknown }) => {
        const result = { imported: 0, skipped: 0, failed: 0 };
        for (const [name, email] of [['Imported Alex', 'alex.import@example.test'], ['Imported Sam', 'sam.import@example.test']]) {
          try {
            save({
              account_id: accountId ? String(accountId) : null,
              fields: {
                display_name: name, emails: [{ value: email!, kind: 'work', primary: true }],
                phones: [], addresses: [], categories: [],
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
      export_contacts: () => ({ count: cards.length }),
    },
  };
}
