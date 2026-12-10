import type { FailedSurface, StoreSurface } from '@/composables/useFocusReturn';
import { useToast } from '@/composables/useToast';
import { t } from '@/i18n/runtime';
import { useUiStore } from '@/stores/ui';

/*
 * What a lazy surface does once its chunk failed to load. Loaded with the first
 * failure, so none of it is paid for at startup.
 */

/** Takes the open state back and returns how to ask again. */
const TAKE_BACK: Record<StoreSurface, (ui: ReturnType<typeof useUiStore>) => (() => void) | undefined> = {
  omni(ui) {
    const { omniMode: mode, omniTargetThreadIds: ids, omniReminderChoice: choice } = ui;
    ui.closeOmni();
    return () => {
      if (mode === 'reminder') ui.openReminder(ids, choice);
      else if (mode === 'followUp') ui.openFollowUp(ids);
      else ui.openOmni();
    };
  },
  shortcuts(ui) {
    ui.toggleShortcuts();
    return () => { if (!ui.shortcutsOpen) ui.toggleShortcuts(); };
  },
  settings(ui) {
    const { settingsSection: section, settingsAccount: account } = ui;
    ui.closeSettings();
    return () => ui.openSettings(section ?? undefined, account ?? undefined);
  },
  // First-run onboarding is the same chunk and holds no such state.
  accountSetup(ui) {
    if (!ui.accountSetupOpen) return undefined;
    ui.closeAccountSetup();
    return ui.openAccountSetup;
  },
  mailboxSwitcher(ui) {
    ui.closeMailboxSwitcher();
    return ui.openMailboxSwitcher;
  },
};

function showNotice(action: () => void): () => void {
  const toast = useToast();
  const id = toast.error(t('app.surfaceFailed'), { timeout: 0, action: { label: t('common.retry'), handler: action } });
  return () => toast.dismiss(id);
}

/** `orphans` takes down the notices that outlive their instance, once the chunk does load. */
export function reportSurfaceFailure(
  surfaces: FailedSurface[],
  store: StoreSurface | undefined,
  orphans: Set<() => void>,
): void {
  for (const surface of surfaces) {
    if (!surface.waiting()) continue;
    const reissue = store && TAKE_BACK[store](useUiStore());
    if (reissue) {
      const clear = showNotice(() => { clear(); reissue(); });
      orphans.add(clear);
      continue;
    }
    // The notice can be dismissed, so coming back to the app tries again too.
    const onReturn = () => { if (document.visibilityState === 'visible') surface.retry(); };
    const dismiss = showNotice(surface.retry);
    window.addEventListener('focus', onReturn);
    document.addEventListener('visibilitychange', onReturn);
    surface.noticed(() => {
      window.removeEventListener('focus', onReturn);
      document.removeEventListener('visibilitychange', onReturn);
      dismiss();
    });
  }
}
