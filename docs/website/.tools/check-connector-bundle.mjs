// Exercise the generated Worker for the connector catalog: the version-1
// index, per-locale pages, search indexing, and byte-identical fixed
// resources with their recorded sizes and SHA-256 digests.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import worker from "./dist/cloudflare/worker.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const index = JSON.parse(
  await readFile(path.join(here, "dist/content/connectors/index.json"), "utf8"),
);
const documents = JSON.parse(
  await readFile(path.join(here, "dist/search/documents.json"), "utf8"),
);
const env = {
  ASSETS: {
    async fetch(request) {
      const url = new URL(typeof request === "string" ? request : request.url);
      const root = path.join(here, "dist/cloudflare/assets");
      const target = path.resolve(root, "." + url.pathname);
      assert.ok(target.startsWith(root + path.sep), "asset path must stay in bundle");
      try {
        return new Response(await readFile(target));
      } catch (error) {
        if (error.code === "ENOENT") return new Response("Not found", { status: 404 });
        throw error;
      }
    },
  },
};

async function fetchRoute(route, accept = "text/html") {
  const response = await worker.fetch(
    new Request(`https://holon.invalid${route}`, {
      headers: { accept, "accept-language": route.startsWith("/zh-CN/") ? "zh-CN" : "en" },
    }),
    env,
    { waitUntil: (promise) => promise.catch((error) => { throw error; }) },
  );
  assert.equal(response.status, 200, `${route}: expected successful response`);
  return response;
}

assert.equal(index.schema, 1, "index must use schema version 1");
assert.ok(index.source.sha.length === 40, "index must pin the catalog source SHA");
assert.equal(index.basePath, "/connectors/", "index must declare the connectors basePath");
assert.ok(!("mcp" in index), "the single-array index must not carry a top-level mcp key");
assert.ok(
  index.connectors.some((entry) => entry.protocol === "openapi3"),
  "official catalog index must publish at least one openapi3 connector",
);

// The index is the one artifact clients consume directly: serve it through
// the Worker as well, byte-identical to the generated content copy.
const servedIndex = await fetchRoute("/connectors/index.json", "application/json");
assert.equal(
  Buffer.from(await servedIndex.arrayBuffer()).toString("utf8"),
  await readFile(path.join(here, "dist/content/connectors/index.json"), "utf8"),
  "served /connectors/index.json must be byte-identical to the built index",
);
for (const connector of index.connectors) {
  assert.ok(!("icon" in connector),
    "official index connector entries must keep the original key set for existing clients");
}

const iconRoutes = new Set();
for (const prefix of ["", "/zh-CN"]) {
  const directory = await fetchRoute(`${prefix}/connectors/`);
  const directoryText = await directory.text();
  assert.ok(directoryText.includes("connector-directory"), `${prefix}: directory page renders`);
  const guideLinks = directoryText.match(/<p class="connector-guide-links">([\s\S]*?)<\/p>/)?.[1];
  for (const route of [
    "/concepts/connectors-and-access",
    "/guides/connect-mcp-event-sources",
    "/guides/connect-http-connectors",
  ]) {
    const target = prefix + route;
    assert.ok(guideLinks?.includes(`href="${target}"`), `Catalog links to ${target}`);
    const page = await (await fetchRoute(target)).text();
    const content = page.split('id="docs-content"')[1];
    assert.ok(content?.includes(`href="${prefix}/connectors/"`), `${target} links back to its catalog`);
  }
  assert.ok(!directoryText.includes('class="catalog-page"'), `${prefix}: no duplicate default listing below the connector directory`);
  assert.ok(directoryText.includes("data-connector-category-filters"), `${prefix}: directory page renders category filters`);
  assert.ok(directoryText.includes('data-connector-category=""'), `${prefix}: directory page includes All category filter`);
  assert.ok(directoryText.includes("connector-catalog.js"), `${prefix}: directory page loads catalog filter script`);
  assert.ok(!directoryText.includes("connector-detail"), `${prefix}: directory must not render detail markup`);
  for (const match of directoryText.matchAll(/src="(\/connectors\/icons\/[a-z0-9-]+\.png)"/g)) {
    iconRoutes.add(match[1]);
  }
  for (const connector of index.connectors) {
    const detail = await fetchRoute(`${prefix}/connectors/${connector.id}/`);
    const detailText = await detail.text();
    // Strong detail-page assertions: the routing must not degrade to the
    // directory page (which also lists ids and versions).
    assert.ok(detailText.includes('class="connector-detail"'), `${prefix}: detail page renders detail markup`);
    assert.ok(detailText.includes("connector-categories"), `${prefix}: ${connector.id} detail renders category tags`);
    assert.ok(detailText.includes("connector-facts"), `${prefix}: detail page lists connector facts`);
    const guide = connector.protocol === "mcp" ? "connect-mcp-event-sources" : "connect-http-connectors";
    assert.ok(detailText.split('class="connector-detail"')[1]?.includes(`href="${prefix}/guides/${guide}"`),
      `${prefix}: ${connector.id} links to its setup guide`);
    for (const version of connector.versions) {
      assert.ok(detailText.includes(version.version),
        `${prefix}: ${connector.id} detail lists version ${version.version}`);
      assert.ok(detailText.includes(version.files[0].sha256.slice(0, 12)),
        `${prefix}: ${connector.id} detail shows fixed-resource digest for ${version.version}`);
    }
  }
  const document = documents.find((entry) => entry.docId === `${prefix}/connectors/`);
  assert.ok(document?.chunkCount > 0, `${prefix}: connector catalog must be indexed for search`);
}

// The single `connectors` array branches on the explicit entry protocol (and
// transport for mcp). Every protocol branch keeps its own closed field set and
// capability list.
for (const connector of index.connectors) {
  assert.ok(["openapi3", "mcp", "graphql", "jsonrpc"].includes(connector.protocol),
    "every index entry must declare an explicit protocol");
  const mcpTransports = new Set();
  for (const version of connector.versions) {
    if (connector.protocol === "openapi3") {
      assert.ok(["none", "bearer", "basic", "headers"].includes(version.auth.type), "auth type must be declared");
      if (version.auth.type === "headers") {
        assert.ok(version.auth.fields.length > 0 && version.auth.fields.every((field) => field.sensitive === true));
        assert.equal(version.auth.headers.length, version.auth.fields.length);
      }
      assert.ok(Array.isArray(version.requires.capabilities) && version.requires.capabilities.length > 0
        && version.requires.capabilities.every((capability) => ["http", "openapi3"].includes(capability)),
        "openapi3 entries must require a non-empty subset of the http/openapi3 capabilities");
    } else if (connector.protocol === "graphql") {
      assert.ok(typeof version.baseUrl === "string" && version.baseUrl.startsWith("https://"),
        "graphql entries must declare an https baseUrl");
      assert.ok(["none", "bearer", "oauth"].includes(version.auth.type), "graphql auth must be none, bearer, or oauth");
      for (const forbidden of ["apiSchema", "operations", "methods", "transport", "command", "args", "config", "credentials", "permissions"]) {
        assert.ok(!(forbidden in version), `graphql entries must not declare ${forbidden}`);
      }
      assert.deepEqual([...version.requires.capabilities].sort(), ["graphql", "http"],
        "graphql entries must require exactly the http and graphql capabilities");
    } else if (connector.protocol === "jsonrpc") {
      assert.ok(typeof version.baseUrl === "string" && version.baseUrl.startsWith("https://"),
        "jsonrpc entries must declare an https baseUrl");
      assert.ok(typeof version.apiSchema === "string" && version.apiSchema.endsWith(".json"),
        "jsonrpc entries must declare a .json apiSchema");
      assert.ok(["none", "bearer", "oauth"].includes(version.auth.type), "jsonrpc auth must be none, bearer, or oauth");
      assert.ok(Array.isArray(version.methods) && version.methods.length > 0
        && version.methods.every((name) => typeof name === "string" && name.length > 0),
        "jsonrpc entries must declare a non-empty methods list");
      for (const forbidden of ["operations", "transport", "command", "args", "config", "credentials", "permissions"]) {
        assert.ok(!(forbidden in version), `jsonrpc entries must not declare ${forbidden}`);
      }
      assert.deepEqual([...version.requires.capabilities].sort(), ["http", "jsonrpc"],
        "jsonrpc entries must require exactly the http and jsonrpc capabilities");
    } else {
      assert.ok(["stdio", "streamable_http"].includes(version.transport),
        "mcp entries must declare stdio or streamable_http transport");
      mcpTransports.add(version.transport);
      if (version.transport === "stdio") {
        assert.ok(typeof version.command === "string" && version.command.trim().length > 0,
          "mcp stdio entries must declare a non-empty literal command");
        assert.ok(Array.isArray(version.args) && version.args.every((arg) => typeof arg === "string"),
          "mcp stdio entries must declare a literal args string array");
        for (const forbidden of ["baseUrl", "auth", "operations", "methods", "apiSchema", "plugin"]) {
          assert.ok(!(forbidden in version), `mcp stdio entries must not declare ${forbidden}`);
        }
        assert.deepEqual([...version.requires.capabilities].sort(), ["mcp", "mcp-stdio"],
          "mcp stdio entries must require exactly the mcp and mcp-stdio capabilities");
        if ("config" in version) {
          assert.ok(
            Array.isArray(version.config)
              && version.config.length > 0
              && version.config.every((field) => typeof field.env === "string" && field.env.length > 0 && typeof field.required === "boolean"),
            "mcp config fields must declare env targets and boolean required flags",
          );
        }
        if ("credentials" in version) {
          assert.ok(
            Array.isArray(version.credentials)
              && version.credentials.length > 0
              && version.credentials.every((slot) => slot.sensitive === true && typeof slot.env === "string" && slot.env.length > 0 && typeof slot.required === "boolean"),
            "mcp credential slots must declare sensitive: true, env targets, and boolean required flags",
          );
        }
      } else {
        assert.ok(typeof version.baseUrl === "string" && version.baseUrl.startsWith("https://"),
          "remote mcp entries must declare an https baseUrl");
        assert.ok(["none", "bearer", "oauth"].includes(version.auth.type), "remote mcp auth must be none, bearer, or oauth");
        assert.deepEqual(version.permissions, ["tools"],
          "remote mcp entries must declare permissions: ['tools']");
        for (const forbidden of ["command", "args", "config", "credentials", "operations", "methods", "apiSchema", "plugin"]) {
          assert.ok(!(forbidden in version), `remote mcp entries must not declare ${forbidden}`);
        }
        assert.deepEqual([...version.requires.capabilities].sort(), ["mcp", "mcp-streamable-http"],
          "remote mcp entries must require exactly the mcp and mcp-streamable-http capabilities");
      }
    }
    for (const file of version.files) {
      const response = await fetchRoute(`/connectors/${file.path}`);
      const bytes = Buffer.from(await response.arrayBuffer());
      assert.equal(bytes.length, file.bytes, `/connectors/${file.path}: byte count mismatch`);
      assert.equal(
        createHash("sha256").update(bytes).digest("hex"),
        file.sha256,
        `/connectors/${file.path}: SHA-256 digest mismatch`,
      );
    }
  }
  if (connector.protocol === "mcp") {
    assert.equal(mcpTransports.size, 1, `mcp connector ${connector.id} must keep one transport across all versions`);
  }
}
assert.ok(iconRoutes.size > 0, "connector directory must reference catalog-level icon assets");
for (const route of iconRoutes) {
  const response = await fetchRoute(route, "image/png");
  const bytes = Buffer.from(await response.arrayBuffer());
  assert.ok(bytes.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])), `${route}: must serve a PNG`);
}

console.log(
  `Connector bundle: ${index.connectors.length} connector(s), ` +
  `${index.connectors.reduce((total, entry) => total + entry.versions.length, 0)} version(s), ` +
  `pages, search index and byte-exact fixed resources verified at ${index.source.sha}.`,
);
