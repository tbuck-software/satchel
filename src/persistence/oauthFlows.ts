import { createPersistedSlot, persistence } from './index';

const MAX_FLOWS = 16;

/**
 * States of OAuth flows whose account the setup wizard created itself. It
 * survives a restart so a resumed flow knows whether cleanup may deactivate
 * the account: a reauth of an existing mailbox must never lose it.
 */
const createdSlot = createPersistedSlot<string[]>('satchel.oauthFlows.createdAccount.v1', {
  fallback: () => [],
  decode: (raw) => {
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return undefined;
    return parsed.filter((value): value is string => typeof value === 'string').slice(-MAX_FLOWS);
  },
  encode: (value) => JSON.stringify(value.slice(-MAX_FLOWS)),
});

export const oauthFlowOrigin = {
  /** The wizard created this flow's account. */
  remember(state: string) {
    const states = persistence.read(createdSlot).filter((entry) => entry !== state);
    persistence.write(createdSlot, [...states, state]);
  },
  /** Unknown flows count as not created: nothing gets deactivated by mistake. */
  createdAccount(state: string): boolean {
    return persistence.read(createdSlot).includes(state);
  },
  forget(state: string) {
    persistence.write(
      createdSlot,
      persistence.read(createdSlot).filter((entry) => entry !== state),
    );
  },
};
