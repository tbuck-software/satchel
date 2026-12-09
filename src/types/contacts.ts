import type { ContactDto as WireContactDto } from '../services/backend/generated/app/commands/contacts/ContactDto';
import type { OptionalWireFields } from '../services/backend/wireTypes';
export type BackendContact = OptionalWireFields<WireContactDto, 'display_name' | 'avatar_url' | 'avatar_source' | 'avatar_updated_at' | 'last_contacted' | 'notes' | 'card_id'>;

export type { CardAddress } from '../services/backend/generated/core/contact_cards/CardAddress';
export type { CardEmail } from '../services/backend/generated/core/contact_cards/CardEmail';
export type { CardFields } from '../services/backend/generated/core/contact_cards/CardFields';
export type { CardPhone } from '../services/backend/generated/core/contact_cards/CardPhone';
export type { ContactCardDto as BackendContactCard } from '../services/backend/generated/app/commands/contact_cards/ContactCardDto';
export type { ContactCardDetailDto as BackendContactCardDetail } from '../services/backend/generated/app/commands/contact_cards/ContactCardDetailDto';
export type { ContactDestinationDto as BackendContactDestination } from '../services/backend/generated/app/commands/contact_cards/ContactDestinationDto';
export type { ContactGroupDto as BackendContactGroup } from '../services/backend/generated/app/commands/contact_cards/ContactGroupDto';
export type { ContactImportResult as BackendContactImportResult } from '../services/backend/generated/app/commands/contact_cards/ContactImportResult';
