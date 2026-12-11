import { backendCommandsAvailable, backendGetNotificationPreferences } from '@/services/backend';
import { writeClipboardText } from '@/services/clipboard';
import { useThreadActions } from '@/composables/useThreadActions';
import { useThreadsStore } from '@/stores/threads';

export type OtpCopyOutcome = 'failed' | 'copied' | 'copied_and_archived';

/**
 * Copy a one-time passcode and, when `otp_archive_on_copy` is enabled and the
 * thread is still open, archive it through the standard thread-action path.
 */
export function useOtpCopy() {
  const threadsStore = useThreadsStore();
  const threadActions = useThreadActions();

  async function shouldArchiveOnCopy(): Promise<boolean> {
    if (!backendCommandsAvailable()) return false;
    try {
      const prefs = await backendGetNotificationPreferences();
      return prefs.otp_archive_on_copy;
    } catch {
      return true;
    }
  }

  async function copyOtp(code: string, threadId: string): Promise<OtpCopyOutcome> {
    try {
      await writeClipboardText(code);
    } catch {
      return 'failed';
    }

    const thread = threadsStore.find(threadId);
    const canArchive = thread ? thread.workflowState !== 'done' : false;
    if (canArchive && await shouldArchiveOnCopy()) {
      const archived = await threadActions.archive([threadId]);
      if (archived) return 'copied_and_archived';
    }
    return 'copied';
  }

  return { copyOtp };
}
