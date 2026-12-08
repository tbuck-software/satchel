import { useI18n } from 'vue-i18n';
import { useConfirm } from '@/composables/useConfirm';
import { useToast } from '@/composables/useToast';
import { useContactCardsStore } from '@/stores/contactCards';
import type { BackendContactCard } from '@/types/contacts';
import { cardTitle } from '@/utils/contactCardTitle';
import { backendErrorLabel } from '@/utils/backendErrorLabels';

/**
 * Deleting a card takes the whole person with it, from the provider too. The
 * confirmation says so and names where; a first write to an account asks for
 * its grant in the same step.
 */
export function useContactCardDelete() {
  const { t } = useI18n();
  const { ask } = useConfirm();
  const toast = useToast();
  const cards = useContactCardsStore();

  /** True when the card was deleted (or queued for deletion). */
  async function confirmAndDelete(card: BackendContactCard): Promise<boolean> {
    const destination = card.account_id
      ? cards.destinations.find((item) => item.account_id === card.account_id) ?? null
      : null;
    const needsGrant = !!destination && !destination.can_write;
    const name = cardTitle(card.fields) ?? '';
    let body = card.account_id
      ? t('contacts.profile.deleteCardConfirm', { name, provider: t(`contacts.providers.${card.provider}`) })
      : t('contacts.profile.deleteCardLocal', { name });
    // Google cannot delete against a version: a change made elsewhere moments ago may go with it.
    if (card.account_id && card.provider === 'google') body = `${body} ${t('contacts.profile.deleteGoogleCaveat')}`;
    const confirmed = await ask({
      title: t('contacts.profile.deleteTitle'),
      body: needsGrant ? `${body} ${t('contacts.profile.deleteNeedsPermission', { email: destination.email })}` : body,
      confirmLabel: needsGrant ? t('contacts.profile.allowAndDelete') : t('common.delete'),
      tone: 'danger',
    });
    if (!confirmed) return false;
    try {
      if (needsGrant) await cards.allowWriting(destination.account_id);
      await cards.remove(card.id);
      return true;
    } catch (cause) {
      toast.error(t('contacts.profile.deleteFailed', { error: backendErrorLabel(cause) }));
      return false;
    }
  }

  return { confirmAndDelete };
}
