// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { useLinkOpener } from '@/composables/useLinkOpener';
import { useComposerStore } from '@/stores/composer';

describe('mailto links in mail content', () => {
  it('opens the composer that registered itself', async () => {
    setActivePinia(createPinia());
    const composer = useComposerStore();
    useLinkOpener().open({
      href: 'mailto:mara@example.com?subject=Hi',
      label: 'Mara',
      anchor: { left: 0, right: 0, top: 0, bottom: 0 },
    });
    await Promise.resolve();
    expect(composer.request).toMatchObject({ to: ['mara@example.com'], subject: 'Hi' });
  });
});
