// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { prefersLightSheet } from './emailAppearance';

const picture = '<img src="https://img.example.test/coffee.jpg" width="268" height="160" alt="Coffee">';

describe('light sheet for newsletter pages', () => {
  it('keeps a pictured newsletter column on its light page', () => {
    expect(prefersLightSheet(`<table width="600" bgcolor="#ffffff"><tr><td>${picture}</td></tr></table>`)).toBe(true);
    // No fill named: the page assumes white.
    expect(prefersLightSheet(`<table style="width:640px"><tr><td>${picture}</td></tr></table>`)).toBe(true);
    // A fill on the cell around the column counts as the page.
    expect(prefersLightSheet(
      `<table width="100%"><tr><td style="background:#f4f4f4"><table width="600"><tr><td>${picture}</td></tr></table></td></tr></table>`,
    )).toBe(true);
    // Background pictures are pictures as well.
    expect(prefersLightSheet(
      '<table width="600"><tr><td style="background:#fff url(https://img.example.test/hero.jpg) no-repeat">Sale</td></tr></table>',
    )).toBe(true);
  });

  it('takes the source body marker as the page when nothing nearer names one', () => {
    const marker = (fill: string) => `<div data-satchel-source-body="on" style="background-color:${fill}"></div>`;
    const column = `<table width="600"><tr><td>${picture}</td></tr></table>`;
    expect(prefersLightSheet(marker('#ffffff') + column)).toBe(true);
    expect(prefersLightSheet(marker('#111111') + column)).toBe(false);
  });

  it('adapts a newsletter that was designed dark', () => {
    expect(prefersLightSheet(`<table width="600" bgcolor="#101418"><tr><td>${picture}</td></tr></table>`)).toBe(false);
    expect(prefersLightSheet(
      `<div style="background:#000"><table width="600"><tr><td>${picture}</td></tr></table></div>`,
    )).toBe(false);
  });

  it('adapts everything that is not a pictured page', () => {
    // Plain mail with a picture.
    expect(prefersLightSheet(`<p>Photos from Saturday</p>${picture}`)).toBe(false);
    // A layout without pictures: the colour rewrite reaches all of it.
    expect(prefersLightSheet('<table width="640"><tr><td>TechCrunch Daily</td></tr></table>')).toBe(false);
    // Only a tracking pixel.
    expect(prefersLightSheet(
      '<table width="600"><tr><td>Hi</td></tr></table><img src="https://t.example.test/p.gif" width="1" height="1">',
    )).toBe(false);
    // A signature table with a logo is narrower than a page.
    expect(prefersLightSheet(
      `<p>Thanks</p><table width="320"><tr><td>${picture}</td><td>Jane Doe</td></tr></table>`,
    )).toBe(false);
    // A full-width table is the reader's width, not a page of its own.
    expect(prefersLightSheet(`<table width="100%"><tr><td>${picture}</td></tr></table>`)).toBe(false);
  });
});
