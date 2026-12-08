import { invoke } from './core';
import type {
  BackendWebhook,
  BackendWebhookDelivery,
  BackendWebhookFilter,
} from './sources';

// Webhook management. Not in the backend barrel, for the reason given in
// sourcesAdmin.ts: only the webhook editor imports it, by path.

export async function backendListWebhooks(): Promise<BackendWebhook[]> {
  return invoke<BackendWebhook[]>('list_webhooks');
}

/**
 * Fields left out keep what is stored: a toggle sends only `enabled`, and the
 * secret, name and filter stay. `clearSecret` is the one way to drop signing.
 */
export async function backendUpsertWebhook(input: {
  id?: string;
  name?: string;
  url: string;
  events: string[];
  enabled: boolean;
  secret?: string;
  clearSecret?: boolean;
  filter?: BackendWebhookFilter;
  includePreview?: boolean;
}): Promise<BackendWebhook> {
  return invoke<BackendWebhook>('upsert_webhook', {
    input: {
      id: input.id ?? null,
      name: input.name ?? null,
      url: input.url,
      events: input.events,
      enabled: input.enabled,
      secret: input.secret ?? null,
      clear_secret: input.clearSecret ?? false,
      filter: input.filter ?? null,
      include_preview: input.includePreview ?? null,
    },
  });
}

export async function backendListWebhookDeliveries(id: string, limit = 20): Promise<BackendWebhookDelivery[]> {
  return invoke<BackendWebhookDelivery[]>('list_webhook_deliveries', { id, limit });
}

/** One signed request to the saved address; rejects with the reason it failed. */
export async function backendTestWebhook(id: string): Promise<void> {
  return invoke<void>('test_webhook', { id });
}

export async function backendDeleteWebhook(id: string): Promise<void> {
  return invoke<void>('delete_webhook', { id });
}
