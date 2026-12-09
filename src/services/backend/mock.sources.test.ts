// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendSource, BackendWebhook } from './sources';

describe('mock feeds and webhooks', () => {
  beforeEach(() => {
    vi.resetModules();
  });

  it('starts empty, and adds and removes feeds like the app', async () => {
    const { sendCommand } = await import('./mock');
    expect(await sendCommand<BackendSource[]>('list_sources')).toEqual([]);

    const feed = await sendCommand<BackendSource>('create_source', {
      input: { name: ' Blog ', kind: 'rss', identity: 'https://blog.example.test/feed', config: {} },
    });
    expect(feed).toMatchObject({ display_name: 'Blog', kind: 'rss' });
    await expect(sendCommand('create_source', {
      input: { name: 'Bad', kind: 'rss', identity: 'ftp://example.test', config: {} },
    })).rejects.toThrow('backend.errors.feedTargetRejected');

    await sendCommand('delete_source', { sourceId: feed.id });
    expect(await sendCommand<BackendSource[]>('list_sources')).toEqual([]);
  });

  it('lists a new feed\'s articles in the Feeds view and keeps them out of the Inbox', async () => {
    const { sendCommand } = await import('./mock');
    const feed = await sendCommand<BackendSource>('create_source', {
      input: { name: 'Blog', kind: 'rss', identity: 'https://blog.example.test/feed', config: {} },
    });
    const ids = async (value: string) => (await sendCommand<{ threads: { id: string; account_id: string }[] }>('list_threads', {
      input: { mailbox_kind: 'section', mailbox_value: value, limit: 500 },
    })).threads.filter((thread) => thread.account_id === feed.id);

    expect(await ids('feeds')).not.toEqual([]);
    expect(await ids('inbox')).toEqual([]);
  });

  it('previews and subscribes to a valid feed that has no articles yet', async () => {
    const { sendCommand } = await import('./mock');
    const preview = await sendCommand<{ items: unknown[]; feed_url: string }>('preview_feed', { url: 'https://quiet.example.test/feed.xml' });
    expect(preview.items).toEqual([]);
    const feed = await sendCommand<BackendSource>('create_source', {
      input: { name: 'Quiet', kind: 'rss', identity: preview.feed_url, config: {} },
    });
    expect(feed.item_count).toBe(0);
    expect(await sendCommand<number>('poll_source', { sourceId: feed.id })).toBe(0);
  });

  it('reads a local feed only with the permission, and metadata never', async () => {
    const { sendCommand } = await import('./mock');
    const url = 'http://192.168.1.5/feed';
    const origin = 'http://192.168.1.5';
    await expect(sendCommand('preview_feed', { url })).rejects.toThrow('backend.errors.feedLocalNetworkRequired');
    for (const metadata of ['http://169.254.169.254/latest', 'http://[::ffff:169.254.169.254]/']) {
      await expect(sendCommand('preview_feed', { url: metadata, localNetworkOrigin: metadata }))
        .rejects.toThrow('backend.errors.feedTargetRejected');
    }
    await expect(sendCommand('preview_feed', { url: 'http://100.64.0.1/feed' }))
      .rejects.toThrow('backend.errors.feedLocalNetworkRequired');
    expect(await sendCommand('preview_feed', { url, localNetworkOrigin: origin }))
      .toMatchObject({ local_network_origin: origin });

    await expect(sendCommand('create_source', { input: { name: 'NAS', kind: 'rss', identity: url, config: {} } }))
      .rejects.toThrow('backend.errors.feedLocalNetworkRequired');
    const feed = await sendCommand<BackendSource>('create_source', {
      input: { name: 'NAS', kind: 'rss', identity: url, config: {}, local_network_origin: origin },
    });
    expect(feed).toMatchObject({ allow_local_network: true, last_sync_error: null });
    await sendCommand('update_source', { input: { id: feed.id, allow_local_network: false } });
    await expect(sendCommand('poll_source', { sourceId: feed.id })).rejects.toThrow('backend.errors.feedLocalNetworkRequired');
    // Another port is another origin.
    await expect(sendCommand('update_source', {
      input: { id: feed.id, allow_local_network: true, local_network_origin: `${origin}:8080` },
    })).rejects.toThrow('backend.errors.feedLocalNetworkRequired');
  });

  it('refuses a webhook filter with a blank entry and stores the folder list', async () => {
    const { sendCommand } = await import('./mock');
    const base = { url: 'https://hooks.example.test/in', events: ['message.received'], enabled: true };
    await expect(sendCommand('upsert_webhook', {
      input: { ...base, filter: { account_ids: [], senders: [], folders: [' '] } },
    })).rejects.toThrow('backend.errors.webhookFilterInvalid');
    const saved = await sendCommand<BackendWebhook>('upsert_webhook', {
      input: { ...base, filter: { account_ids: [], senders: [], folders: ['fld-1'] } },
    });
    expect(saved.filter).toEqual({ account_ids: [], senders: [], folders: ['fld-1'] });
  });

  it('accepts only HTTPS or local webhook URLs, and updates in place', async () => {
    const { sendCommand } = await import('./mock');
    expect(await sendCommand<BackendWebhook[]>('list_webhooks')).toEqual([]);
    await expect(sendCommand('upsert_webhook', {
      input: { url: 'http://hooks.example.test', events: [], enabled: true },
    })).rejects.toThrow('backend.errors.webhookUrlInvalid');

    const hook = await sendCommand<BackendWebhook>('upsert_webhook', {
      input: { url: 'https://hooks.example.test', events: ['thread.updated'], enabled: true },
    });
    await sendCommand('upsert_webhook', { input: { id: hook.id, url: hook.url, events: [], enabled: false } });
    expect(await sendCommand<BackendWebhook[]>('list_webhooks')).toMatchObject([{ id: hook.id, enabled: 0 }]);

    await sendCommand('delete_webhook', { id: hook.id });
    expect(await sendCommand<BackendWebhook[]>('list_webhooks')).toEqual([]);
  });

  it('records a failed poll on the feed and reports it, like the backend', async () => {
    const { sendCommand } = await import('./mock');
    const feed = await sendCommand<BackendSource>('create_source', {
      input: { name: 'Down', kind: 'rss', identity: 'https://broken.example.test/feed', config: {} },
    });
    // The first poll of a new subscription does not fail the subscription.
    expect(feed.last_sync_error).toContain('feedHttpStatus');
    await expect(sendCommand('poll_source', { sourceId: feed.id })).rejects.toThrow('backend.errors.feedHttpStatus');
    const [listed] = await sendCommand<BackendSource[]>('list_sources');
    expect(listed!.last_sync_error).toContain('feedHttpStatus');
    expect(listed!.last_sync_error_at).not.toBeNull();
  });

  it('puts delivered articles in the Inbox without renaming anything', async () => {
    const { sendCommand } = await import('./mock');
    const feed = await sendCommand<BackendSource>('create_source', {
      input: { name: 'Blog', kind: 'rss', identity: 'https://blog.example.test/feed', config: { deliver_to_inbox: false } },
    });
    await sendCommand('update_source', { input: { id: feed.id, deliver_to_inbox: true } });
    const rows = (await sendCommand<{ threads: { account_id: string; mailbox_names: string }[] }>('list_threads', {
      input: { mailbox_kind: 'section', mailbox_value: 'inbox', limit: 500 },
    })).threads.filter((thread) => thread.account_id === feed.id);
    expect(rows).not.toEqual([]);
    expect(rows.every((thread) => thread.mailbox_names.includes('Feed'))).toBe(true);
  });

  it('imports names and addresses as an OPML export wrote them', async () => {
    const { sendCommand } = await import('./mock');
    const opml = `<?xml version="1.0"?><opml version="2.0"><body>
      <outline type="rss" text="A &amp; B" xmlUrl="https://a.example.test/feed?x=1&amp;y=2"/></body></opml>`;
    await sendCommand('import_opml', { input: { opml } });
    const [feed] = await sendCommand<BackendSource[]>('list_sources');
    expect(feed).toMatchObject({ display_name: 'A & B', identity: 'https://a.example.test/feed?x=1&y=2' });
    await expect(sendCommand('import_opml', { input: { opml: '<!DOCTYPE x [<!ENTITY e "x">]><opml><body/></opml>' } }))
      .rejects.toThrow();
  });
});
