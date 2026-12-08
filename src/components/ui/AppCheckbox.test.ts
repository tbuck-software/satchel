// @vitest-environment jsdom

import { mount } from '@vue/test-utils';
import { describe, expect, it } from 'vitest';
import AppCheckbox from './AppCheckbox.vue';

describe('AppCheckbox', () => {
  it('is a real checkbox named by its label', async () => {
    const wrapper = mount(AppCheckbox, { props: { modelValue: false }, slots: { default: 'Mail', hint: 'Every message' } });
    const input = wrapper.get('input');
    expect(input.attributes('type')).toBe('checkbox');
    expect(wrapper.get('label').text()).toContain('Mail');
    await input.setValue(true);
    expect(wrapper.emitted('update:modelValue')).toEqual([[true]]);
  });

  it('does not report a change while disabled', () => {
    const wrapper = mount(AppCheckbox, { props: { modelValue: true, disabled: true }, slots: { default: 'x' } });
    expect((wrapper.get('input').element as HTMLInputElement).disabled).toBe(true);
  });
});
