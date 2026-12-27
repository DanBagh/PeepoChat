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

`wrangler.jsonc` serves `dist/` as static assets, and the Worker in `worker/`
answers `/api/*`:

| Route | What for |
| --- | --- |
| `/api/auth/kick/token`, `/refresh` (`auth.ts`) | Kick sign-in, with the client secret the wasm never sees |
| `/api/kick/*` (`kick.ts`) | kick.com's API (bot protection, no CORS): channel, videos, history, user cards, emotes and the chat server lookup. Only those exact paths, no query strings, small POST bodies, short edge caching |
| `/api/preview?url=` (`proxy.ts`) | link previews: the page (512 KiB at most), with its final address in `X-Final-Url`; for a file only its size, in `X-Upstream-Length` |
| `/api/image?url=` | images from hosts without CORS (BetterTTV's CDN, link thumbnails): images only, 20 MiB, cached a day |
| `/api/media?url=` | audio that only plays on its own site (Vocaroo), streamed with Range requests |

The fetching routes go through `safe_fetch.ts`. It allows only http(s) on the
usual ports, resolves the host over DNS-over-HTTPS, and refuses private,
loopback, link-local and other reserved addresses, checking again after every
redirect. Requests are rate-limited per client (`ratelimits` in
`wrangler.jsonc`), time out after 15 s, and answers are kept in the edge
cache. `bun run typecheck` checks the Worker. The code lives under
`pkg/<hash>/` and is cached for a year; `index.html` is always revalidated
(see `_headers`). Workers allow 25 MiB per file, and the release wasm is well under that.

```sh
bun run deploy:preview   # release build, then wrangler deploy --env preview
```

The preview environment is the Worker `peepochat-web-preview`, on
https://preview.peepochat.com (custom domain) and on its workers.dev address.
Production (app.peepochat.com) isn't configured yet.

The build takes the client ids from `.env` at the repo root, like the desktop
build, but only the `*_CLIENT_ID` values go into the wasm (build.rs and
`Credentials::built_in`): everything in it is public. Kick's secret is a
Worker secret, set once per environment:

```sh
bunx wrangler secret put PEEPOCHAT_KICK_CLIENT_ID --env preview
bunx wrangler secret put PEEPOCHAT_KICK_CLIENT_SECRET --env preview
```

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
| Fonts | system fonts | Inter and Fira Mono bundled in the wasm (`assets/fonts`, SIL OFL). Inter also answers to the name gpui uses for the system UI font, so text drawn without a font can't panic (see `assets/fonts/README.md`) |
| Panics | the process exits | wasm can't unwind, so a panic leaves the app stuck mid-update: `src/web/crash.rs` covers the page with "Something went wrong" and a Reload button |
| Icons | embedded | fetched from `/assets/icons/` on first use (copied there by `build.ts`) |
| Sign-in (`src/auth.rs`, `auth::web`) | device code (Twitch), loopback redirect (Kick, YouTube) | a pop-up that redirects to `/auth/<platform>` (`auth.html`), which hands the result back over a `BroadcastChannel`. Twitch: implicit flow. Kick: code + PKCE, exchanged and refreshed by `worker.ts`. YouTube: not offered yet |
| Tokens (`src/web/secrets.rs`) | OS credential store | stored with the config for now |
| Kick API, link previews, images without CORS (`rt::kick_url`, `rt::page_url`, `rt::image_url`) | straight to the site, with a browser user agent | through the Worker's `/api/*` routes (see Deploy). No user agent is set: Firefox would turn that into a CORS preflight |
| Audio (`src/web/audio.rs`) | rodio, after downloading the file | an `<audio>` element streaming it (Vocaroo through `/api/media`) |
| Custom themes (`ui::theme::files`) | JSON files in the themes folder, reloaded when edited | `localStorage` entries (`peepochat/themes/<name>.json`); share them with Copy / Paste theme |
| Notifications, OBS detection, updater | OS | off, and their settings hidden (a page reload is the update); mentions and live channels play a sound (`src/sounds.rs`) |
| YouTube, TikTok | yes | not offered: their pages send no CORS headers |
| User cards (`ui::usercard`) | a window of their own | a panel over the chat next to the name; closes on a click outside unless pinned |
| Links | `open` | `window.open` in a new tab |
| Title bar | update button | also "Download for desktop" (the newest release's file for the visitor's OS, `src/web/download.rs`) and a GitHub link |
| Right-click | the OS sends a right-button press | also a lone `contextmenu` (Ctrl+click on a Mac, long press), turned into one by `index.html` |

Rules for new code: use `crate::rt::{spawn, sleep, timeout, Instant}` and
`crate::rt::ws`, not tokio's timers or sockets directly. tokio's channels and
`select!` are fine on both. Check the browser build with:

```sh
cargo check --target wasm32-unknown-unknown
```

## What works now

Twitch and Kick chat (history, badges, 7TV/BTTV/FFZ emotes, replies, live
messages) with sister detection, link previews, the inline audio player,
custom themes, and signing in to Twitch and Kick to send. The channel list,
accounts and themes are kept across reloads.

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
2. **Sign-in.** Twitch and Kick work (see the table). Still to do:
   - YouTube: the same as Kick (`/auth/youtube`, `/api/auth/google/token`
     and refresh), once Google raises the quota and there is a privacy policy.
   - Twitch's implicit flow has no refresh token: when the token expires
     (about two months) the user signs in again.
   - Tokens are in `localStorage` with the config. Better later: the Worker
     keeps refresh tokens in an HttpOnly cookie session, and the page only
     ever holds short-lived access tokens.
3. **Kick.** Done for reading chat (see the table). Sending goes to
   api.kick.com, which allows CORS; untested with a real account.
4. **YouTube.** The Data API (`googleapis.com`) allows CORS, so polling live
   chat works directly. Resolving `@handle` pages and finding the live video
   scrape www.youtube.com, which doesn't allow CORS: move that to a Worker
   route, or use the Data API's `forHandle` and search instead.
5. **TikTok.** Its chat socket needs cookies and an Origin header that a page
   can't set. It would need the Worker to relay the socket (a Durable Object),
   so it comes last, if at all.
6. **Link previews, images, audio, themes.** Done (see the table).
7. **Notifications.** Live notifications through the Notification API, asked
   for from Settings.
8. **Pop-outs.** The page has one window, so pop-out chats need an in-page
   version, as Settings and user cards have.
9. **Polish.** Preload the icons the first screen uses, since the kit's web
   loader only shows a fetched icon on the next repaint. Make the window title
   set `document.title`. Handle the page being hidden (throttle the animation
   ticker). Add a "page unavailable" screen when WebGPU and WebGL2 are both missing.

Multi-threading (`gpui-kit` feature `web-threads`) needs nightly Rust and
cross-origin isolation (COOP/COEP headers). That stops images from hosts
without CORP headers from loading, so the browser build stays single-threaded.
