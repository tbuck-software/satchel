// @vitest-environment jsdom
import { defineComponent, h } from 'vue';
import { mount } from '@vue/test-utils';
import { describe, expect, it, vi } from 'vitest';
import { createI18n, useI18n } from './engine';

describe('i18n engine', () => {
  it('interpolates named parameters and preserves missing placeholders', () => {
    const i18n = createI18n({
      locale: 'en',
      messages: {
        en: {
          greeting: 'Hello {name}, {count} messages',
        },
      },
    });

    expect(i18n.global.t('greeting', { name: 'Ada', count: 3 })).toBe('Hello Ada, 3 messages');
    expect(i18n.global.t('greeting', { name: 'Ada' })).toBe('Hello Ada, {count} messages');
  });

  it('selects two-form and three-form plurals by count', () => {
    const i18n = createI18n({
      locale: 'en',
      messages: {
        en: {
          two: '1 item | {count} items',
          three: 'No items | 1 item | {count} items',
        },
      },
    });

    expect(i18n.global.t('two', { count: 1 }, 1)).toBe('1 item');
    expect(i18n.global.t('two', { count: 4 }, 4)).toBe('4 items');
    expect(i18n.global.t('three', { count: 0 }, 0)).toBe('No items');
    expect(i18n.global.t('three', { count: 1 }, 1)).toBe('1 item');
    expect(i18n.global.t('three', { count: 5 }, 5)).toBe('5 items');
  });

  it('invokes missing handler on active-locale miss before falling back', () => {
    const missing = vi.fn();
    const i18n = createI18n({
      locale: 'de',
      fallbackLocale: 'en',
      missing,
      messages: {
        en: { common: { save: 'Save', onlyEn: 'English only' } },
        de: { common: { save: 'Speichern' } },
      },
    });

    expect(i18n.global.t('common.save')).toBe('Speichern');
    expect(missing).not.toHaveBeenCalled();

    expect(i18n.global.t('common.onlyEn')).toBe('English only');
    expect(missing).toHaveBeenCalledWith('de', 'common.onlyEn');

    expect(i18n.global.t('common.unknown')).toBe('common.unknown');
    expect(missing).toHaveBeenCalledWith('de', 'common.unknown');
  });

  it('reactively updates rendered components on locale switch and lazy mergeLocaleMessage', async () => {
    const i18n = createI18n({
      locale: 'en',
      fallbackLocale: 'en',
      messages: {
        en: { title: 'Inbox' },
        de: { title: 'Posteingang' },
      },
    });

    const Comp = defineComponent({
      setup() {
        const { t } = useI18n();
        return () => h('div', `${t('title')}:${t('lazy.label')}`);
      },
    });

    const wrapper = mount(Comp, { global: { plugins: [i18n] } });
    expect(wrapper.text()).toBe('Inbox:lazy.label');

    i18n.global.mergeLocaleMessage('en', { lazy: { label: 'Loaded' } });
    await wrapper.vm.$nextTick();
    expect(wrapper.text()).toBe('Inbox:Loaded');

    i18n.global.mergeLocaleMessage('de', { lazy: { label: 'Geladen' } });
    i18n.global.locale.value = 'de';
    await wrapper.vm.$nextTick();
    expect(wrapper.text()).toBe('Posteingang:Geladen');
    expect(i18n.global.te('lazy.label', 'de')).toBe(true);
    expect(i18n.global.te('lazy.nope', 'de')).toBe(false);
  });

  it('formats dates and numbers via Intl with per-locale formats', () => {
    const i18n = createI18n({
      locale: 'en',
      messages: { en: {} },
      datetimeFormats: {
        en: { yearOnly: { year: 'numeric', timeZone: 'UTC' } },
      },
      numberFormats: {
        en: { percent: { style: 'percent' } },
      },
    });

    expect(i18n.global.d(Date.UTC(2026, 0, 15), 'yearOnly')).toBe('2026');
    expect(i18n.global.n(0.25, 'percent')).toBe('25%');
  });

  it('renders <i18n-t> with named VNode slots', () => {
    const i18n = createI18n({
      locale: 'en',
      messages: {
        en: { notice: 'See {link} for details.' },
      },
    });

    const Host = defineComponent({
      template: '<i18n-t keypath="notice" tag="p"><template #link><a href="#x">docs</a></template></i18n-t>',
    });

    const wrapper = mount(Host, { global: { plugins: [i18n] } });
    expect(wrapper.html()).toBe('<p>See <a href="#x">docs</a> for details.</p>');
  });
});
