#!/usr/bin/env node
// Minimal npm registry stub for local smoke testing of the @holon-run
// distribution. Implements just enough of the npm registry protocol for
// `npm publish`, `npm install`, and `npx` to exercise real resolution:
//
//   GET  /-/ping               liveness
//   GET  /<name>               packument (versions, dist-tags)
//   GET  /<name>/-/<tarball>   tarball download
//   PUT  /<name>               publish (version merge + tarball storage)
//
// No auth: credentials the client sends are accepted and ignored. npm's
// client-side "must be logged in" publish check is satisfied by pointing
// `--userconfig` at a file with a dummy token for this registry. Serving
// the exact bytes npm published keeps dist.integrity checks intact.
//
// Usage: node stub-registry.mjs <storage-dir> <port-or-0>
//
// Port 0 asks the kernel for an ephemeral port (useful when other local
// registries may already hold common ports); the actually bound port is
// printed on the startup line for callers to read back.

import { createReadStream, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { basename, join } from 'node:path';

const storage = process.argv[2];
const port = Number(process.argv[3]);
if (!storage || !Number.isInteger(port) || port < 0) {
  console.error('usage: node stub-registry.mjs <storage-dir> <port-or-0>');
  process.exit(2);
}

mkdirSync(join(storage, 'docs'), { recursive: true });

const docPath = (name) => join(storage, 'docs', `${encodeURIComponent(name)}.json`);
// npm keys scoped-package publish attachments as "<scope>/<name>-<version>.tgz",
// so tarballs are stored under a per-package directory (keyed by the encoded
// package name) using only the basename. This keeps storage collision-free
// across scopes and makes the served dist.tarball URLs canonical.
const tarballPath = (name, file) => join(storage, 'tarballs', encodeURIComponent(name), file);

function readBody(request) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    request.on('data', (chunk) => chunks.push(chunk));
    request.on('end', () => resolve(Buffer.concat(chunks)));
    request.on('error', reject);
  });
}

function sendJson(response, status, payload) {
  const body = JSON.stringify(payload);
  response.writeHead(status, { 'content-type': 'application/json' });
  response.end(body);
}

const server = createServer(async (request, response) => {
  try {
    const pathname = decodeURIComponent(new URL(request.url, 'http://localhost').pathname);
    if (request.method === 'GET' && pathname === '/-/ping') {
      sendJson(response, 200, {});
      return;
    }
    if (request.method === 'PUT') {
      const name = pathname.replace(/^\//, '');
      if (!name || name.startsWith('-') || name.includes('/-/')) {
        sendJson(response, 400, { error: `bad publish path: ${pathname}` });
        return;
      }
      const body = JSON.parse((await readBody(request)).toString('utf8'));
      if (body.name !== name) {
        sendJson(response, 400, { error: `name mismatch: ${body.name} vs ${name}` });
        return;
      }
      const doc = existsSync(docPath(name))
        ? JSON.parse(readFileSync(docPath(name), 'utf8'))
        : { _id: name, name, versions: {}, 'dist-tags': {} };
      const attachments = Object.entries(body._attachments || {});
      for (const [version, manifest] of Object.entries(body.versions || {})) {
        if (doc.versions[version]) {
          sendJson(response, 409, { error: `version already exists: ${name}@${version}` });
          return;
        }
        doc.versions[version] = manifest;
      }
      Object.assign(doc['dist-tags'], body['dist-tags'] || {});
      for (const [file, attachment] of attachments) {
        mkdirSync(join(storage, 'tarballs', encodeURIComponent(name)), { recursive: true });
        writeFileSync(tarballPath(name, basename(file)), Buffer.from(attachment.data, 'base64'));
      }
      // npm publishes exactly one version per PUT, so a single attachment
      // identifies the tarball for every version in this request. The client
      // does not know the final tarball URL, so point dist.tarball at the
      // exact bytes this server stores; client-provided dist.integrity is
      // preserved because those bytes are served unchanged. Only the
      // versions of this request are rewritten: earlier versions keep their
      // own tarball URLs, and rewriting those too would cross-link every
      // version to the newest tarball and fail dist.integrity for
      // exact-version installs of older versions (the smoke's npx round
      // does exactly that after republishing newer smoke versions).
      if (attachments.length === 1) {
        const tarball = basename(attachments[0][0]);
        for (const manifest of Object.values(body.versions || {})) {
          manifest.dist = { ...(manifest.dist || {}) };
          manifest.dist.tarball = `http://127.0.0.1:${boundPort}/${name}/-/${tarball}`;
        }
      }
      writeFileSync(docPath(name), JSON.stringify(doc));
      sendJson(response, 201, { ok: true, id: name });
      return;
    }
    if (request.method === 'GET') {
      const tarball = pathname.match(/^\/(.+)\/-\/([^/]+)$/);
      if (tarball) {
        const name = tarball[1];
        const file = tarball[2];
        if (!existsSync(tarballPath(name, file))) {
          sendJson(response, 404, { error: `no such tarball: ${name}/-/${file}` });
          return;
        }
        response.writeHead(200, { 'content-type': 'application/octet-stream' });
        createReadStream(tarballPath(name, file)).pipe(response);
        return;
      }
      const name = pathname.replace(/^\//, '').replace(/\/$/, '');
      if (name && !name.startsWith('-') && existsSync(docPath(name))) {
        response.writeHead(200, { 'content-type': 'application/json' });
        response.end(readFileSync(docPath(name), 'utf8'));
        return;
      }
      sendJson(response, 404, { error: `not found: ${name}` });
      return;
    }
    sendJson(response, 405, { error: `method not allowed: ${request.method}` });
  } catch (error) {
    sendJson(response, 500, { error: error.message });
  }
});

let boundPort = port;
server.listen(port, '127.0.0.1', () => {
  boundPort = server.address().port;
  console.log(`stub registry listening on http://127.0.0.1:${boundPort} (storage: ${storage})`);
});
