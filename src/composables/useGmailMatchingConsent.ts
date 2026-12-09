import { useI18n } from 'vue-i18n';
import type { BackendApiRulesAccount } from '@/services/backend';
import { backendAcknowledgeGmailMatching } from '@/services/backend/providerRules';
import { useConfirm } from '@/composables/useConfirm';

/**
 * Gmail decides by itself which mail a sender condition matches. Before the
 * first rule goes to a Gmail account the person confirms that once for the
 * account; until then the backend uploads nothing.
 */
export function useGmailMatchingConsent() {
  const { t } = useI18n();
  const { ask } = useConfirm();

  /** True when every given Gmail account is confirmed (asking if needed). */
  async function confirmGmailMatching(accounts: BackendApiRulesAccount[]): Promise<boolean> {
    const pending = accounts.filter((account) => account.provider === 'gmail' && !account.gmail_matching_acknowledged);
    if (pending.length === 0) return true;
    const agreed = await ask({
      title: t('settings.rules.gmailMatching.title'),
      body: t('settings.rules.gmailMatching.body'),
      detail: t('settings.rules.gmailMatching.detail'),
      confirmLabel: t('settings.rules.gmailMatching.confirm'),
    });
    if (!agreed) return false;
    for (const account of pending) await backendAcknowledgeGmailMatching(account.account_id);
    return true;
  }

  return { confirmGmailMatching };
}
