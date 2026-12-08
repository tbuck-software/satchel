import type { BackendContactCard, BackendContactGroup } from '@/types/contacts';

/** The route and list key of a group; resource names repeat across accounts. */
export const contactGroupKey = (group: Pick<BackendContactGroup, 'account_id' | 'resource_name'>) =>
  `${group.account_id}|${group.resource_name}`;

export function cardInGroup(card: BackendContactCard, group: BackendContactGroup): boolean {
  return card.account_id === group.account_id && card.fields.groups.includes(group.resource_name);
}

/** Every own group, and one of Google's only when someone is in it. */
export function listedGroups(groups: BackendContactGroup[], cards: BackendContactCard[]): BackendContactGroup[] {
  return groups.filter((group) => !group.system || cards.some((card) => cardInGroup(card, group)));
}
