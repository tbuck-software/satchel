import { installInteractionDiagnostics } from '@/utils/diagnostics';

/**
 * Post-mount interaction diagnostic listeners loaded after the first frame
 * paints so they do not sit on the startup parse path.
 */
export function installDiagnostics() {
  installInteractionDiagnostics();
}
