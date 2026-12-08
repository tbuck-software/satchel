import { describe, expect, it } from 'vitest';
import { senderMailbox } from './pgpIdentity';

describe('senderMailbox', () => {
  it('keeps the local part and folds the domain like the backend', () => {
    expect(senderMailbox('Anna@EXAMPLE.org')).toBe('Anna@example.org');
    expect(senderMailbox(' anna@example.org ')).toBe('anna@example.org');
  });

  it('writes IDN domains as punycode in every spelling', () => {
    for (const address of ['alice@bücher.example', 'alice@BÜCHER.example', 'alice@xn--bcher-kva.example']) {
      expect(senderMailbox(address)).toBe('alice@xn--bcher-kva.example');
    }
  });

  it('leaves a value without a domain alone', () => {
    expect(senderMailbox('nobody')).toBe('nobody');
  });
});
