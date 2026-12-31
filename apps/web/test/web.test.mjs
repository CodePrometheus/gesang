import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const distDir = path.resolve(here, "../dist");

test("production dist directory contains self-contained PWA assets and zero inline scripts", () => {
  for (const name of [
    "index.html",
    "theme-init.js",
    "manifest.webmanifest",
    "sw.js",
    "gesang-flower-light.svg",
    "gesang-flower-dark.svg",
  ]) {
    assert.equal(fs.existsSync(path.join(distDir, name)), true, `dist/${name} must exist`);
  }

  const html = fs.readFileSync(path.join(distDir, "index.html"), "utf8");
  assert.match(html, /<meta name="color-scheme" content="light dark"/);
  assert.match(html, /<script src="\/theme-init\.js"><\/script>/);
  assert.doesNotMatch(html, /<script(?![^>]*\bsrc=)[^>]*>/i, "index.html must not contain inline scripts");
  assert.match(html, /rel="manifest" href="\/manifest\.webmanifest"/);
});

test("static HTTP server serves built PWA assets cleanly", async () => {
  const mime = new Map([
    [".html", "text/html; charset=utf-8"],
    [".js", "text/javascript; charset=utf-8"],
    [".css", "text/css; charset=utf-8"],
    [".svg", "image/svg+xml"],
    [".webmanifest", "application/manifest+json"],
  ]);

  const server = http.createServer((req, res) => {
    const reqPath = (req.url ?? "/").split("?")[0] ?? "/";
    const rel = reqPath === "/" ? "index.html" : reqPath.replace(/^\/+/, "");
    const filePath = path.join(distDir, rel);
    if (!filePath.startsWith(distDir) || !fs.existsSync(filePath)) {
      res.writeHead(404);
      res.end("Not found");
      return;
    }
    const ext = path.extname(filePath);
    res.writeHead(200, { "Content-Type": mime.get(ext) ?? "application/octet-stream" });
    fs.createReadStream(filePath).pipe(res);
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const addr = server.address();
  assert(addr && typeof addr === "object");

  try {
    const base = `http://127.0.0.1:${addr.port}`;
    const indexRes = await fetch(`${base}/`);
    assert.equal(indexRes.status, 200);
    const indexHtml = await indexRes.text();
    assert.match(indexHtml, /<div id="root"><\/div>/);

    const themeInitRes = await fetch(`${base}/theme-init.js`);
    assert.equal(themeInitRes.status, 200);
    assert.match(themeInitRes.headers.get("content-type") ?? "", /javascript/);
    assert.match(await themeInitRes.text(), /color-scheme/);

    const manifestRes = await fetch(`${base}/manifest.webmanifest`);
    assert.equal(manifestRes.status, 200);
    const manifest = await manifestRes.json();
    assert.equal(manifest.name, "Gesang");
    assert.equal(manifest.display, "standalone");

    const svgRes = await fetch(`${base}/gesang-flower-dark.svg`);
    assert.equal(svgRes.status, 200);
    const svg = await svgRes.text();
    assert.match(svg, /<svg/);
  } finally {
    await new Promise((resolve, reject) => server.close((e) => (e ? reject(e) : resolve())));
  }
});
