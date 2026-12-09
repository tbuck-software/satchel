import { describe, expect, it } from 'vitest';
import cases from '../../crates/satchel-core/tests/fixtures/feed_addresses.json';
import { checkFeedAddress, feedOrigin } from './feedAddress';

describe('feed addresses', () => {
  it.each(cases)('sorts $url like the backend', ({ url, address, origin }) => {
    expect({ address: checkFeedAddress(url), origin: feedOrigin(url) }).toEqual({ address, origin });
  });
});
