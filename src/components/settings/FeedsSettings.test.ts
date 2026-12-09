// @vitest-environment jsdom
import { createPinia, setActivePinia } from 'pinia';
import { mount } from '@vue/test-utils';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { answerConfirms } from '@/test/dialogs';

const backend = vi.hoisted(() => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendChooseSavePath: vi.fn(),
  backendCreateSource: vi.fn(),
  backendDeleteSource: vi.fn(async () => undefined),
  backendExportOpml: vi.fn(),
  backendImportOpml: vi.fn(),
  backendListSources: vi.fn(async (): Promise<unknown[]> => []),
  backendPollSource: vi.fn(),
  backendPreviewFeed: vi.fn(),
  backendUpdateSource: vi.fn(),
  backendErrorKey: vi.fn(() => null),
  translateBackendError: vi.fn(() => null),
}));
const toast = vi.hoisted(() => ({ info: vi.fn(), success: vi.fn(), warning: vi.fn(), error: vi.fn() }));

vi.mock('@/services/backend', () => backend);
vi.mock('@/services/backend/sourcesAdmin', () => backend);
vi.mock('@/composables/useToast', () => ({ useToast: () => toast }));
vi.mock('@/stores/accounts', () => ({ useAccountsStore: () => ({ load: vi.fn(async () => undefined) }) }));
vi.mock('@/stores/threads', () => ({ useThreadsStore: () => ({ load: vi.fn(async () => undefined) }) }));

import FeedsSettings from './FeedsSettings.vue';

function source(kind: string, id = `src-${kind}`) {
  return {
    id, display_name: `${kind} source`, identity: id, kind, provider: kind, poll_minutes: 30, notify: false,
    deliver_to_inbox: false, paused: false, unread_count: 0, item_count: 0,
  };
}

describe('feeds settings', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    backend.backendListSources.mockResolvedValue([]);
    backend.backendDeleteSource.mockResolvedValue(undefined);
  });

  it('offers to subscribe to a feed that has no articles yet', async () => {
    backend.backendPreviewFeed.mockResolvedValue({ feed_url: 'https://quiet.example.test/feed', title: 'Quiet', items: [] });
    const wrapper = mount(FeedsSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('Add'));
    await wrapper.findAll('button').find((b) => b.text() === 'Add feed')!.trigger('click');
    await wrapper.find('input[type="url"]').setValue('https://quiet.example.test/feed');
    await wrapper.find('form').trigger('submit');

    await vi.waitFor(() => expect(wrapper.find('.feed-preview').exists()).toBe(true));
    expect(wrapper.find('.feed-preview').text()).toContain('No articles yet');
    expect(wrapper.find('.feed-preview__items').exists()).toBe(false);
    expect(wrapper.findAll('button').some((b) => b.text() === 'Subscribe')).toBe(true);
  });

  async function lookUpLocal(wrapper: ReturnType<typeof mount>) {
    await vi.waitFor(() => expect(wrapper.text()).toContain('Add'));
    await wrapper.findAll('button').find((b) => b.text() === 'Add feed')!.trigger('click');
    await wrapper.find('input[type="url"]').setValue('http://192.168.1.5/feed');
    await wrapper.find('form').trigger('submit');
  }

  it('reads a local address only after a confirmation and subscribes with that permission', async () => {
    backend.backendPreviewFeed.mockImplementation(async (url: string, origin?: string) => {
      if (!origin) throw 'backend.errors.feedLocalNetworkRequired';
      return { feed_url: url, title: 'NAS', items: [], local_network_origin: origin };
    });
    backend.backendCreateSource.mockResolvedValue({ ...source('rss'), allow_local_network: true });
    const dialogs = answerConfirms(true);
    const wrapper = mount(FeedsSettings);
    await lookUpLocal(wrapper);

    await vi.waitFor(() => expect(wrapper.find('.feed-preview').exists()).toBe(true));
    expect(dialogs.asked).toHaveBeenCalledOnce();
    expect(wrapper.find('.feed-preview').text()).toContain('local network');
    await wrapper.findAll('button').find((b) => b.text() === 'Subscribe')!.trigger('click');
    await vi.waitFor(() => expect(backend.backendCreateSource).toHaveBeenCalledWith(
      expect.objectContaining({ identity: 'http://192.168.1.5/feed', localNetworkOrigin: 'http://192.168.1.5' }),
    ));
    dialogs.stop();
  });

  it('does not read a local address when the confirmation is declined', async () => {
    backend.backendPreviewFeed.mockRejectedValue('backend.errors.feedLocalNetworkRequired');
    const dialogs = answerConfirms(false);
    const wrapper = mount(FeedsSettings);
    await lookUpLocal(wrapper);

    await vi.waitFor(() => expect(wrapper.find('[role="alert"]').exists()).toBe(true));
    expect(backend.backendPreviewFeed).toHaveBeenCalledOnce();
    expect(wrapper.find('.feed-preview').exists()).toBe(false);
    dialogs.stop();
  });

  it('offers the permission on a feed that was refused for being local', async () => {
    const refused = { ...source('rss'), identity: 'http://nas.local/feed', allow_local_network: false,
      last_sync_error: 'backend.errors.feedLocalNetworkRequired' };
    backend.backendListSources.mockResolvedValue([refused]);
    backend.backendUpdateSource.mockResolvedValue({ ...refused, allow_local_network: true, last_sync_error: null });
    backend.backendPollSource.mockResolvedValue(0);
    const dialogs = answerConfirms(true);
    const wrapper = mount(FeedsSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('rss source'));
    await wrapper.findAll('button').find((b) => b.text() === 'Edit')!.trigger('click');
    const toggle = wrapper.findAll('label').find((l) => l.text() === 'Allow reading from the local network')!;
    await toggle.find('input').setValue(true);

    await vi.waitFor(() => expect(backend.backendUpdateSource).toHaveBeenCalledWith(
      { id: 'src-rss', allowLocalNetwork: true, localNetworkOrigin: 'http://nas.local' },
    ));
    expect(dialogs.asked).toHaveBeenCalledOnce();
    expect(JSON.stringify(dialogs.asked.mock.calls[0])).toContain('http://nas.local');
    await vi.waitFor(() => expect(backend.backendPollSource).toHaveBeenCalledWith('src-rss'));
    dialogs.stop();
  });

  it('reloads and says so when the feed moved while the permission was being asked', async () => {
    const refused = { ...source('rss'), identity: 'http://nas.local:8080/feed', allow_local_network: false,
      last_sync_error: 'backend.errors.feedLocalNetworkRequired' };
    backend.backendListSources.mockResolvedValue([refused]);
    backend.backendUpdateSource.mockRejectedValue('backend.errors.feedLocalNetworkRequired');
    const dialogs = answerConfirms(true);
    const wrapper = mount(FeedsSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('rss source'));
    await wrapper.findAll('button').find((b) => b.text() === 'Edit')!.trigger('click');
    const reads = backend.backendListSources.mock.calls.length;
    const toggle = wrapper.findAll('label').find((l) => l.text() === 'Allow reading from the local network')!;
    await toggle.find('input').setValue(true);

    await vi.waitFor(() => expect(toast.warning).toHaveBeenCalledWith(expect.stringContaining('Nothing was allowed')));
    expect(backend.backendListSources.mock.calls.length).toBeGreaterThan(reads);
    expect(backend.backendPollSource).not.toHaveBeenCalled();
    dialogs.stop();
  });

  it('lists scripts and incoming webhooks from before feeds and removes them on confirmation', async () => {
    backend.backendListSources.mockResolvedValue([source('rss'), source('script'), source('webhook')]);
    const dialogs = answerConfirms(true);
    const wrapper = mount(FeedsSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('Other sources'));
    expect(wrapper.text()).toContain('script source');
    expect(wrapper.text()).toContain('webhook source');

    const row = wrapper.findAll('.setting-row').find((entry) => entry.text().includes('script source'))!;
    await row.find('button').trigger('click');
    await vi.waitFor(() => expect(backend.backendDeleteSource).toHaveBeenCalledWith('src-script'));
    expect(dialogs.asked).toHaveBeenCalledOnce();
    await vi.waitFor(() => expect(wrapper.text()).not.toContain('script source'));
    expect(wrapper.text()).toContain('webhook source');
    dialogs.stop();
  });

  it('removes nothing when the confirmation is declined', async () => {
    backend.backendListSources.mockResolvedValue([source('script')]);
    const dialogs = answerConfirms(false);
    const wrapper = mount(FeedsSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('Other sources'));
    await wrapper.findAll('.setting-row').find((entry) => entry.text().includes('script source'))!
      .find('button').trigger('click');
    await vi.waitFor(() => expect(dialogs.asked).toHaveBeenCalledOnce());
    expect(backend.backendDeleteSource).not.toHaveBeenCalled();
    dialogs.stop();
  });

  it('shows no section for other sources when there are none', async () => {
    backend.backendListSources.mockResolvedValue([source('rss')]);
    const wrapper = mount(FeedsSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('rss source'));
    expect(wrapper.text()).not.toContain('Other sources');
  });
});
