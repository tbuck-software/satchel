import type { EffectScope } from 'vue';
import type { Pinia } from 'pinia';
import { installDraftFlushOnExit, installNativeUiStrings } from './nativeLifecycle';
import type { Disposer } from './index';

export function startComposeWindowRuntime(options: {
  pinia?: Pinia;
  scope: EffectScope;
  isDisposed: () => boolean;
  registerDisposer: (dispose: Disposer) => void;
}): void {
  installNativeUiStrings(options.scope, options.pinia);
  installDraftFlushOnExit(options.registerDisposer, options.isDisposed);

  if (typeof window !== 'undefined') {
    void import('@/utils/fileDropGuard').then(({ installFileDropGuard }) => {
      if (!options.isDisposed()) options.registerDisposer(installFileDropGuard());
    });
  }
}
