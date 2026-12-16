import { watch, type EffectScope } from 'vue';
import type { Pinia } from 'pinia';
import { activeI18n, applyLocalePreference, currentLocale, t } from '@/i18n/runtime';
import {
  backendAcknowledgeAppUpdateFlush,
  backendAcknowledgeDraftFlush,
  backendSetUiStrings,
  backendSupportsNativeCommands,
} from '@/services/backend';
import { useSettingsStore } from '@/stores/settings';
import { useToast } from '@/composables/useToast';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { ensureBackendErrorMessages } from '@/utils/backendErrors';
import type { Disposer } from './index';

/**
 * Keep the strings Rust draws — tray, dock menu, notification actions — in
 * the language the user picked.
 */
export function installNativeUiStrings(scope: EffectScope, pinia?: Pinia): void {
  const settingsStore = useSettingsStore(pinia);
  const appToast = useToast();

  let nativeUiUpdate = Promise.resolve();
  let nativeUiRequest = 0;
  let lastNativeUiPreference = settingsStore.localePreference;

  scope.run(() => {
    watch(
      () => settingsStore.localePreference,
      (preference) => {
        if (!backendSupportsNativeCommands()) return;
        const request = ++nativeUiRequest;
        // Serialize rapid language changes so an older IPC response cannot win
        // after a newer selection.
        nativeUiUpdate = nativeUiUpdate
          .catch(() => {})
          .then(async () => {
            if (request !== nativeUiRequest) return;
            await applyLocalePreference(preference, false);
            if (request !== nativeUiRequest) return;
            try {
              const { nativeUiStrings } = await import('@/nativeUiStrings');
              if (request !== nativeUiRequest) return;
              await backendSetUiStrings(
                nativeUiStrings(activeI18n()?.t ?? (t as never), currentLocale(), settingsStore.localePreference === 'system'),
              );
              lastNativeUiPreference = preference;
            } catch (error) {
              if (request !== nativeUiRequest) return;
              const rolledBack = settingsStore.localePreference !== lastNativeUiPreference;
              if (rolledBack) {
                settingsStore.setLocalePreference(lastNativeUiPreference);
              }
              appToast.error(t(rolledBack
                ? 'app.language.nativeUpdateRolledBack'
                : 'app.language.nativeUpdateFailed'));
              console.warn('native UI translations unavailable', error);
            }
          });
      },
      { immediate: true },
    );
  });
}

/**
 * Answer the backend's last question before it quits.
 *
 * Each window answers after its composers finish saving. If a reply takes
 * longer than the grace period, the native prompt lets the user decide.
 */
export function installDraftFlushOnExit(
  registerDisposer: (dispose: Disposer) => void,
  isDisposed: () => boolean,
): void {
  if (!backendSupportsNativeCommands()) return;
  const toast = useToast();

  void (async () => {
    try {
      const mod = await import('@tauri-apps/api/event');
      async function flushDrafts(acknowledge: (saved: boolean) => Promise<void>) {
        let saved = false;
        try {
          const { flushOpenComposerDrafts, draftFlushFailureMessage } = await import('@/composables/useComposerDraftPersistence');
          saved = await flushOpenComposerDrafts();
          if (!saved) toast.error(draftFlushFailureMessage(t));
        } finally {
          await acknowledge(saved);
        }
      }
      const stop = await mod.listen<string>('app:flush-drafts', ({ payload }) =>
        flushDrafts((saved) => backendAcknowledgeDraftFlush(payload, saved)));
      const stopUpdate = await mod.listen<string>('app-update:flush', ({ payload }) =>
        flushDrafts((saved) => backendAcknowledgeAppUpdateFlush(payload, saved)));
      const stopUpdateError = await mod.listen<string>('app-update:failed', async ({ payload }) => {
        await ensureBackendErrorMessages();
        toast.error(backendErrorLabel(payload));
      });
      const cleanup = () => {
        stop();
        stopUpdate();
        stopUpdateError();
      };
      if (isDisposed()) cleanup();
      else registerDisposer(cleanup);
    } catch (error) {
      console.warn('draft flush bridge failed', error);
    }
  })();
}
