// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { composerMailHtml } from './composerMailHtml';

describe('composerMailHtml', () => {
  it('drops paragraph margins and gives an empty line its height', () => {
    expect(composerMailHtml('<p>Hi,</p><p></p><blockquote><p>quoted</p></blockquote>')).toBe(
      '<p style="margin:0">Hi,</p><p style="margin:0"><br></p><blockquote><p style="margin:0">quoted</p></blockquote>',
    );
  });

  it('keeps a margin someone set and is stable on its own output', () => {
    const once = composerMailHtml('<p style="margin:0 0 12px">Hi</p><p style="color:red">x</p>');
    expect(once).toBe('<p style="margin:0 0 12px">Hi</p><p style="margin:0;color:red">x</p>');
    expect(composerMailHtml(once)).toBe(once);
  });
});
