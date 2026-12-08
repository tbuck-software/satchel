// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

// The pane against the mock backend, so the controls reach real handlers.
vi.mock('@/services/backend/transport', () => import('@/services/backend/mock'));
vi.mock('@/stores/messages', () => ({ useMessagesStore: () => ({ reloadPgpMessages: vi.fn(async () => {}) }) }));
const clipboard = vi.hoisted(() => ({ writeClipboardText: vi.fn(async () => {}) }));
vi.mock('@/services/clipboard', () => clipboard);

import PgpKeysSettings from './PgpKeysSettings.vue';

const PUBLIC_BLOCK = '-----BEGIN PGP PUBLIC KEY BLOCK-----\nComment: uid=Casey <casey@example.com>\n-----END PGP PUBLIC KEY BLOCK-----';

function button(wrapper: ReturnType<typeof mount>, label: string) {
  const found = wrapper.findAll('button').find((candidate) => candidate.text() === label);
  if (!found) throw new Error(`no button ${label}`);
  return found;
}

describe('PgpKeysSettings against the mock backend', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
  });

  it('reports the built-in engine as usable', async () => {
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('Stored keys'));
    expect(wrapper.find('.pgp-engine-warning').exists()).toBe(false);
  });

  it('imports pasted key material through the controls', async () => {
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('Stored keys'));
    await button(wrapper, 'Paste manually').trigger('click');
    await wrapper.find('textarea').setValue(PUBLIC_BLOCK);
    const importButtons = wrapper.findAll('button').filter((candidate) => candidate.text() === 'Import keys');
    await importButtons[importButtons.length - 1]!.trigger('click');
    await vi.waitFor(() => expect(wrapper.findAll('.key-card').length).toBeGreaterThan(0));
    expect(wrapper.text()).toContain('casey@example.com');
  });

  it('generates a key, shows its public key and can copy it', async () => {
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('Stored keys'));
    const generate = wrapper.findAll('details').find((details) => details.find('summary').text() === 'Generate key')
      ?? wrapper.findAll('details')[1]!;
    const inputs = generate.findAll('input');
    await inputs[0]!.setValue('Dana Doe');
    await inputs[1]!.setValue('dana@example.com');
    await generate.findAll('button').find((candidate) => candidate.text() === 'Generate key')!.trigger('click');
    await vi.waitFor(() => expect(wrapper.text()).toContain('Dana Doe'));
    expect((wrapper.find('textarea[readonly]').element as HTMLTextAreaElement).value).toContain('BEGIN PGP PUBLIC KEY BLOCK');

    const copy = wrapper.findAll('.key-card-actions button').find((candidate) => candidate.text() === 'Copy public key')!;
    await copy.trigger('click');
    await vi.waitFor(() => expect(clipboard.writeClipboardText).toHaveBeenCalledWith(expect.stringContaining('BEGIN PGP PUBLIC KEY BLOCK')));
  });

  it('unlocks an imported protected key whose passphrase was not saved', async () => {
    const block = '-----BEGIN PGP PRIVATE KEY BLOCK-----\nComment: uid=Erin <erin@example.com>\nComment: passphrase=s3cret\n-----END PGP PRIVATE KEY BLOCK-----';
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('Stored keys'));
    await button(wrapper, 'Paste manually').trigger('click');
    await wrapper.find('textarea').setValue(block);
    const importButtons = wrapper.findAll('button').filter((candidate) => candidate.text() === 'Import keys');
    await importButtons[importButtons.length - 1]!.trigger('click');
    await vi.waitFor(() => expect(wrapper.text()).toContain('erin@example.com'));

    const card = () => wrapper.findAll('.key-card').find((candidate) => candidate.text().includes('erin@example.com'))!;
    await card().findAll('button').find((candidate) => candidate.text() === 'Unlock')!.trigger('click');
    await vi.waitFor(() => expect(card().find('.unlock-editor input').exists()).toBe(true));

    await card().find('.unlock-editor input').setValue('s3cret');
    await card().find('.unlock-editor').findAll('button').find((candidate) => candidate.text() === 'Unlock')!.trigger('click');
    await vi.waitFor(() => expect(card().text()).toContain('Unlocked'));
  });
});
