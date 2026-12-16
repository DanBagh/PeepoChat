// Serves webapp/dist on http://localhost:8788 for local testing (build first).
import { join, normalize } from "node:path";

const dist = join(import.meta.dir, "dist");
const port = Number(process.env.PORT ?? 8788);

Bun.serve({
  port,
  async fetch(req) {
    let path = decodeURIComponent(new URL(req.url).pathname);
    if (path.endsWith("/")) path += "index.html";
    const file = Bun.file(join(dist, normalize(path)));
    if (!(await file.exists())) return new Response("Not found", { status: 404 });
    return new Response(file, { headers: { "Cache-Control": "no-store" } });
  },
});
console.log(`PeepoChat web: http://localhost:${port}`);
