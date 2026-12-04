import { t } from '@/i18n/runtime';
import { useToast } from '@/composables/useToast';
import { crashReportForClipboard } from '@/utils/crashReport';

export function showCrashReport(raw: string): void {
  const toast = useToast();
  const wasAnr = raw.startsWith('==== android anr at ');
  // The raw payload stays out of the message — it is a multi-line
  // technical dump that wraps over half the phone screen. The report
  // remains reachable through the copy action; the toast must stay
  // sticky because this read drains the backend's pending crashes.
  toast.error(
    wasAnr
      ? t('app.crash.notResponding')
      : t('app.crash.crashed'),
    {
      timeout: 0,
      action: {
        label: t('app.crash.copyReport'),
        handler: async () => {
          try {
            if (!navigator.clipboard) throw new Error('Clipboard unavailable');
            await navigator.clipboard.writeText(crashReportForClipboard(raw));
            toast.success(t('app.crash.copied'));
          } catch {
            toast.error(t('app.crash.copyFailed'));
          }
        },
      },
    },
  );
}
