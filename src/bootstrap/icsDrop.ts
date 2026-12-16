import type { Pinia } from 'pinia';
import type { Router } from 'vue-router';
import { t } from '@/i18n/runtime';
import { backendImportIcs } from '@/services/backend';
import { useInvitesStore } from '@/stores/invites';
import { useToast } from '@/composables/useToast';
import { backendErrorLabel } from '@/utils/backendErrorLabels';

export async function handleDroppedIcsFiles(
  files: File[],
  router: Router,
  pinia?: Pinia,
): Promise<void> {
  const invitesStore = useInvitesStore(pinia);
  const toast = useToast();
  for (const file of files) {
    try {
      const raw = await file.text();
      const invite = await backendImportIcs({ raw, sourceFilename: file.name });
      await invitesStore.load();
      toast.success(
        t('app.ics.imported', { name: invite.summary || invite.uid }),
        {
          action: {
            label: t('common.show'),
            handler: () => router.push({ name: 'inbox' }),
          },
        },
      );
    } catch (err) {
      toast.error(t('app.ics.fileFailed', {
        name: file.name,
        error: backendErrorLabel(err),
      }));
    }
  }
}
