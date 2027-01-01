// The site's Worker. Static files are served from ./dist; only /api/* comes
// here (see run_worker_first in wrangler.jsonc).

import { auth } from "./auth";
import { kick } from "./kick";
import { image, media, preview } from "./proxy";
import { type Env, json } from "./util";

export default {
  async fetch(req: Request, env: Env, ctx: ExecutionContext): Promise<Response> {
    const url = new URL(req.url);
    const path = url.pathname;
    if (path.startsWith("/api/auth/")) return auth(req, env, url);
    if (path.startsWith("/api/kick/") || path.startsWith("/api/news/")) return kick(req, env, ctx, url);
    if (req.method !== "GET" && req.method !== "HEAD") return json({ error: "method_not_allowed" }, 405);
    switch (path) {
      case "/api/preview":
        return preview(req, env, ctx, url);
      case "/api/image":
        return image(req, env, ctx, url);
      case "/api/media":
        return media(req, env, url);
      default:
        return json({ error: "not_found" }, 404);
    }
  },
} satisfies ExportedHandler<Env>;
