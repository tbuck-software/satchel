// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { mount } from '@vue/test-utils';
import QuickCreatePopover from './QuickCreatePopover.vue';
import { emptyDraft } from '@/utils/calendarGrid';

describe('quick create', () => {
  it('offers the Google consent when write access is missing, and keeps the title', async () => {
    const view = mount(QuickCreatePopover, {
      props: { draft: { ...emptyDraft(new Date(2030, 0, 2, 9)), title: 'Lunch' }, saving: false, writeAccessMissing: true },
    });
    const grant = view.findAll('button').find((button) => button.text() === 'Grant write access');
    expect(grant).toBeTruthy();
    await grant!.trigger('click');
    expect(view.emitted('grantWrite')).toHaveLength(1);
    expect((view.find('input').element as HTMLInputElement).value).toBe('Lunch');
  });

  it('shows no banner when write access is there', () => {
    const view = mount(QuickCreatePopover, {
      props: { draft: emptyDraft(new Date(2030, 0, 2, 9)), saving: false },
    });
    expect(view.text()).not.toContain('Grant write access');
  });
});
