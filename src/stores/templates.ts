import { defineStore } from 'pinia';
import {
  backendDeleteTemplate,
  backendListTemplates,
  backendRenderTemplate,
  backendUpsertTemplate,
  type BackendRenderedTemplate,
  type BackendTemplate,
} from '@/services/backend';
import { createEntityCollection } from './internal/entityCollection';

export const useTemplatesStore = defineStore('templates', () => {
  const { items, loading, loadFailed, load, upsert, remove } = createEntityCollection({
    errorChannel: 'templates',
    list: () => backendListTemplates(),
    save: (input: Parameters<typeof backendUpsertTemplate>[0]) => backendUpsertTemplate(input),
    delete: (id) => backendDeleteTemplate(id),
  });

  /** Undo for a delete: the same id, so it survives a reload as itself. */
  async function restore(template: BackendTemplate) {
    await upsert({
      id: template.id,
      accountId: template.account_id ?? null,
      name: template.name,
      subject: template.subject ?? null,
      bodyText: template.body_text,
      bodyHtml: template.body_html ?? null,
      shortcut: template.shortcut ?? null,
      cc: parseRecipients(template.cc_json),
      bcc: parseRecipients(template.bcc_json),
      attachmentsJson: template.attachments_json ?? null,
    });
  }

  /** Recipients travel as a JSON array; the upsert wants them as a list. */
  function parseRecipients(value?: string | null): string[] {
    if (!value) return [];
    try {
      const parsed: unknown = JSON.parse(value);
      return Array.isArray(parsed) ? parsed.filter((item) => typeof item === 'string') : [];
    } catch {
      return [];
    }
  }

  async function render(
    templateId: string,
    variables: Record<string, string> = {},
  ): Promise<BackendRenderedTemplate> {
    return backendRenderTemplate({ templateId, variables });
  }

  function findByShortcut(shortcut: string): BackendTemplate | null {
    const lower = shortcut.toLowerCase();
    return items.value.find((t) => t.shortcut?.toLowerCase() === lower) ?? null;
  }

  return { items, loading, loadFailed, load, upsert, remove, restore, render, findByShortcut };
});
