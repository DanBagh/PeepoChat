// Fetching URLs that chat users posted: only public web addresses, checked
// again at every redirect, with size and time limits.

const MAX_REDIRECTS = 5;

export class Refused extends Error {}

/** Hostnames that never name a public server. */
const PRIVATE_SUFFIXES = [".localhost", ".local", ".internal", ".lan", ".home.arpa", ".intranet", ".corp"];

function ipv4Blocked(ip: string): boolean {
  const p = ip.split(".").map(Number);
  if (p.length !== 4 || p.some((n) => !Number.isInteger(n) || n < 0 || n > 255)) return true;
  const [a, b] = p;
  return (
    a === 0 || a === 10 || a === 127 || a >= 224 || // this network, private, loopback, multicast/reserved
    (a === 100 && b >= 64 && b <= 127) || // carrier-grade NAT
    (a === 169 && b === 254) || // link-local
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    (a === 192 && b === 0 && (p[2] === 0 || p[2] === 2)) ||
    (a === 198 && (b === 18 || b === 19)) || // benchmarking
    (a === 198 && b === 51 && p[2] === 100) ||
    (a === 203 && b === 0 && p[2] === 113)
  );
}

function ipv6Blocked(ip: string): boolean {
  const s = ip.toLowerCase().replace(/^\[|\]$/g, "");
  if (s === "::" || s === "::1") return true;
  // IPv4-mapped/compatible (::ffff:a.b.c.d, ::a.b.c.d) and NAT64.
  const v4 = s.match(/(?:^::(?:ffff:)?|^64:ff9b::)(\d+\.\d+\.\d+\.\d+)$/);
  if (v4) return ipv4Blocked(v4[1]);
  if (/^::ffff:[0-9a-f]{1,4}:[0-9a-f]{1,4}$/.test(s)) return true;
  const first = parseInt(s.split(":")[0] || "0", 16);
  return (
    (first & 0xfe00) === 0xfc00 || // unique local fc00::/7
    (first & 0xffc0) === 0xfe80 || // link-local fe80::/10
    (first & 0xffc0) === 0xfec0 || // site-local
    (first & 0xff00) === 0xff00 || // multicast
    first === 0x2001 && s.startsWith("2001:db8") // documentation
  );
}

function isIpv4(host: string) {
  return /^\d+\.\d+\.\d+\.\d+$/.test(host);
}

async function resolve(host: string): Promise<string[]> {
  const out: string[] = [];
  for (const type of ["A", "AAAA"]) {
    const r = await fetch(`https://cloudflare-dns.com/dns-query?name=${encodeURIComponent(host)}&type=${type}`, {
      headers: { Accept: "application/dns-json" },
      cf: { cacheTtl: 300, cacheEverything: true },
    });
    if (!r.ok) throw new Refused("could not resolve the address");
    const data = (await r.json()) as { Answer?: { type: number; data: string }[] };
    for (const a of data.Answer ?? []) if (a.type === 1 || a.type === 28) out.push(a.data);
  }
  return out;
}

/** Throws `Refused` unless `url` is a public http(s) address. */
export async function checkUrl(url: URL): Promise<void> {
  if (url.protocol !== "https:" && url.protocol !== "http:") throw new Refused("only http and https links");
  if (url.username || url.password) throw new Refused("links with credentials aren't fetched");
  if (url.port && !["80", "443", "8080", "8443"].includes(url.port)) throw new Refused("unusual port");
  const host = url.hostname.toLowerCase().replace(/\.$/, "");
  if (!host || host === "localhost" || !host.includes(".") && !host.includes(":")) throw new Refused("not a public address");
  if (PRIVATE_SUFFIXES.some((s) => host.endsWith(s))) throw new Refused("not a public address");
  if (host.startsWith("[") || host.includes(":")) {
    if (ipv6Blocked(host)) throw new Refused("not a public address");
    return;
  }
  if (isIpv4(host)) {
    if (ipv4Blocked(host)) throw new Refused("not a public address");
    return;
  }
  // Numeric forms browsers accept but that aren't dotted quads (0x7f.1, 2130706433).
  if (/^[0-9.x]+$/i.test(host)) throw new Refused("not a public address");
  const addrs = await resolve(host);
  if (addrs.length === 0) throw new Refused("the address doesn't resolve");
  for (const a of addrs) {
    if (a.includes(":") ? ipv6Blocked(a) : ipv4Blocked(a)) throw new Refused("not a public address");
  }
}

/**
 * GET `url` following up to five redirects by hand, checking each hop.
 * Resolves to the final response and its URL.
 */
export async function safeFetch(
  url: string,
  init: { headers?: Record<string, string>; method?: string; timeoutMs: number },
): Promise<{ resp: Response; finalUrl: string }> {
  const signal = AbortSignal.timeout(init.timeoutMs);
  let current = new URL(url);
  for (let hop = 0; hop <= MAX_REDIRECTS; hop++) {
    await checkUrl(current);
    const headers: Record<string, string> = { ...init.headers };
    // Vocaroo's media server only answers requests that come from its own site.
    if (current.hostname.endsWith("vocaroo.com")) headers.Referer = "https://vocaroo.com/";
    const resp = await fetch(current.toString(), { method: init.method ?? "GET", headers, redirect: "manual", signal });
    if (resp.status >= 300 && resp.status < 400 && resp.headers.get("Location")) {
      resp.body?.cancel();
      current = new URL(resp.headers.get("Location")!, current);
      continue;
    }
    return { resp, finalUrl: current.toString() };
  }
  throw new Refused("too many redirects");
}

/** Read at most `max` bytes of `resp`'s body. `truncate`: keep the first `max` bytes instead of failing. */
export async function readCapped(resp: Response, max: number, truncate: boolean): Promise<Uint8Array> {
  const len = Number(resp.headers.get("Content-Length") ?? "0");
  if (!truncate && len > max) {
    resp.body?.cancel();
    throw new Refused("too large");
  }
  const reader = resp.body?.getReader();
  if (!reader) return new Uint8Array();
  const chunks: Uint8Array[] = [];
  let total = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    chunks.push(value);
    total += value.byteLength;
    if (total >= max) {
      reader.cancel();
      if (!truncate) throw new Refused("too large");
      break;
    }
  }
  const out = new Uint8Array(Math.min(total, max));
  let at = 0;
  for (const c of chunks) {
    const n = Math.min(c.byteLength, out.length - at);
    out.set(c.subarray(0, n), at);
    at += n;
    if (at >= out.length) break;
  }
  return out;
}
