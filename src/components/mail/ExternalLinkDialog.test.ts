// @vitest-environment jsdom

import { defineComponent, h, nextTick } from 'vue';
import { enableAutoUnmount, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import ExternalLinkDialog from './ExternalLinkDialog.vue';
import { assessExternalLink } from '@/utils/externalLinks';
import { installFocusReturn } from '@/utils/focusReturn';

enableAutoUnmount(afterEach);

/** Without the sheet's own focus return, so the dialog's trap is what is measured. */
const BottomSheet = defineComponent({ setup: (_, { slots }) => () => h('div', slots.default?.()) });

describe('ExternalLinkDialog where the pointer cannot hover', () => {
  let uninstall: () => void;
  beforeEach(() => {
    setActivePinia(createPinia());
    uninstall = installFocusReturn();
    vi.stubGlobal('matchMedia', (query: string) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }));
  });
  afterEach(() => {
    uninstall();
    vi.unstubAllGlobals();
    document.body.innerHTML = '';
  });

  it('returns focus from inside the sheet to the link', async () => {
    const link = document.body.appendChild(document.createElement('a'));
    link.href = 'https://login.example.net/x';
    const wrapper = mount(ExternalLinkDialog, {
      props: { assessment: null },
      attachTo: document.body.appendChild(document.createElement('div')),
      global: { stubs: { BottomSheet, teleport: true } },
    });

    link.click();
    await wrapper.setProps({ assessment: assessExternalLink(link.href, 'https://bank.example.com') });
    await nextTick();
    const cancel = wrapper.get<HTMLButtonElement>('.link-sheet button').element;
    cancel.focus();
    await wrapper.setProps({ assessment: null });

    expect(document.activeElement).toBe(link);
  });
});
