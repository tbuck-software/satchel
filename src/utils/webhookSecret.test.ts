import { describe, expect, it } from 'vitest';
import { generateWebhookSecret } from './webhookSecret';

describe('generateWebhookSecret', () => {
  it('is 64 hex characters and differs every time', () => {
    const first = generateWebhookSecret();
    expect(first).toMatch(/^[0-9a-f]{64}$/);
    expect(generateWebhookSecret()).not.toBe(first);
  });
});
