// Helpers shared by the Worker's routes.

export interface Env {
  ASSETS: Fetcher;
  PEEPOCHAT_KICK_CLIENT_ID: string;
  PEEPOCHAT_KICK_CLIENT_SECRET: string;
  /** Requests per client per minute for pages, media and Kick (wrangler.jsonc). */
  LIMITER?: RateLimit;
  /** Requests per client per minute for images, which come in bursts. */
  IMAGE_LIMITER?: RateLimit;
}

export const BROWSER_UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

export function json(body: unknown, status: number, headers: HeadersInit = {}): Response {
  return Response.json(body, { status, headers: { "Cache-Control": "no-store", ...headers } });
}

/** Whether the calling client is still under `limiter`'s budget. */
export async function allowed(req: Request, limiter: RateLimit | undefined): Promise<boolean> {
  if (!limiter) return true;
  const key = req.headers.get("CF-Connecting-IP") ?? "unknown";
  const { success } = await limiter.limit({ key });
  return success;
}

export function tooMany(): Response {
  return json({ error: "Too many requests, slow down." }, 429, { "Retry-After": "30" });
}

/**
 * Serve GET requests for `req` from the edge cache, else run `make` and
 * cache what it returns when that says it may be cached (Cache-Control).
 */
export async function cached(req: Request, ctx: ExecutionContext, make: () => Promise<Response>): Promise<Response> {
  if (req.method !== "GET") return make();
  const cache = caches.default;
  const key = new Request(req.url, { method: "GET" });
  const hit = await cache.match(key);
  if (hit) return hit;
  const resp = await make();
  if (resp.ok && /max-age=[1-9]/.test(resp.headers.get("Cache-Control") ?? "")) {
    ctx.waitUntil(cache.put(key, resp.clone()));
  }
  return resp;
}
