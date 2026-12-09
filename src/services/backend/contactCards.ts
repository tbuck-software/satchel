import { invoke } from './core';
import type {
  BackendContactCard,
  BackendContactCardDetail,
  BackendContactDestination,
  BackendContactGroup,
  BackendContactImportResult,
  CardFields,
} from '@/types/contacts';

export type {
  BackendContactCard,
  BackendContactDestination,
  BackendContactGroup,
  BackendContactImportResult,
  CardAddress,
  CardEmail,
  CardFields,
  CardPhone,
} from '@/types/contacts';

export async function backendListContactCards(): Promise<BackendContactCard[]> {
  return invoke<BackendContactCard[]>('list_contact_cards');
}

/** One card by id with its account's destination, for a profile opened before the list is loaded. */
export async function backendGetContactCard(id: string): Promise<BackendContactCardDetail> {
  return invoke<BackendContactCardDetail>('get_contact_card', { id });
}

/** Accounts that hold contacts, and whether this device may write them. */
export async function backendListContactDestinations(): Promise<BackendContactDestination[]> {
  return invoke<BackendContactDestination[]>('list_contact_destinations');
}

export async function backendSaveContactCard(input: {
  id?: string | null;
  /** Where a new card is created; none keeps it on this device. */
  accountId?: string | null;
  fields: CardFields;
  /** An edit: the groups of `fields` the user changed; the rest keep what the card holds now. */
  changed?: string[] | null;
  /** An edit: the revision the editor opened on, so a card that moved on becomes a conflict. */
  baseRevision?: number | null;
  /** An edit: the server version the editor opened on; a settled write moves only this. */
  baseEtag?: string | null;
}): Promise<BackendContactCard> {
  return invoke<BackendContactCard>('save_contact_card', {
    input: {
      id: input.id ?? null,
      account_id: input.accountId ?? null,
      fields: input.fields,
      changed: input.changed ?? null,
      base_revision: input.baseRevision ?? null,
      base_etag: input.baseEtag ?? null,
    },
  });
}

export async function backendDeleteContactCard(id: string): Promise<void> {
  return invoke<void>('delete_contact_card', { id });
}

/** `revision` is the card as the user saw it; a card that moved on is returned unchanged. */
export async function backendResolveContactCardConflict(
  id: string,
  keepLocal: boolean,
  revision?: number | null,
): Promise<BackendContactCard> {
  return invoke<BackendContactCard>('resolve_contact_card_conflict', { id, keepLocal, revision: revision ?? null });
}

export async function backendRetryContactCard(id: string): Promise<BackendContactCard> {
  return invoke<BackendContactCard>('retry_contact_card', { id });
}

export async function backendListContactGroups(): Promise<BackendContactGroup[]> {
  return invoke<BackendContactGroup[]>('list_contact_groups');
}

export async function backendCreateContactGroup(accountId: string, name: string): Promise<BackendContactGroup> {
  return invoke<BackendContactGroup>('create_contact_group', { accountId, name });
}

export async function backendRenameContactGroup(accountId: string, resourceName: string, name: string, baseEtag: string | null): Promise<BackendContactGroup> {
  return invoke<BackendContactGroup>('rename_contact_group', { accountId, resourceName, name, baseEtag });
}

/** The group's contacts stay. */
export async function backendDeleteContactGroup(accountId: string, resourceName: string): Promise<void> {
  return invoke<void>('delete_contact_group', { accountId, resourceName });
}

export async function backendImportContactsVcard(path: string, accountId?: string | null): Promise<BackendContactImportResult> {
  return invoke<BackendContactImportResult>('import_contacts_vcard', { path, accountId: accountId ?? null });
}

export type ContactExportFormat = 'vcard3' | 'vcard4' | 'csv';

/** `includeCorrespondents` adds a minimal card for every address that was never saved as a contact. */
export async function backendExportContacts(
  path: string,
  format: ContactExportFormat,
  includeCorrespondents = false,
): Promise<{ count: number }> {
  return invoke<{ count: number }>('export_contacts', { path, format, includeCorrespondents });
}
