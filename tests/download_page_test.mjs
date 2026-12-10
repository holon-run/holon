import assert from "node:assert/strict";
import { execFile as execFileCallback } from "node:child_process";
import { createHash } from "node:crypto";
import { access, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { arch, platform, tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { promisify } from "node:util";
import { showDownloadPage } from "../deploy/getholon-download/download.mjs";

const execFile = promisify(execFileCallback);
const pageFiles = new URL("../deploy/getholon-download/", import.meta.url);
const homepage = new URL("../deploy/getholon.cn/index.html", import.meta.url);
const installer = await readFile(new URL("../install.sh", import.meta.url));
const digest = bytes => createHash("sha256").update(bytes).digest("hex");
const json = value => JSON.stringify(value) + "\n";
const tags = ["v1.9.0", "v1.10.0"];
const assets = [
  ["holon-darwin-amd64.tar.gz", "cli", "macos", "amd64"],
  ["holon-darwin-arm64.tar.gz", "cli", "macos", "arm64"],
  ["holon-linux-amd64.tar.gz", "cli", "linux", "amd64"],
];
const archiveName = assets.find(([, , os, cpu]) =>
  os === (platform() === "darwin" ? "macos" : "linux") && cpu === (arch() === "x64" ? "amd64" : arch())
)?.[0];
assert.ok(archiveName, `unsupported fixture platform: ${platform()}/${arch()}`);

const curlWrapper = `#!/bin/sh
set -eu
# The last argument of each installer request is the URL. Keep the original URL
# in the trace and allow the exact default GitHub route only in its own case.
for url do :; done
printf '%s\\n' "$url" >> "$FIXTURE_CURL_TRACE"
if [ "\${FIXTURE_GITHUB:-}" = 1 ]; then
  case "$url" in
    https://github.com/holon-run/holon/releases/latest|https://github.com/holon-run/holon/releases/download/*)
      remaining=$#
      for arg do
        shift
        remaining=$((remaining - 1))
        [ "$remaining" -eq 0 ] || set -- "$@" "$arg"
      done
      set -- "$@" "$FIXTURE_MIRROR/github/\${url#https://github.com/}"
      ;;
  esac
fi
# No direct connections, ~/.curlrc, HTTPS tunnels, or non-HTTP redirects.
exec "$FIXTURE_CURL" -q --proxy "$FIXTURE_PROXY" --noproxy '' \\
  --proto '=http' --proto-redir '=http' --max-time 10 "$@"
`;

async function fixture(t) {
  const root = await mkdtemp(join(tmpdir(), "holon-download-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const fixtures = new Map();
  for (const tag of tags) {
    const binary = join(root, "holon");
    const archive = join(root, "archive.tar.gz");
    // Executable stand-in: still exercises the unmodified installer, native tar,
    // hashing, platform selection and installed command on each runner.
    await writeFile(binary, `#!/bin/sh\n[ "$1" = --version ] && printf '%s\\n' 'holon ${tag.slice(1)}'\n`);
    await execFile("tar", ["-czf", archive, "-C", root, "holon"]);
    const bytes = await readFile(archive);
    const dmg = `Holon-${tag.slice(1)}.dmg`;
    const android = `holon-android-${tag}`;
    const files = new Map([
      [dmg, ["dmg", "macos", "universal", Buffer.from("DMG fixture")]],
      [`${dmg}.sha256`, ["checksum", "macos", "universal", Buffer.from("DMG checksum fixture")]],
      [`${android}.apk`, ["apk", "android", "any", Buffer.from("APK fixture")]],
      [`${android}.sha256`, ["checksum", "android", "any", Buffer.from("APK checksum fixture")]],
      ["install.sh", ["installer", "any", "any", installer]],
      ["install.sh.sha256", ["checksum", "any", "any", Buffer.from(`${digest(installer)}  install.sh\n`)]],
      ["checksums.txt", ["checksum", "any", "any",
        Buffer.from(assets.map(([name]) => `${digest(bytes)}  ${name}\n`).join(""))]],
      ...assets.map(([name, ...attributes]) => [name, [...attributes, bytes]]),
    ]);
    const manifest = {
      schema_version: 1, tag, published_at: "2026-11-30T23:19:30Z",
      assets: [...files.keys()].sort().map(name => {
        const [kind, platform, arch, bytes] = files.get(name);
        return { name, kind, platform, arch, size: bytes.length, sha256: digest(bytes) };
      }),
    };
    fixtures.set(tag, { manifest, files });
  }

  const trace = [];
  const routes = new Map();
  // The proxy shares the actual fixture route table but never forwards requests.
  // Log both received requests and redirects served, even when not followed.
  const serve = (req, res, url) => {
    const { body, location, type } = routes.get(url) || {};
    const status = location ? 302 : body === undefined ? 404 : 200;
    trace.push({ method: req.method, url, status, ...(location && { location }) });
    res.writeHead(status, {
      ...(location && { Location: location }),
      ...(type && { "Content-Type": type }),
      ...(url === pointer || url.endsWith("/manifest.json") ? { "Access-Control-Allow-Origin": page } : {}),
    });
    res.end(body);
  };
  const listen = async handler => {
    const server = createServer(handler);
    server.on("connect", (_req, socket) => socket.destroy());
    await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
    t.after(() => {
      server.closeAllConnections();
      return new Promise(resolve => server.close(resolve));
    });
    return `http://127.0.0.1:${server.address().port}`;
  };
  const page = await listen((req, res) => serve(req, res, page + req.url));
  const mirror = await listen((req, res) => serve(req, res, mirror + req.url));
  const proxy = await listen((req, res) => serve(req, res, req.url));
  const pageUrl = `${page}/`;
  const pagePath = `${page}/download/`;
  const config = `${pagePath}config.json`;
  const pointer = `${mirror}/cn/releases/latest.json`;
  const fixed = tag => `${mirror}/cn/releases/download/${tag}`;
  const manifestUrl = tag => `${fixed(tag)}/manifest.json`;
  routes.set(pageUrl, { body: await readFile(homepage), type: "text/html; charset=utf-8" });
  for (const [file, type] of Object.entries({
    "index.html": "text/html; charset=utf-8",
    "config.json": "application/json",
    "style.css": "text/css",
    "download.mjs": "text/javascript",
  })) {
    routes.set(`${pagePath}${file}`, { body: await readFile(new URL(file, pageFiles)), type });
  }
  for (const [tag, { manifest, files }] of fixtures) {
    routes.set(manifestUrl(tag), { body: json(manifest) });
    for (const [file, attributes] of files) routes.set(`${fixed(tag)}/${file}`, { body: attributes.at(-1) });
  }
  const setPointer = (tag, overrides = {}) => routes.set(pointer, { body: json({
    schema_version: 1, tag, manifest_sha256: digest(routes.get(manifestUrl(tag)).body), ...overrides,
  }) });
  const enable = (tag = tags[0], options = {}) => {
    routes.set(config, { body: json({ mirror_base: `${mirror}/cn/`, ...options }) });
    setPointer(tag);
  };

  const curlPath = (await execFile("sh", ["-c", "command -v curl"])).stdout.trim();
  const bin = join(root, "bin");
  await mkdir(bin);
  await writeFile(join(bin, "curl"), curlWrapper, { mode: 0o755 });
  const dirs = async name => {
    const home = join(root, name);
    const temp = join(home, "tmp");
    await mkdir(temp, { recursive: true });
    return { home, temp, binary: join(home, ".local/bin/holon") };
  };
  const curlTrace = join(root, "curl.log");
  const run = async (command, { home, temp }, github = false) => {
    await writeFile(curlTrace, "");
    const result = await execFile("sh", ["-c", command], {
      cwd: home, timeout: 15000,
      env: {
        PATH: `${bin}:/usr/bin:/bin:/usr/sbin:/sbin`, HOME: home, TMPDIR: temp,
        FIXTURE_CURL: curlPath, FIXTURE_CURL_TRACE: curlTrace, FIXTURE_PROXY: proxy,
        FIXTURE_MIRROR: mirror, FIXTURE_GITHUB: github ? "1" : "0",
      },
    }).catch(error => error);
    assert.deepEqual(await readdir(temp), [], "temporary files must be removed");
    return { ...result, requests: (await readFile(curlTrace, "utf8")).trim().split("\n").filter(Boolean) };
  };

  const realFetch = globalThis.fetch;
  const view = async () => {
    globalThis.fetch = async (url, options) => {
      assert.ok([page, mirror].includes(new URL(url).origin), `unexpected page request: ${url}`);
      assert.equal(options?.redirect, "error", `redirect policy not set for ${url}`);
      return realFetch(url, options);
    };
    try {
      const html = await (await fetch(pageUrl, { redirect: "error" })).text();
      assert.match(html, /<section id="release" hidden\b/u);
      assert.match(html, /href="https:\/\/github\.com\/holon-run\/holon\/releases"/u);
      const elements = new Map([...html.matchAll(/<[^<>]+ id="([^"]+)"([^<>]*)>/gu)].map(([, id, attrs]) =>
        [id, { hidden: /\bhidden\b/u.test(attrs), textContent: "", addEventListener() {} }]));
      const stylesheet = html.match(/<link rel="stylesheet" href="([^"]+)"/u)?.[1];
      const module = html.match(/<script type="module" src="([^"]+)"/u)?.[1];
      assert.ok(stylesheet && module, "homepage must load the download assets");
      for (const path of [stylesheet, module]) {
        assert.ok((await fetch(new URL(path, pageUrl), { redirect: "error" })).ok);
      }
      await showDownloadPage({ URL: pageUrl, getElementById: id => elements.get(id) }, config);
      const get = id => elements.get(id);
      return { hidden: get("release").hidden, command: get("command").textContent, get };
    } finally {
      globalThis.fetch = realFetch;
    }
  };
  const urls = () => trace.splice(0).map(entry => entry.url);
  const pageRequests = [pageUrl, `${pagePath}style.css`, `${pagePath}download.mjs`, config];
  return { page, mirror, pointer, fixed, manifestUrl, fixtures, routes, trace, urls, pageRequests,
    setPointer, enable, dirs, run, view };
}

test("the legacy download page points to the filing and download homepage", async () => {
  const redirect = await readFile(new URL("index.html", pageFiles), "utf8");
  assert.match(redirect, /<meta http-equiv="refresh" content="0; url=\/">/u);
  assert.match(redirect, /<a href="\/">/u);
  assert.match(await readFile(homepage, "utf8"), /href="https:\/\/beian\.miit\.gov\.cn\/"/u);
});

async function version({ binary }, tag) {
  const { stdout } = await execFile(binary, ["--version"]);
  assert.equal(stdout.trim(), `holon ${tag.slice(1)}`);
}

test("same-origin metadata is opt-in and leaves install and asset URLs on the CDN", async t => {
  const f = await fixture(t);
  const tag = tags[0];
  const pointer = `${f.page}/releases/latest.json`;
  const manifestUrl = `${f.page}/releases/download/${tag}/manifest.json`;
  const cdn = "https://cdn.example.invalid/holon";

  f.enable(tag);
  f.routes.set(pointer, f.routes.get(f.pointer));
  f.routes.set(manifestUrl, f.routes.get(f.manifestUrl(tag)));
  for (const options of [{}, { same_origin_metadata: false }, { same_origin_metadata: "true" }]) {
    f.enable(tag, options);
    assert.equal((await f.view()).hidden, false);
    assert.deepEqual(f.urls(), [...f.pageRequests, f.pointer, f.manifestUrl(tag)]);
  }

  f.enable(tag, { mirror_base: `${cdn}/`, same_origin_metadata: true });
  const view = await f.view();
  assert.equal(view.hidden, false);
  assert.equal(view.get("release-title").textContent, `稳定版 ${tag}`);
  const base = `${cdn}/releases/download`;
  assert.ok(view.command.includes(`'${base}/${tag}/install.sh'`));
  assert.ok(view.command.includes(`HOLON_DOWNLOAD_BASE='${base}'`));
  assert.ok(view.command.includes(`--version '${tag}' --no-app`));
  for (const [id, file] of Object.entries({
    dmg: "Holon-1.9.0.dmg",
    "dmg-checksum": "Holon-1.9.0.dmg.sha256",
    apk: "holon-android-v1.9.0.apk",
    "apk-checksum": "holon-android-v1.9.0.sha256",
  })) {
    assert.equal(view.get(id).href, `${base}/${tag}/${file}`);
  }
  assert.deepEqual(f.urls(), [...f.pageRequests, pointer, manifestUrl]);
});

test("same-origin metadata errors hide every install/download option without CDN fallback", async t => {
  const f = await fixture(t);
  const tag = tags[0];
  const pointer = `${f.page}/releases/latest.json`;
  const manifestUrl = `${f.page}/releases/download/${tag}/manifest.json`;
  const cdnManifest = f.manifestUrl(tag);
  // Keep the mirror routes valid so an unintended fallback would be observable.
  f.enable(tag, { same_origin_metadata: true });

  async function hidden(expected) {
    const view = await f.view();
    assert.equal(view.hidden, true);
    assert.equal(view.command, "");
    for (const id of ["dmg", "dmg-checksum", "apk", "apk-checksum"]) {
      assert.equal(view.get(id).href, undefined);
    }
    assert.deepEqual(f.urls(), [...f.pageRequests, ...expected]);
  }

  await hidden([pointer]); // Missing pointer.
  f.routes.set(pointer, { location: f.pointer });
  await hidden([pointer]);
  f.routes.set(pointer, f.routes.get(f.pointer));
  await hidden([pointer, manifestUrl]); // Missing manifest.
  f.routes.set(manifestUrl, { location: cdnManifest });
  await hidden([pointer, manifestUrl]);
  f.routes.set(manifestUrl, { body: `${f.routes.get(cdnManifest).body}\n` });
  await hidden([pointer, manifestUrl]); // Valid JSON, different bytes.

  f.enable(tag, { mirror_base: null, same_origin_metadata: true });
  await hidden([]);
});

test("disabled by default; corrupt pointer/manifest and cross-origin metadata redirects fail closed", async t => {
  const f = await fixture(t);
  async function hidden(expected) {
    const view = await f.view();
    assert.equal(view.hidden, true);
    assert.equal(view.command, "");
    assert.equal(view.get("dmg").href, undefined);
    assert.equal(view.get("apk").href, undefined);
    assert.deepEqual(f.urls(), [...f.pageRequests, ...expected]);
  }
  await hidden([]);
  const tag = tags[0];
  const manifestUrl = f.manifestUrl(tag);
  f.enable();
  for (const overrides of [{tag: "v1.9.0-beta.1"}, {schema_version: 2}, {manifest_sha256: "wrong"}]) {
    f.setPointer(tag, overrides);
    await hidden([f.pointer]);
  }
  f.setPointer(tag, { manifest_sha256: "0".repeat(64) });
  await hidden([f.pointer, manifestUrl]);
  const valid = f.fixtures.get(tag).manifest;
  for (const invalid of [
    { ...valid, schema_version: 2 },
    { ...valid, tag: tags[1] },
    { ...valid, published_at: "2026-02-31T12:00:00Z" },
    { ...valid, assets: valid.assets.filter(asset => asset.name !== "install.sh") },
    { ...valid, assets: valid.assets.map(asset => asset.name === "install.sh" ? { ...asset, kind: "cli" } : asset) },
  ]) {
    f.routes.set(manifestUrl, { body: json(invalid) });
    f.setPointer(tag);
    await hidden([f.pointer, manifestUrl]);
  }
  for (const url of [f.pointer, manifestUrl]) {
    f.routes.set(manifestUrl, { body: json(valid) });
    f.setPointer(tag);
    const location = "http://outside.invalid/metadata";
    f.routes.set(url, { location });
    const view = await f.view();
    assert.equal(view.hidden, true);
    assert.equal(view.command, "");
    assert.deepEqual(f.trace.at(-1), { method: "GET", url, status: 302, location });
    assert.deepEqual(f.urls(), [...f.pageRequests, f.pointer, ...(url === manifestUrl ? [manifestUrl] : [])]);
  }
});

test("first install, reinstall, pointer upgrade and saved command for older version", async t => {
  const f = await fixture(t);
  const [old, latest] = tags;
  f.enable(old);
  const view = await f.view();
  assert.equal(view.hidden, false);
  assert.equal(view.get("dmg").href, `${f.fixed(old)}/Holon-1.9.0.dmg`);
  assert.equal(view.get("apk").href, `${f.fixed(old)}/holon-android-${old}.apk`);
  assert.deepEqual(f.urls(), [...f.pageRequests, f.pointer, f.manifestUrl(old)]);
  const home = await f.dirs("install");
  async function install(command, tag) {
    const result = await f.run(command, home);
    assert.equal(result.code, undefined, result.stderr);
    const requests = ["install.sh", archiveName, "checksums.txt"].map(file => `${f.fixed(tag)}/${file}`);
    assert.deepEqual(result.requests, requests);
    assert.deepEqual(f.urls(), requests);
    await version(home, tag);
  }
  await install(view.command, old);
  await install(view.command, old);
  f.setPointer(latest);
  const update = await f.view();
  assert.equal(update.hidden, false);
  assert.deepEqual(f.urls(), [...f.pageRequests, f.pointer, f.manifestUrl(latest)]);
  await install(update.command, latest);
  await install(view.command, old);
});

test("tampered script, checksums and archive abort without changing an installed binary", async t => {
  const f = await fixture(t);
  const [old, latest] = tags;
  f.enable(old);
  const installed = await f.dirs("installed");
  await f.run((await f.view()).command, installed);
  await version(installed, old);
  const previous = await readFile(installed.binary);
  f.setPointer(latest);
  const { command } = await f.view();
  f.urls();
  const fixed = f.fixed(latest);
  for (const [file, body, error] of [
    ["install.sh", "printf 'UNVERIFIED SCRIPT RAN\\n'\n", /安装脚本的 SHA-256 不匹配/u],
    [archiveName, "invalid archive bytes", /sha256 mismatch/u],
    ["checksums.txt", "invalid checksums bytes", /checksums\.txt/u],
  ]) {
    const url = `${fixed}/${file}`;
    const original = f.routes.get(url);
    f.routes.set(url, { body });
    const clean = await f.dirs("clean");
    for (const home of [clean, installed]) {
      const result = await f.run(command, home);
      assert.equal(result.code, 1, result.stderr);
      assert.match(result.stderr, error);
      assert.doesNotMatch(result.stdout, /UNVERIFIED SCRIPT RAN/u);
      const files = file === "install.sh" ? [file] : ["install.sh", archiveName, "checksums.txt"];
      assert.deepEqual(f.urls(), files.map(name => `${fixed}/${name}`));
    }
    await assert.rejects(access(clean.binary), { code: "ENOENT" });
    assert.deepEqual(await readFile(installed.binary), previous);
    await version(installed, old);
    f.routes.set(url, original);
  }
});

test("fixture rejects cross-origin installer redirects without egress", async t => {
  const f = await fixture(t);
  const tag = tags[0];
  f.enable();
  const { command } = await f.view();
  f.urls();
  const home = await f.dirs("redirect");
  const script = `${f.fixed(tag)}/install.sh`;
  const outside = "http://outside.invalid/asset";
  const original = f.routes.get(script);
  f.routes.set(script, { location: outside });
  assert.equal((await f.run(command, home)).code, 1);
  assert.deepEqual(f.trace.at(-1), { method: "GET", url: script, status: 302, location: outside });
  assert.deepEqual(f.urls(), [script]);
  f.routes.set(script, original);
  const archive = `${f.fixed(tag)}/${archiveName}`;
  const checksum = `${f.fixed(tag)}/checksums.txt`;
  const originalArchive = f.routes.get(archive);
  for (const asset of [archive, checksum]) {
    f.routes.set(asset, { location: outside });
    assert.equal((await f.run(command, home)).code, 1);
    assert.deepEqual(f.trace.slice(-2), [
      { method: "GET", url: asset, status: 302, location: outside },
      { method: "GET", url: outside, status: 404 },
    ]);
    assert.deepEqual(f.urls(), [script, archive, ...(asset === checksum ? [checksum] : []), outside]);
    f.routes.set(archive, originalArchive);
  }
  await assert.rejects(access(home.binary), { code: "ENOENT" });
});

test("unmodified installer still uses default GitHub release URL and latest redirect", async t => {
  const f = await fixture(t);
  const tag = tags[1];
  const path = `${f.mirror}/github/holon-run/holon/releases`;
  f.routes.set(`${path}/latest`, { location: `${path}/tag/${tag}` });
  f.routes.set(`${path}/tag/${tag}`, { body: "GitHub release fixture" });
  for (const file of [archiveName, "checksums.txt"]) {
    f.routes.set(`${path}/download/${tag}/${file}`, f.routes.get(`${f.fixed(tag)}/${file}`));
  }
  const home = await f.dirs("github");
  const script = join(home.home, "install.sh");
  await writeFile(script, installer);
  const result = await f.run(`sh "$HOME/install.sh"${platform() === "darwin" ? " --no-app" : ""}`, home, true);
  assert.equal(result.code, undefined, result.stderr);
  const github = "https://github.com/holon-run/holon/releases";
  assert.deepEqual(result.requests, [
    `${github}/latest`, `${github}/download/${tag}/${archiveName}`, `${github}/download/${tag}/checksums.txt`,
  ]);
  assert.deepEqual(f.urls(), [`${path}/latest`, `${path}/tag/${tag}`,
    `${path}/download/${tag}/${archiveName}`, `${path}/download/${tag}/checksums.txt`]);
  await version(home, tag);
});
