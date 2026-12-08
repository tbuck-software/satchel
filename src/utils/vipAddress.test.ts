import { describe, expect, it } from 'vitest';
import { normalizeVipAddress } from './vipAddress';

describe('normalizeVipAddress', () => {
  it('trims and folds ASCII only, like the backend', () => {
    expect(normalizeVipAddress('  Boss@Example.COM ')).toBe('boss@example.com');
    // Unicode lowercase would turn these into different strings.
    expect(normalizeVipAddress('İÄ@Example.de')).toBe('İÄ@example.de');
  });
});
