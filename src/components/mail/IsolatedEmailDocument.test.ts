// @vitest-environment jsdom

import { mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { i18n } from '@/i18n';
import IsolatedEmailDocument from './IsolatedEmailDocument.vue';

/*
 * Zoom and the adapted palette used to be written into `srcdoc`, so every
 * zoom step or theme change re-navigated each open mail frame. They are
 * applied to the live document now; only content, CSP and layout rules still
 * produce a new document.
 */

function mountDocument(props: Record<string, unknown> = {}) {
  return mount(IsolatedEmailDocument, {
    props: { html: '<div class="satchel-email-body"><p>Hallo</p></div>', zoom: 100, ...props },
    global: { plugins: [i18n] },
    attachTo: document.body,
  });
}

/** jsdom does not navigate `srcdoc`; give the frame the content a browser would. */
function frameDocument(wrapper: ReturnType<typeof mountDocument>): Document {
  const doc = wrapper.get('iframe').element.contentDocument!;
  if (!doc.body.firstElementChild) doc.body.append(doc.createElement('div'));
  return doc;
}

beforeEach(() => {
  vi.stubGlobal('requestAnimationFrame', vi.fn(() => 1));
  vi.stubGlobal('cancelAnimationFrame', vi.fn());
});

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = '';
});

describe('IsolatedEmailDocument', () => {
  it('starts with the zoom and palette in the markup, so the first paint has them', () => {
    const wrapper = mountDocument({ zoom: 120, canvasColor: '#101418', textColor: '#e6e6e6' });
    const srcdoc = wrapper.get('iframe').attributes('srcdoc')!;

    expect(srcdoc).toContain('--satchel-email-zoom: 120%');
    expect(srcdoc).toContain('--satchel-email-canvas: #101418');
    expect(srcdoc).toContain('--satchel-email-ink: #e6e6e6');
    expect(srcdoc).toContain('font-size: var(--satchel-email-zoom, 100%)');
    // The policy still opens the head.
    expect(srcdoc.indexOf('Content-Security-Policy')).toBeLessThan(srcdoc.indexOf('<meta charset'));
    wrapper.unmount();
  });

  it('applies a zoom change to the open document without navigating it', async () => {
    const wrapper = mountDocument();
    const before = wrapper.get('iframe').attributes('srcdoc');
    const doc = frameDocument(wrapper);

    await wrapper.setProps({ zoom: 130 });

    expect(wrapper.get('iframe').attributes('srcdoc')).toBe(before);
    expect(doc.documentElement.style.getPropertyValue('--satchel-email-zoom')).toBe('130%');
    wrapper.unmount();
  });

  it('applies a palette change in place', async () => {
    const wrapper = mountDocument({ canvasColor: '#101418', textColor: '#e6e6e6' });
    const before = wrapper.get('iframe').attributes('srcdoc');
    const doc = frameDocument(wrapper);

    await wrapper.setProps({ canvasColor: '#202428', textColor: '#ffffff' });

    expect(wrapper.get('iframe').attributes('srcdoc')).toBe(before);
    expect(doc.documentElement.style.getPropertyValue('--satchel-email-canvas')).toBe('#202428');
    expect(doc.documentElement.style.getPropertyValue('--satchel-email-ink')).toBe('#ffffff');
    wrapper.unmount();
  });

  it('keeps iOS from inflating the mail text against its fixed line heights', () => {
    const wrapper = mountDocument();
    const srcdoc = wrapper.get('iframe').attributes('srcdoc')!;
    const head = srcdoc.slice(0, srcdoc.indexOf('<body'));

    expect(head).toMatch(/html\s*\{[^}]*-webkit-text-size-adjust:\s*100%/);
    expect(head).toMatch(/html\s*\{[^}]*[^-]text-size-adjust:\s*100%/);
    wrapper.unmount();
  });

  // Which bodies the rule matches is checked in both engines, at phone
  // width, by tests/email-rendering.pw.ts: jsdom cannot evaluate `:has()`.
  it('on the flush canvas pads every body but a fixed-width layout', () => {
    const flush = mountDocument({ flush: true });
    const srcdoc = flush.get('iframe').attributes('srcdoc')!;
    const flushRules = srcdoc.slice(srcdoc.indexOf('</style>'), srcdoc.indexOf('<body'));

    expect(flushRules).toMatch(
      /\.satchel-email-body:not\(:has\(table\[width\]:not\(\[width\$="%"\]\)\)\)\s*\{\s*padding:\s*8px 16px 16px/,
    );
    flush.unmount();

    const desktop = mountDocument();
    expect(desktop.get('iframe').attributes('srcdoc')).not.toContain('8px 16px 16px');
    desktop.unmount();
  });

  // What WebKit leaves behind when it drops the last of several navigations.
  it('navigates again when the frame loaded a document that was already replaced', async () => {
    const wrapper = mountDocument();
    const frame = wrapper.get('iframe').element;
    const shown = /data-satchel-document="(\d+)"/;
    const first = shown.exec(frame.srcdoc)![1]!;
    await wrapper.setProps({ html: '<div class="satchel-email-body"><p>Neu</p></div>' });
    const current = shown.exec(frame.srcdoc)![1]!;
    expect(current).not.toBe(first);

    const root = frameDocument(wrapper).documentElement;
    const navigations = vi.spyOn(frame, 'srcdoc', 'set');
    root.dataset.satchelDocument = first;
    await wrapper.get('iframe').trigger('load');
    expect(navigations).toHaveBeenCalledExactlyOnceWith(expect.stringContaining('<p>Neu</p>'));

    root.dataset.satchelDocument = current;
    await wrapper.get('iframe').trigger('load');
    expect(navigations).toHaveBeenCalledTimes(1);
    wrapper.unmount();
  });

  it('builds a new document for new content or a new image policy', async () => {
    const wrapper = mountDocument();
    const first = wrapper.get('iframe').attributes('srcdoc');

    await wrapper.setProps({ allowRemoteImages: true });
    const second = wrapper.get('iframe').attributes('srcdoc');
    expect(second).not.toBe(first);
    expect(second).toContain('img-src');

    await wrapper.setProps({ html: '<div class="satchel-email-body"><p>Neu</p></div>', zoom: 90 });
    const third = wrapper.get('iframe').attributes('srcdoc')!;
    expect(third).toContain('<p>Neu</p>');
    expect(third).toContain('--satchel-email-zoom: 90%');
    wrapper.unmount();
  });
});
