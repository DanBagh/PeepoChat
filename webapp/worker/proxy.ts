// Pages, images and audio from links in chat, for the browser build: a page
// can't read other sites without CORS headers, the Worker can.
//
// /api/preview?url=  the start of a page (512 KiB, like the desktop app), or for
//                    anything that isn't text, just its type and size
// /api/image?url=    an image, up to 20 MiB
// /api/media?url=    audio or video, streamed with range requests, up to 30 MiB

import { BROWSER_UA, type Env, allowed, cached, json, tooMany } from "./util";
import { Refused, readCapped, safeFetch } from "./safe_fetch";

const MAX_HTML = 512 * 1024;
const MAX_IMAGE = 20 * 1024 * 1024;
const MAX_MEDIA = 30 * 1024 * 1024;
const TIMEOUT_MS = 15_000;

function target(url: URL): string | null {
  const t = url.searchParams.get("url");
  if (!t || t.length > 4096) return null;
  try {
    return new URL(t).toString();
  } catch {
    return null;
  }
}

function failed(err: unknown): Response {
  if (err instanceof Refused) return json({ error: err.message }, 403);
  if (err instanceof DOMException && (err.name === "TimeoutError" || err.name === "AbortError")) {
    return json({ error: "the site took too long" }, 504);
  }
  return json({ error: "could not fetch the link" }, 502);
}

function isText(type: string): boolean {
  return /^text\/|html|xml|json|javascript/.test(type) || type === "";
}

export async function preview(req: Request, env: Env, ctx: ExecutionContext, url: URL): Promise<Response> {
  const link = target(url);
  if (!link) return json({ error: "missing or bad url" }, 400);
  return cached(req, ctx, async () => {
    if (!(await allowed(req, env.LIMITER))) return tooMany();
    try {
      const { resp, finalUrl } = await safeFetch(link, {
        timeoutMs: TIMEOUT_MS,
        headers: {
          "User-Agent": BROWSER_UA,
          Accept: req.headers.get("Accept") ?? "text/html,application/xhtml+xml;q=0.9,*/*;q=0.5",
          "Accept-Language": "en-US,en;q=0.8",
        },
      });
      const type = (resp.headers.get("Content-Type") ?? "").toLowerCase();
      const headers: Record<string, string> = {
        "Content-Type": type || "application/octet-stream",
        "X-Final-Url": finalUrl,
        "X-Upstream-Status": String(resp.status),
        // A day for pages that worked; failures are retried sooner.
        "Cache-Control": resp.ok ? "public, max-age=3600" : "public, max-age=300",
      };
      const length = resp.headers.get("Content-Length");
      if (length) headers["X-Upstream-Length"] = length;
      if (!isText(type)) {
        resp.body?.cancel();
        return new Response(null, { status: resp.status, headers });
      }
      const body = await readCapped(resp, MAX_HTML, true);
      return new Response(body, { status: resp.status, headers });
    } catch (err) {
      return failed(err);
    }
  });
}

export async function image(req: Request, env: Env, ctx: ExecutionContext, url: URL): Promise<Response> {
  const link = target(url);
  if (!link) return json({ error: "missing or bad url" }, 400);
  return cached(req, ctx, async () => {
    if (!(await allowed(req, env.IMAGE_LIMITER))) return tooMany();
    try {
      const { resp } = await safeFetch(link, {
        timeoutMs: TIMEOUT_MS,
        headers: { "User-Agent": BROWSER_UA, Accept: "image/avif,image/webp,image/*;q=0.9,*/*;q=0.5" },
      });
      if (!resp.ok) {
        resp.body?.cancel();
        return json({ error: `the site answered ${resp.status}` }, resp.status === 404 ? 404 : 502, {
          "Cache-Control": "public, max-age=300",
        });
      }
      const type = (resp.headers.get("Content-Type") ?? "").toLowerCase();
      if (!type.startsWith("image/") && type !== "application/octet-stream" && type !== "") {
        resp.body?.cancel();
        return json({ error: "not an image" }, 415, { "Cache-Control": "public, max-age=300" });
      }
      const body = await readCapped(resp, MAX_IMAGE, false);
      return new Response(body, {
        headers: {
          "Content-Type": type || "application/octet-stream",
          "Cache-Control": "public, max-age=86400",
          "X-Content-Type-Options": "nosniff",
        },
      });
    } catch (err) {
      return failed(err);
    }
  });
}

export async function media(req: Request, env: Env, url: URL): Promise<Response> {
  const link = target(url);
  if (!link) return json({ error: "missing or bad url" }, 400);
  if (!(await allowed(req, env.LIMITER))) return tooMany();
  try {
    const headers: Record<string, string> = { "User-Agent": BROWSER_UA, Accept: "audio/*,video/*;q=0.9,*/*;q=0.5" };
    const range = req.headers.get("Range");
    if (range) headers.Range = range;
    const { resp } = await safeFetch(link, { timeoutMs: TIMEOUT_MS, headers });
    const type = (resp.headers.get("Content-Type") ?? "").toLowerCase();
    if (!resp.ok || !(type.startsWith("audio/") || type.startsWith("video/") || type === "application/octet-stream")) {
      resp.body?.cancel();
      return json({ error: resp.ok ? "not audio" : `the site answered ${resp.status}` }, resp.ok ? 415 : 502);
    }
    // The whole file's size: from Content-Range for a partial answer.
    const total = Number(resp.headers.get("Content-Range")?.split("/")[1] ?? resp.headers.get("Content-Length") ?? "0");
    if (total > MAX_MEDIA) {
      resp.body?.cancel();
      return json({ error: "File too large (max 30 MB)" }, 413);
    }
    const out = new Headers({ "Content-Type": type, "Cache-Control": "public, max-age=3600", "X-Content-Type-Options": "nosniff" });
    for (const h of ["Content-Length", "Content-Range", "Accept-Ranges"]) {
      const v = resp.headers.get(h);
      if (v) out.set(h, v);
    }
    return new Response(resp.body, { status: resp.status, headers: out });
  } catch (err) {
    return failed(err);
  }
}
