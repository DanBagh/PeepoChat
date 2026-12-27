// Builds the browser version of PeepoChat into webapp/dist:
//   bun run build            debug build (fast to compile, big)
//   bun run build --release  small optimized build (cargo profile `web`, then wasm-opt -Oz), what gets deployed
//
// Needs the wasm32-unknown-unknown target (`rustup target add wasm32-unknown-unknown`)
// and wasm-bindgen-cli at the same version as the wasm-bindgen crate in Cargo.lock
// (`cargo install wasm-bindgen-cli --version <that version>`).
import { $ } from "bun";
import { cp, mkdir, readFile, rm, stat, writeFile } from "node:fs/promises";
import { join, dirname } from "node:path";

const release = process.argv.includes("--release");
const root = join(import.meta.dir, "..");
const dist = join(import.meta.dir, "dist");
const targetDir = process.env.CARGO_TARGET_DIR ?? join(root, "target");
// Cargo names the dev profile's folder "debug".
const profile = release ? "web" : "debug";

$.cwd(root);
if (release) {
  // A deployed build carries the version of the newest section of the changelog, like a tagged desktop build.
  const version = (await readFile(join(root, "CHANGELOG.md"), "utf8")).match(/^## \[(\d[^\]]*)\]/m)?.[1];
  if (version) process.env.PEEPOCHAT_VERSION ??= version;
}
await $`cargo build --target wasm32-unknown-unknown ${release ? ["--profile", "web"] : []} --target-dir ${targetDir}`;

const wasm = join(targetDir, "wasm32-unknown-unknown", profile, "peepochat.wasm");
await rm(dist, { recursive: true, force: true });
await mkdir(dist, { recursive: true });
const pkgTmp = join(dist, "pkg-tmp");
await $`wasm-bindgen --target web --no-typescript --out-dir ${pkgTmp} --out-name peepochat ${wasm}`;
const bindgenWasm = join(pkgTmp, "peepochat_bg.wasm");
if (release) {
  // wasm-opt from the binaryen package (node_modules/.bin).
  await $`wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals --enable-reference-types --enable-multivalue -o ${bindgenWasm} ${bindgenWasm}`.cwd(import.meta.dir);
}

// The code goes in a folder named after its hash, so it can be cached forever and
// a new build never mixes with an old one. Only index.html is fetched fresh.
const hash = new Bun.CryptoHasher("sha256").update(await readFile(bindgenWasm)).digest("hex").slice(0, 12);
const pkg = `pkg/${hash}`;
await mkdir(join(dist, "pkg"), { recursive: true });
await $`mv ${pkgTmp} ${join(dist, pkg)}`;
const html = (await readFile(join(import.meta.dir, "index.html"), "utf8")).replace("./pkg/", `./${pkg}/`);
await writeFile(join(dist, "index.html"), html);
await cp(join(import.meta.dir, "_headers"), join(dist, "_headers"));
// Sign-in redirect pages (/auth/twitch, /auth/kick): one page serves both.
await mkdir(join(dist, "auth"), { recursive: true });
for (const platform of ["twitch", "kick"]) {
  await cp(join(import.meta.dir, "auth.html"), join(dist, "auth", `${platform}.html`));
}

// The page's tab icon.
await cp(join(root, "assets", "logo.png"), join(dist, "logo.png"));

// GPUI Kit's icons: the browser build fetches /assets/icons/<name>.svg on first use
// instead of carrying all of them in the wasm.
const meta = await $`cargo metadata --format-version 1 --filter-platform wasm32-unknown-unknown`.quiet().json();
const kitAssets = meta.packages.find((p: { name: string }) => p.name === "gpui-kit-assets");
if (!kitAssets) throw new Error("gpui-kit-assets not found in cargo metadata");
await cp(join(dirname(kitAssets.manifest_path), "assets", "icons"), join(dist, "assets", "icons"), { recursive: true });

const size = (await stat(join(dist, pkg, "peepochat_bg.wasm"))).size;
console.log(`built ${profile} → ${dist} (wasm ${(size / 1024 / 1024).toFixed(1)} MiB)`);
