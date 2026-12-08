import { backendOauthStatus } from '@/services/backend';
import { hasOptionalGrant } from '@/utils/oauthGrants';

/** Whether a Google account has granted Satchel write access to its calendar. */
export async function calendarWriteGranted(accountId: string): Promise<boolean> {
  const status = await backendOauthStatus(accountId);
  return hasOptionalGrant('gmail', 'calendar_write', status.granted_scopes);
}
