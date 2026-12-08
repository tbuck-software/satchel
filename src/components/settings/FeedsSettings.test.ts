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
