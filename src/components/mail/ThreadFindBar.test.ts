// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { describe, expect, it } from 'vitest';
import { createI18n } from 'vue-i18n';
import ThreadFindBar from './ThreadFindBar.vue';

const i18n = createI18n({ legacy: false, locale: 'en', missingWarn: false, fallbackWarn: false, messages: { en: {} } });

function bar() {
  return mount(ThreadFindBar, {
    props: { modelValue: 'x', count: 2, index: 0, capped: false },
    global: { plugins: [i18n] },
    attachTo: document.body,
  });
}

describe('ThreadFindBar keys', () => {
  it('closes on Escape from the field and from any button in the bar', async () => {
    const wrapper = bar();
    await wrapper.get('input').trigger('keydown', { key: 'Escape' });
    for (const button of wrapper.findAll('button')) await button.trigger('keydown', { key: 'Escape' });
    expect(wrapper.emitted('close')).toHaveLength(1 + wrapper.findAll('button').length);
    wrapper.unmount();
  });

  it('steps with Enter and Shift+Enter in the field', async () => {
    const wrapper = bar();
    await wrapper.get('input').trigger('keydown', { key: 'Enter' });
    await wrapper.get('input').trigger('keydown', { key: 'Enter', shiftKey: true });
    expect(wrapper.emitted('next')).toHaveLength(1);
    expect(wrapper.emitted('prev')).toHaveLength(1);
    wrapper.unmount();
  });
});
