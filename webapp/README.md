# PeepoChat in the browser

The same GPUI app as the desktop build, compiled to `wasm32-unknown-unknown`
and drawn into one canvas by GPUI's web platform (`gpui_platform_web`, WebGPU
with a WebGL2 fallback). It is meant to be served at app.peepochat.com
(releases) and preview.peepochat.com (preview tags).

## Build and run locally

Once:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130   # must match wasm-bindgen in Cargo.lock
```

Then, from `webapp/`:

```sh
bun install              # wrangler, and binaryen for wasm-opt
bun run build            # debug build into webapp/dist (about 40 MB of wasm, compiles fast)
bun run build --release  # cargo profile `web` + wasm-opt -Oz: about 13.5 MiB (5.4 MB gzipped)
bun run serve            # http://localhost:8788
```

Always go through `bun run`, which puts `wasm-opt` from node_modules on the PATH.

## Deploy

`wrangler.jsonc` serves `dist/` as static assets. The code lives under
`pkg/<hash>/` and is cached for a year; `index.html` is always revalidated
(see `_headers`). Workers allow 25 MiB per file, and the release wasm is well under that.

```sh
bun run deploy:preview   # release build, then wrangler deploy --env preview
```

The preview environment is the Worker `peepochat-web-preview`, on
https://preview.peepochat.com (custom domain) and on its workers.dev address.
Production (app.peepochat.com) isn't configured yet.

`CARGO_TARGET_DIR` is respected, so the wasm build can share a target folder with other checkouts.

## How the port works

The desktop code is shared. Only what a browser can't do is split, with `cfg(target_family = "wasm")`:

| Area | Desktop | Browser |
| --- | --- | --- |
| Entry point (`src/main.rs`) | `gpui_kit::application()` | `single_threaded_web()`: one thread, so stable Rust and no cross-origin isolation |
| Async runtime (`src/rt/`) | tokio thread pool | the page's event loop (`spawn_local`); spawned futures need not be `Send` (`rt::MaybeSend`) |
| Timers | `tokio::time` | `setTimeout` (`rt::sleep`, `rt::timeout`, `rt::interval`) |
| Clock | `std::time::Instant` | `web_time::Instant` (std's panics in wasm); use `rt::Instant` everywhere |
| HTTP | reqwest + rustls | reqwest over `fetch` |
| WebSockets (`src/rt/ws.rs`) | tokio-tungstenite | browser `WebSocket`, same tungstenite `Message` type |
| Settings, mentions (`src/store.rs`) | files in the config folder | `localStorage` (`peepochat/config.json`, …) |
| Fonts | system fonts | Inter and Fira Mono bundled in the wasm (`assets/fonts`, SIL OFL) |
| Icons | embedded | fetched from `/assets/icons/` on first use (copied there by `build.ts`) |
| Tokens (`src/web/secrets.rs`) | OS credential store | stored with the config for now |
| Audio (`src/web/audio.rs`) | rodio | stand-in that says "Not in the browser yet" |
| Notifications, OBS detection, updater | OS | off (a page reload is the update) |
| Links | `open` | `window.open` in a new tab |

Rules for new code: use `crate::rt::{spawn, sleep, timeout, Instant}` and
`crate::rt::ws`, not tokio's timers or sockets directly. tokio's channels and
`select!` are fine on both. Check the browser build with:

```sh
cargo check --target wasm32-unknown-unknown
```

## What works now

Signed out, read-only Twitch: add a channel, 7TV sister detection, recent
history, badges, 7TV/BTTV/FFZ emotes, replies and live messages over Twitch
IRC (wss), with the channel list kept across reloads.

## Plan for the rest

Browsers enforce CORS and can't keep a client secret, so some features need a
small server. That is a Cloudflare Worker serving this build as static assets
plus a few `/api/*` routes, deployed as two environments: production
(app.peepochat.com) and preview (preview.peepochat.com). The secrets live in
the Worker (`wrangler secret put`), never in the wasm.

1. **Deploy.** The preview environment exists (see Deploy above). Still to do:
   a production environment for app.peepochat.com, and the Worker script for
   `/api/*`. In `.github/workflows/release.yml`, a job that runs on
   the same tags: `vX.Y.Z` deploys production, `vX.Y.Z-preview.N` deploys preview.
   It installs the wasm target, wasm-bindgen-cli (cached), Bun and `wasm-opt`,
   runs `bun run build --release`, then `wrangler deploy --env …` with a
   `CLOUDFLARE_API_TOKEN` secret. Serve `.wasm` with long caching under a
   versioned path; Cloudflare compresses it with brotli.
   Size: the `web` profile and `wasm-opt -Oz` took the wasm from 35 MB to
   13.5 MiB (5.4 MB gzipped). To go further, check what pulls in the most code
   (`twiggy top`). The likely candidates are TikTok's protobuf code, the
   tree-sitter/markdown parts of gpui-component and the image decoders.
2. **Sign-in.**
   - Twitch: the implicit OAuth flow with a redirect back to the app
     (`/auth/twitch`), so it needs no secret and no Worker. The device-code
     flow the desktop uses also works if id.twitch.tv allows the origin.
   - Kick and YouTube (Google): authorization code + PKCE with a redirect to
     `/auth/<platform>`. The code-for-token exchange and refreshes go
     through Worker routes (`/api/auth/kick/token`, `/api/auth/google/token`),
     which add the client secret. `auth::loopback_authorize` becomes a page
     redirect on the web.
   - Tokens: start in `localStorage`, like the config. Better later: the
     Worker keeps refresh tokens in an HttpOnly cookie session, and the page
     only ever holds short-lived access tokens.
3. **Kick.** The Pusher chat socket works from a page. kick.com's JSON API
   doesn't send CORS headers and sits behind bot protection, so channel lookup,
   history and sending go through a Worker proxy (`/api/kick/*`) limited to
   the endpoints the app uses.
4. **YouTube.** The Data API (`googleapis.com`) allows CORS, so polling live
   chat works directly. Resolving `@handle` pages and finding the live video
   scrape www.youtube.com, which doesn't allow CORS: move that to a Worker
   route, or use the Data API's `forHandle` and search instead.
5. **TikTok.** Its chat socket needs cookies and an Origin header that a page
   can't set. It would need the Worker to relay the socket (a Durable Object),
   so it comes last, if at all.
6. **Link previews.** A Worker route (`/api/preview?url=…`) fetches the page
   with the desktop's limits (size cap, timeout, a browser user agent), returns
   the parsed metadata, and caches it. It must refuse private and loopback
   addresses (SSRF) and rate-limit per client. Preview images from hosts
   without CORS go through the same route (`/api/image?url=…`).
7. **Audio.** Replace `src/web/audio.rs` with an `HTMLAudioElement` player:
   play, pause, seek and position map straight onto the `AudioState` the UI
   already draws. `<audio>` needs no CORS; the `media_url` lookups for sites
   like voca.ro go through the preview route.
8. **Settings storage.** The config and mentions already persist. Still to do:
   custom themes (today they are files in a themes folder; keep them in
   `localStorage` through `store.rs` with a list/delete API), notifications
   through the Notification API (asked for from Settings), and hiding the
   desktop-only settings (OBS detection, the themes folder, update channel).
9. **Polish.** Preload the icons the first screen uses, since the kit's web
   loader only shows a fetched icon on the next repaint. Make the window title
   set `document.title`. Handle the page being hidden (throttle the animation
   ticker). Add a "page unavailable" screen when WebGPU and WebGL2 are both missing.

Multi-threading (`gpui-kit` feature `web-threads`) needs nightly Rust and
cross-origin isolation (COOP/COEP headers). That stops images from hosts
without CORP headers from loading, so the browser build stays single-threaded.
