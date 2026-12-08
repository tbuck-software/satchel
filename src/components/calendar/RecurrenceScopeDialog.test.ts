// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { mount, type VueWrapper } from '@vue/test-utils';
import RecurrenceScopeDialog from './RecurrenceScopeDialog.vue';
import { useRecurrenceScope } from '@/composables/useRecurrenceScope';

let wrapper: VueWrapper | null = null;

beforeEach(() => {
  setActivePinia(createPinia());
  useRecurrenceScope().answer(null);
  wrapper = mount(RecurrenceScopeDialog, { attachTo: document.body, global: { stubs: { Teleport: true } } });
});

afterEach(() => {
  wrapper?.unmount();
  wrapper = null;
});

describe('recurrence scope dialog', () => {
  it('renders nothing until a question is asked', () => {
    expect(wrapper!.find('.scope').exists()).toBe(false);
  });

  it('offers the three scopes of a local calendar with the occurrence preselected and answers the pick', async () => {
    const answer = useRecurrenceScope().ask('edit', 'local');
    await wrapper!.vm.$nextTick();
    const radios = wrapper!.findAll('input[type="radio"]');
    expect(radios.map((radio) => (radio.element as HTMLInputElement).value)).toEqual(['this', 'following', 'all']);
    expect((radios[0]!.element as HTMLInputElement).checked).toBe(true);
    await radios[1]!.setValue(true);
    await wrapper!.find('form').trigger('submit');
    await expect(answer).resolves.toBe('following');
    expect(wrapper!.find('.scope').exists()).toBe(false);
  });

  it('offers only this and all for a remote calendar, and when the source is unknown', async () => {
    for (const source of ['caldav', 'google', 'outlook', undefined]) {
      const answer = useRecurrenceScope().ask('edit', source);
      await wrapper!.vm.$nextTick();
      expect(wrapper!.findAll('input[type="radio"]').map((radio) => (radio.element as HTMLInputElement).value))
        .toEqual(['this', 'all']);
      useRecurrenceScope().answer(null);
      await answer;
    }
  });

  it('answers this for a plain confirm and starts from this again on the next question', async () => {
    const first = useRecurrenceScope().ask('delete', 'local');
    await wrapper!.vm.$nextTick();
    await wrapper!.findAll('input[type="radio"]')[2]!.setValue(true);
    useRecurrenceScope().answer('all');
    await expect(first).resolves.toBe('all');

    const second = useRecurrenceScope().ask('delete', 'local');
    await wrapper!.vm.$nextTick();
    expect((wrapper!.findAll('input[type="radio"]')[0]!.element as HTMLInputElement).checked).toBe(true);
    await wrapper!.find('form').trigger('submit');
    await expect(second).resolves.toBe('this');
  });

  it('reads cancel as no answer, and a newer question preempts the older one', async () => {
    const cancelled = useRecurrenceScope().ask('delete');
    await wrapper!.vm.$nextTick();
    await wrapper!.find('.scope__actions button[type="button"]').trigger('click');
    await expect(cancelled).resolves.toBeNull();

    const older = useRecurrenceScope().ask('edit');
    const newer = useRecurrenceScope().ask('delete');
    await expect(older).resolves.toBeNull();
    useRecurrenceScope().answer('all');
    await expect(newer).resolves.toBe('all');
  });
});
