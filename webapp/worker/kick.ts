// The kick.com calls the browser build makes. kick.com's JSON API sits behind
// bot protection and web.kick.com sends no CORS headers, so these go through
// the Worker. Only these endpoints, nothing else on kick.com:
//
//   GET  /api/kick/v2/channels/<slug>               channel lookup, live status
//   GET  /api/kick/v2/channels/<slug>/chatroom      slow, followers-only and other modes
//   GET  /api/kick/v2/channels/<slug>/predictions/latest
//   GET  /api/kick/v2/channels/<slug>/polls         the poll that's up
//   GET  /api/kick/v2/channels/<slug>/videos        last stream's title
//   GET  /api/kick/v2/channels/<id>/messages        recent chat history
//   GET  /api/kick/v2/channels/<slug>/users/<name>  a user card
//   GET  /api/kick/emotes/<slug>                    the channel's emote sets
//   POST /api/kick/realtime/connection              which chat server to use
//   POST /api/kick/realtime/channels/<id>/chat/connection
//
// Cosmetic news needs the same for StreamDatabase, which sends no CORS headers either:
//
//   GET  /api/news/global-badges
//   GET  /api/news/global-emotes

import { BROWSER_UA, type Env, allowed, cached, json, tooMany } from "./util";

const NAME = "[A-Za-z0-9_-]{1,64}";
const ROUTES: { method: string; path: RegExp; upstream: (m: RegExpMatchArray) => string; maxAge: number }[] = [
  { method: "GET", path: new RegExp(`^/api/kick/v2/channels/(${NAME})$`), upstream: (m) => `https://kick.com/api/v2/channels/${m[1]}`, maxAge: 20 },
  { method: "GET", path: new RegExp(`^/api/kick/v2/channels/(${NAME})/chatroom$`), upstream: (m) => `https://kick.com/api/v2/channels/${m[1]}/chatroom`, maxAge: 20 },
  { method: "GET", path: new RegExp(`^/api/kick/v2/channels/(${NAME})/predictions/latest$`), upstream: (m) => `https://kick.com/api/v2/channels/${m[1]}/predictions/latest`, maxAge: 10 },
  { method: "GET", path: new RegExp(`^/api/kick/v2/channels/(${NAME})/polls$`), upstream: (m) => `https://kick.com/api/v2/channels/${m[1]}/polls`, maxAge: 10 },
  { method: "GET", path: new RegExp(`^/api/kick/v2/channels/(${NAME})/videos$`), upstream: (m) => `https://kick.com/api/v2/channels/${m[1]}/videos`, maxAge: 300 },
  { method: "GET", path: /^\/api\/kick\/v2\/channels\/(\d{1,12})\/messages$/, upstream: (m) => `https://kick.com/api/v2/channels/${m[1]}/messages`, maxAge: 5 },
  { method: "GET", path: new RegExp(`^/api/kick/v2/channels/(${NAME})/users/(${NAME})$`), upstream: (m) => `https://kick.com/api/v2/channels/${m[1]}/users/${m[2]}`, maxAge: 60 },
  { method: "GET", path: new RegExp(`^/api/kick/emotes/(${NAME})$`), upstream: (m) => `https://kick.com/emotes/${m[1]}`, maxAge: 600 },
  { method: "GET", path: /^\/api\/news\/(global-badges|global-emotes)$/, upstream: (m) => `https://api.streamdatabase.com/twitch/${m[1]}`, maxAge: 600 },
  { method: "POST", path: /^\/api\/kick\/realtime\/connection$/, upstream: () => "https://web.kick.com/api/v1/realtime/connection", maxAge: 0 },
  { method: "POST", path: /^\/api\/kick\/realtime\/channels\/(\d{1,12})\/chat\/connection$/, upstream: (m) => `https://web.kick.com/api/v1/realtime/channels/${m[1]}/chat/connection`, maxAge: 0 },
];

export async function kick(req: Request, env: Env, ctx: ExecutionContext, url: URL): Promise<Response> {
  for (const route of ROUTES) {
    const m = url.pathname.match(route.path);
    if (!m) continue;
    if (req.method !== route.method) return json({ error: "method_not_allowed" }, 405);
    if (url.search) return json({ error: "no query strings" }, 400);
    return cached(req, ctx, async () => {
      if (!(await allowed(req, env.LIMITER))) return tooMany();
      let body: string | undefined;
      if (req.method === "POST") {
        body = await req.text();
        if (body.length > 2048) return json({ error: "body too large" }, 413);
      }
      const resp = await fetch(route.upstream(m), {
        method: req.method,
        headers: { "User-Agent": BROWSER_UA, Accept: "application/json", ...(body ? { "Content-Type": "application/json" } : {}) },
        body,
        signal: AbortSignal.timeout(15_000),
      });
      const headers: Record<string, string> = {
        "Content-Type": resp.headers.get("Content-Type") ?? "application/json",
        "Cache-Control": resp.ok && route.maxAge ? `public, max-age=${route.maxAge}` : "no-store",
      };
      return new Response(resp.body, { status: resp.status, headers });
    });
  }
  return json({ error: "not_found" }, 404);
}
