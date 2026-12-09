/**
 * Certificate pinning as `providers::tls_trust` does it: a mail server on this
 * computer is refused until exactly that refusal has been confirmed.
 */
import type { BackendCertificatePin, BackendLocalCertificate } from './certificatePins';

type Protocol = BackendLocalCertificate['protocol'];
export interface MockServer { protocol: Protocol; host: string; port: number }

/** The owner is `account:<id>` or `setup:<id>`. */
type Endpoint = MockServer & { owner: string };

const pins = new Map<string, BackendCertificatePin>();
/** The refusal on record per endpoint: what was shown, and its single-use id. */
const refusals = new Map<string, { fingerprint: string; id: string }>();
/** What each account confirmation replaced, for its undo. */
const replaced = new Map<string, { pinned: string; previous: BackendCertificatePin | undefined }>();
const accountServers = new Map<string, MockServer[]>();
let presented = 'AB:CD:EF:01:23:45:67:89';

const keyOf = ({ owner, protocol, host, port }: Endpoint) => `${owner}|${protocol}|${host.toLowerCase()}|${port}`;
const isLoopback = (host: string) => /^(localhost|::1|127(\.\d{1,3}){3})$/i.test(host);
const now = () => new Date().toISOString().replace(/\.\d{3}Z$/, 'Z');

/** Makes every local server present another certificate. */
export function setMockLocalCertificate(fingerprint: string): void {
  presented = fingerprint;
}

/** The handshake: throws the refusal the UI confirms. */
export function mockHandshake(owner: string | null, server: MockServer): void {
  if (!isLoopback(server.host)) return;
  const endpoint = owner ? { owner, ...server } : null;
  const pin = endpoint ? pins.get(keyOf(endpoint)) : undefined;
  if (pin?.fingerprint === presented) return;
  const known = endpoint ? refusals.get(keyOf(endpoint)) : undefined;
  const id = known?.fingerprint === presented ? known.id : crypto.randomUUID();
  if (endpoint) refusals.set(keyOf(endpoint), { fingerprint: presented, id });
  throw {
    key: 'backend.errors.tlsCertificateRejected',
    params: {
      protocol: server.protocol,
      host: server.host.toLowerCase(),
      port: String(server.port),
      reason: pin ? 'pinChanged' : 'unknownIssuer',
      subject: server.host,
      issuer: server.host,
      notBefore: '2026-01-01T00:00:00Z',
      notAfter: '2028-01-01T00:00:00Z',
      fingerprint: presented,
      exceptionAllowed: false,
      pinAllowed: endpoint !== null,
      refusalId: id,
    },
  };
}

function endpointOf(input: BackendLocalCertificate): Endpoint {
  const owner = input.account_id ? `account:${input.account_id}` : input.setup_id ? `setup:${input.setup_id}` : null;
  if (!owner || !isLoopback(input.host)) throw new Error('backend.errors.tlsExceptionNotAllowed');
  return { owner, protocol: input.protocol, host: input.host.toLowerCase(), port: input.port };
}

export function mockTrustLocalCertificate(input: BackendLocalCertificate): BackendCertificatePin {
  const endpoint = endpointOf(input);
  const key = keyOf(endpoint);
  const refused = refusals.get(key);
  if (!refused || refused.id !== input.refusal_id) throw new Error('backend.errors.tlsExceptionNoRejection');
  if (refused.fingerprint !== input.fingerprint) throw new Error('backend.errors.tlsExceptionCertificateChanged');
  // One confirmation per refusal.
  refusals.delete(key);
  const pin: BackendCertificatePin = {
    account_id: input.account_id ?? null,
    protocol: endpoint.protocol,
    host: endpoint.host,
    port: endpoint.port,
    fingerprint: refused.fingerprint,
    created_at: now(),
  };
  if (input.account_id) replaced.set(key, { pinned: refused.fingerprint, previous: pins.get(key) });
  pins.set(key, pin);
  return pin;
}

export function mockUndoCertificatePin(input: BackendLocalCertificate): boolean {
  if (!input.account_id) return false;
  const key = keyOf(endpointOf(input));
  const entry = replaced.get(key);
  if (!entry || entry.pinned !== input.fingerprint || pins.get(key)?.fingerprint !== input.fingerprint) return false;
  replaced.delete(key);
  if (entry.previous) pins.set(key, entry.previous);
  else pins.delete(key);
  return true;
}

export function mockListCertificatePins(): BackendCertificatePin[] {
  return [...pins.values()].filter((pin) => pin.account_id !== null);
}

export function mockRemoveCertificatePin(accountId: string, server: MockServer): boolean {
  const key = keyOf({ owner: `account:${accountId}`, ...server });
  replaced.delete(key);
  return pins.delete(key);
}

export function mockDiscardCertificateSetup(setupId: string): void {
  for (const store of [pins, refusals]) {
    for (const key of Array.from(store.keys())) {
      if (key.startsWith(`setup:${setupId}|`)) store.delete(key);
    }
  }
}

/** The servers a mail config names, nested (`imap`, `pop3`, `smtp`) or flat. */
export function mockMailServers(config: Record<string, unknown>): MockServer[] {
  const incoming: Protocol = config.pop3 ? 'pop3' : 'imap';
  const blocks: [Protocol, unknown][] = [[incoming, config[incoming] ?? config], ['smtp', config.smtp]];
  return blocks.flatMap(([protocol, block]) => {
    const { host, port } = (block ?? {}) as { host?: unknown; port?: unknown };
    return typeof host === 'string' && typeof port === 'number' ? [{ protocol, host, port }] : [];
  });
}

/** Moves what the setup confirmed for the new account's own servers; the rest is dropped. */
export function mockAdoptCertificatePins(setupId: string | null | undefined, accountId: string, servers: MockServer[]): void {
  accountServers.set(accountId, servers);
  if (!setupId) return;
  for (const server of servers) {
    const pin = pins.get(keyOf({ owner: `setup:${setupId}`, ...server }));
    if (pin) pins.set(keyOf({ owner: `account:${accountId}`, ...server }), { ...pin, account_id: accountId });
  }
  mockDiscardCertificateSetup(setupId);
}

/** Connects to every server of an account added in this session. */
export function mockConnectAccount(accountId: string): void {
  for (const server of accountServers.get(accountId) ?? []) {
    mockHandshake(`account:${accountId}`, server);
  }
}

type Override = { host: string; port: number; security?: string | null } | null | undefined;
interface DiscoveryInput {
  email: string;
  password?: string;
  protocol?: string | null;
  imap?: Override;
  pop3?: Override;
  smtp?: Override;
  setup_id?: string | null;
}

/**
 * The discovery command as the backend answers it: the incoming server is
 * checked first (a local one may refuse with a certificate to confirm), the
 * outgoing one next (its refusal rides along as `smtp_certificate`). A local
 * incoming server never gets guessed outgoing hosts.
 */
export function mockDiscoverAccount(input: DiscoveryInput) {
  const domain = input.email.split('@')[1] ?? '';
  const incoming: Protocol = input.protocol === 'pop3' ? 'pop3' : 'imap';
  const typed = incoming === 'pop3' ? input.pop3 : input.imap;
  const server = typed ?? { host: `${incoming === 'pop3' ? 'pop' : 'imap'}.${domain}`, port: incoming === 'pop3' ? 995 : 993 };
  const local = isLoopback(server.host);
  const outgoing = input.smtp ?? (local ? { host: server.host, port: 1025 } : { host: `smtp.${domain}`, port: 587 });
  const owner = input.setup_id ? `setup:${input.setup_id}` : null;

  mockHandshake(owner, { protocol: incoming, host: server.host, port: server.port });
  let smtpCertificate: string | null = null;
  try {
    mockHandshake(owner, { protocol: 'smtp', host: outgoing.host, port: outgoing.port });
  } catch (refusal) {
    smtpCertificate = JSON.stringify(refusal);
  }
  const block = (target: { host: string; port: number }) => ({ host: target.host, port: target.port, tls: true, username: input.email, password: input.password ?? '' });
  const smtpFound = smtpCertificate === null;
  const service = (kind: string, target: { host: string; port: number }, connected: boolean) => ({
    kind, status: connected ? 'connected' : 'needs_input', label: `onboarding.services.${kind}`,
    host: target.host, port: target.port, security: null, collections: null,
  });
  return {
    ready: smtpFound,
    username: input.email,
    config: { [incoming]: block(server), ...(smtpFound ? { smtp: { ...block(outgoing), from_address: input.email } } : {}) },
    warnings: [],
    smtp_certificate: smtpCertificate,
    services: [service('mail', server, true), service('smtp', outgoing, smtpFound)],
  };
}
