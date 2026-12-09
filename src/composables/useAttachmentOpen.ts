import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { computed, ref, type Ref } from 'vue';
import { useI18n } from 'vue-i18n';
import type { Attachment } from '@/types/mail';
import { useAttachmentActions } from '@/composables/useAttachmentActions';
import { useToast } from '@/composables/useToast';
import { useSettingsStore } from '@/stores/settings';
import { matchesKeybinding } from '@/config/keybindings';
import { attachmentPreviewKind } from '@/utils/attachmentPreview';

/**
 * What every attachment affordance does, once.
 *
 * Opening an attachment is four decisions — Satchel's viewer or the operating
 * system, which of them the click means, what Space does, and how a failure is
 * reported — and they were spelled out inside the chip. A second presentation
 * of the same file (the card in the reader) would otherwise have carried a
 * second copy, and the two would have drifted on the first change to the
 * open-behaviour setting.
 */
export function useAttachmentOpen(attachment: Ref<Attachment> | (() => Attachment)) {
  const target = typeof attachment === 'function' ? computed(attachment) : attachment;
  const { t } = useI18n();
  const toast = useToast();
  const actions = useAttachmentActions();
  const settings = useSettingsStore();

  const previewing = ref(false);
  const saving = ref(false);
  const opening = ref(false);
  const busy = computed(() => saving.value || opening.value);

  async function save() {
    if (busy.value) return;
    saving.value = true;
    try {
      await actions.downloadAndSaveAttachment(target.value.id, target.value.filename);
    } catch (error) {
      toast.error(t('mail.attachment.saveFailed', { error: backendErrorLabel(error) }));
    } finally {
      saving.value = false;
    }
  }

  // Without a preview, Satchel's side of the click is saving the file.
  const previewable = computed(
    () => attachmentPreviewKind(target.value.contentType, target.value.filename) !== null,
  );

  function openInSatchel() {
    if (busy.value) return;
    if (previewable.value) previewing.value = true;
    else void save();
  }

  async function openWithSystem() {
    if (busy.value) return;
    opening.value = true;
    try {
      await actions.openAttachmentDefault(target.value.id);
    } catch (error) {
      toast.error(t('mail.attachment.openFailed', { error: backendErrorLabel(error) }));
    } finally {
      opening.value = false;
    }
  }

  const systemFirst = computed(() => settings.attachmentOpenBehavior === 'system');
  /** System-first, the alternate is the preview; a file without one has none. */
  const hasAlternate = computed(() => !systemFirst.value || previewable.value);

  function openPrimary() {
    if (systemFirst.value) void openWithSystem();
    else openInSatchel();
  }

  function openAlternate() {
    if (systemFirst.value) openInSatchel();
    else void openWithSystem();
  }

  async function openQuickLook() {
    if (busy.value) return;
    opening.value = true;
    try {
      const handled = await actions.toggleQuickLook(target.value.id);
      if (!handled && previewable.value) previewing.value = true;
    } catch (error) {
      toast.error(t('mail.attachment.quickLookFailed', { error: backendErrorLabel(error) }));
    } finally {
      opening.value = false;
    }
  }

  function handlePreviewKey(event: KeyboardEvent) {
    if (!matchesKeybinding(event, settings.keybindings.previewAttachment)) return;
    event.preventDefault();
    event.stopPropagation();
    void openQuickLook();
  }

  const primaryTitle = computed(() => {
    const filename = target.value.filename;
    if (systemFirst.value) return t('mail.attachment.openWithDefaultNamed', { filename });
    return previewable.value
      ? t('mail.attachment.viewInSatchelNamed', { filename })
      : t('mail.attachment.saveNamed', { filename });
  });

  const alternateTitle = computed(() => (systemFirst.value
    ? t('mail.attachment.viewInSatchel')
    : t('mail.attachment.openWithDefault')));

  return {
    previewing,
    saving,
    opening,
    busy,
    systemFirst,
    previewable,
    hasAlternate,
    primaryTitle,
    alternateTitle,
    save,
    openPrimary,
    openAlternate,
    handlePreviewKey,
  };
}
