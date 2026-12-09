/**
 * The literal rules of `satchel_core::utils::public_http` for feed addresses.
 * Both are held to `crates/satchel-core/tests/fixtures/feed_addresses.json`.
 */
export type FeedAddress = 'public' | 'local' | 'rejected';

function parse(raw: string): URL | null {
  try {
    const url = new URL(raw);
    return url.protocol === 'http:' || url.protocol === 'https:' ? url : null;
  } catch {
    return null;
  }
}

/**
 * Scheme, host and port: what a local-network permission names. A trailing dot
 * stays, since `nas.` need not be the host a search suffix makes of `nas`.
 */
export function feedOrigin(raw: string): string | null {
  const url = parse(raw);
  return url && `${url.protocol}//${url.hostname}${url.port && `:${url.port}`}`;
}

/** Without a lookup: a name other than localhost counts as public. */
export function checkFeedAddress(raw: string): FeedAddress {
  const url = parse(raw);
  if (!url) return 'rejected';
  const host = url.hostname.replace(/\.+$/, '');
  // `URL` has already put both kinds of literal into their canonical form.
  if (host.startsWith('[')) return ipv6Address(ipv6Segments(host.slice(1, -1)));
  if (/^\d+\.\d+\.\d+\.\d+$/.test(host)) return ipv4Address(host.split('.').map(Number));
  return host === 'localhost' || host.endsWith('.localhost') ? 'local' : 'public';
}

function ipv4Address(octets: number[]): FeedAddress {
  const [a = 0, b = 0, c = 0] = octets;
  const exact = octets.join('.');
  // Cloud metadata: all of link-local, Alibaba and Azure's wire server.
  if ((a === 169 && b === 254) || exact === '100.100.100.200' || exact === '168.63.129.16') return 'rejected';
  if (a === 127 || a === 10 || (a === 172 && b >= 16 && b < 32) || (a === 192 && b === 168)
    || (a === 100 && b >= 64 && b < 128)) return 'local';
  const reserved = a === 0 || a >= 224
    || (a === 192 && b === 0 && (c === 0 || c === 2))
    || (a === 198 && (b === 18 || b === 19 || (b === 51 && c === 100)))
    || (a === 203 && b === 0 && c === 113);
  return reserved ? 'rejected' : 'public';
}

function ipv6Segments(host: string): number[] {
  const [head = [], tail] = host.split('::').map((part) => (part ? part.split(':').map((hex) => parseInt(hex, 16)) : []));
  return tail ? [...head, ...Array<number>(8 - head.length - tail.length).fill(0), ...tail] : head;
}

function ipv6Address(segments: number[]): FeedAddress {
  const [first = 0, second = 0] = segments;
  const [sixth = 0, high = 0, low = 0] = segments.slice(5);
  const zeros = (count: number) => segments.slice(0, count).every((segment) => segment === 0);
  if (zeros(5) && sixth === 0xffff) return ipv4Address([high >> 8, high & 255, low >> 8, low & 255]);
  // Cloud metadata: AWS's fd00:ec2::/32 and GCP's fd20:ce::254.
  if (first === 0xfd00 && second === 0x0ec2) return 'rejected';
  if (segments.join(':') === [0xfd20, 0xce, 0, 0, 0, 0, 0, 0x254].join(':')) return 'rejected';
  if ((zeros(7) && low === 1) || (first & 0xfe00) === 0xfc00) return 'local';
  const global = (first & 0xe000) === 0x2000 && !(first === 0x2001 && (second < 0x200 || second === 0x0db8));
  return global ? 'public' : 'rejected';
}
