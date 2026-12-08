import { backendRuntimeCapabilities } from '@/services/backend';

let runtimeAvailable: Promise<boolean> | null = null;

/** Whether this build has a plugin runtime. One answer for every caller; a failed read is not cached. */
export function pluginRuntimeAvailable(): Promise<boolean> {
  runtimeAvailable ??= backendRuntimeCapabilities().then(
    (capabilities) => capabilities.plugins,
    (error) => {
      runtimeAvailable = null;
      throw error;
    },
  );
  return runtimeAvailable;
}
