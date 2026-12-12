// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { expect, it, vi } from 'vitest';
import BlockedSendersEditor from './BlockedSendersEditor.vue';

const backend = vi.hoisted(() => ({
  backendCommandsAvailable: () => true,
  backendSupportsNativeCommands: () => false,
  backendListBlockedSenders: vi.fn(),
}));
vi.mock('@/services/backend', () => backend);

it('loads in the browser transport and shows an empty list only after a successful retry', async () => {
  let rejectLoad!: (error: Error) => void;
  backend.backendListBlockedSenders.mockReturnValueOnce(new Promise((_, reject) => {
    rejectLoad = reject;
  })).mockResolvedValueOnce([]);
  const wrapper = mount(BlockedSendersEditor);
  expect(backend.backendListBlockedSenders).toHaveBeenCalledOnce();
  expect(wrapper.get('[role="status"]').text()).toContain('Loading');
  expect(wrapper.text()).not.toContain('No blocked senders.');

  rejectLoad(new Error('Read failed'));
  await flushPromises();
  expect(wrapper.get('[role="alert"]').text()).toContain('Read failed');
  expect(wrapper.text()).not.toContain('No blocked senders.');

  await wrapper.get('button').trigger('click');
  await flushPromises();
  expect(backend.backendListBlockedSenders).toHaveBeenCalledTimes(2);
  expect(wrapper.find('[role="alert"]').exists()).toBe(false);
  expect(wrapper.text()).toContain('No blocked senders.');
  wrapper.unmount();
});
