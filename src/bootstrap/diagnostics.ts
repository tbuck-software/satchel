import { installCommandFailureDiagnostics } from '@/utils/commandFailureDiagnostics';
import { installInteractionDiagnostics } from '@/utils/diagnostics';

/**
 * Post-mount diagnostic listeners loaded after the first frame paints so they
 * do not sit on the startup parse path.
 */
export function installDiagnostics() {
  installInteractionDiagnostics();
  installCommandFailureDiagnostics();
}
