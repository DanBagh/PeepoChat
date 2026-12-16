// Kick sign-in needs the app's client secret for the token exchange and for
// refreshing, so those two calls go through here instead of the browser. The
// secret is a Worker secret and never reaches the client.

import { type Env, json } from "./util";

const KICK_TOKEN = "https://id.kick.com/oauth/token";

/** /api/auth/kick/token and /api/auth/kick/refresh. */
export async function auth(req: Request, env: Env, url: URL): Promise<Response> {
  switch (url.pathname) {
    case "/api/auth/kick/token":
      return kick(req, env, url, (b) => {
        if (typeof b.code !== "string" || typeof b.code_verifier !== "string") return null;
        // Only this site's own redirect page.
        if (b.redirect_uri !== `${url.origin}/auth/kick`) return null;
        return {
          grant_type: "authorization_code",
          code: b.code,
          code_verifier: b.code_verifier,
          redirect_uri: b.redirect_uri,
        };
      });
    case "/api/auth/kick/refresh":
      return kick(req, env, url, (b) =>
        typeof b.refresh_token === "string" ? { grant_type: "refresh_token", refresh_token: b.refresh_token } : null,
      );
    default:
      return json({ error: "not_found" }, 404);
  }
}

async function kick(
  req: Request,
  env: Env,
  url: URL,
  form: (body: Record<string, unknown>) => Record<string, string> | null,
): Promise<Response> {
  if (req.method !== "POST") return json({ error: "method_not_allowed" }, 405);
  // Same-site calls only: browsers always send Origin on a POST.
  if (req.headers.get("Origin") !== url.origin) return json({ error: "forbidden" }, 403);
  if (!env.PEEPOCHAT_KICK_CLIENT_ID || !env.PEEPOCHAT_KICK_CLIENT_SECRET) {
    return json({ error: "Kick sign-in isn't set up on this server" }, 503);
  }
  let body: Record<string, unknown>;
  try {
    body = await req.json();
  } catch {
    return json({ error: "invalid_request" }, 400);
  }
  const fields = form(body ?? {});
  if (!fields) return json({ error: "invalid_request" }, 400);
  const resp = await fetch(KICK_TOKEN, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded", Accept: "application/json" },
    body: new URLSearchParams({
      ...fields,
      client_id: env.PEEPOCHAT_KICK_CLIENT_ID,
      client_secret: env.PEEPOCHAT_KICK_CLIENT_SECRET,
    }),
  });
  const text = await resp.text();
  // Kick answers some refusals with an empty body; give the app something to show.
  if (!resp.ok && !text.trim()) {
    return json({ error: `Kick refused the sign-in (${resp.status}). Try again.` }, resp.status);
  }
  return new Response(text, {
    status: resp.status,
    headers: { "Content-Type": resp.headers.get("Content-Type") ?? "application/json", "Cache-Control": "no-store" },
  });
}
