import { execFile } from "node:child_process";
import {
  mkdir,
  mkdtemp,
  readFile,
  readdir,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

import openapiTS, { astToString } from "openapi-typescript";
import { generateSwiftWire } from "./generate-swift-wire.mjs";

const execFileAsync = promisify(execFile);
const schemaUrl = new URL("../../docs/website/reference/openapi.json", import.meta.url);
const typescriptOutputUrl = new URL(
  "../app/src/runtime/generated/openapi.ts",
  import.meta.url,
);
const inboxSdkOutputUrl = new URL(
  "../../packages/api-sdk/src/generated/inbox.ts",
  import.meta.url,
);
const kotlinOutputUrl = new URL(
  "../../packages/client-wire-kotlin/src/main/kotlin/run/holon/client/wire/generated/models/",
  import.meta.url,
);
const toolsDirectory = dirname(fileURLToPath(import.meta.url));
const kotlinPackage = "run.holon.client.wire.generated.models";
const kotlinRoots = [
  "ErrorResponse",
  "HandshakeResponse",
  "AgentListResponse",
  "AgentRosterSnapshot",
  "SubagentListPage",
  "CurrentUserResponse",
  "SessionExchangeRequest",
  "SessionResponse",
  "NativeSessionResponse",
  "ControlPromptRequest",
  "EnqueueResponse",
];
const check = process.argv.includes("--check");
const typescriptHeader = [
  "// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.",
  "// Do not edit by hand. Run `make transport-types` from the repository root.",
  "",
].join("\n");

function collectSchemaRefs(value, refs) {
  if (!value || typeof value !== "object") {
    return;
  }
  const prefix = "#/components/schemas/";
  if (typeof value.$ref === "string" && value.$ref.startsWith(prefix)) {
    refs.push(value.$ref.slice(prefix.length));
  }
  Object.values(value).forEach((child) => collectSchemaRefs(child, refs));
}

function collectSchemaClosure(schemas, roots) {
  const selected = new Set();
  const pending = [...roots];

  while (pending.length > 0) {
    const name = pending.pop();
    if (selected.has(name)) {
      continue;
    }
    const schema = schemas[name];
    if (!schema) {
      throw new Error(`Missing client wire schema: ${name}`);
    }
    selected.add(name);

    collectSchemaRefs(schema, pending);
  }

  return [...selected].sort();
}

async function generateInboxSdkTypes(openapi) {
  const paths = Object.fromEntries(
    ["status", "entries", "entries/{entry_id}", "context", "lookup", "ack"].map((suffix) => {
      const path = `/api/control/agents/{agent_id}/inbox/${suffix}`;
      if (!openapi.paths[path]) {
        throw new Error(`Missing inbox SDK path: ${path}`);
      }
      return [path, openapi.paths[path]];
    }),
  );
  const roots = [];
  collectSchemaRefs(paths, roots);
  const schemas = openapi.components.schemas;
  const names = collectSchemaClosure(schemas, roots);
  const ast = await openapiTS({
    ...openapi,
    paths,
    components: {
      ...openapi.components,
      schemas: Object.fromEntries(names.map((name) => [name, schemas[name]])),
    },
  });
  return `${typescriptHeader}${astToString(ast)}`;
}

function renderKotlinArrayAlias(name, schema) {
  const reference = schema.items?.$ref;
  const prefix = "#/components/schemas/";
  if (schema.type !== "array" || !reference?.startsWith(prefix)) {
    throw new Error(
      `Kotlin array alias ${name} must reference a named item schema`,
    );
  }
  const itemType = reference.slice(prefix.length);
  return [
    "// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.",
    "// Do not edit by hand. Run `make transport-types` from the repository root.",
    "",
    `package ${kotlinPackage}`,
    "",
    `typealias ${name} = List<${itemType}>`,
    "",
  ].join("\n");
}

const kotlinKeywords = new Set([
  "as",
  "break",
  "class",
  "continue",
  "do",
  "else",
  "false",
  "for",
  "fun",
  "if",
  "in",
  "interface",
  "is",
  "null",
  "object",
  "package",
  "return",
  "super",
  "this",
  "throw",
  "true",
  "try",
  "typealias",
  "typeof",
  "val",
  "var",
  "when",
  "while",
]);

function renderKotlinIdentifier(value) {
  if (/^[A-Za-z_][A-Za-z0-9_]*$/.test(value) && !kotlinKeywords.has(value)) {
    return value;
  }
  if (!value.includes("`") && !value.includes("\n")) {
    return `\`${value}\``;
  }
  throw new Error(`Unsupported Kotlin wire enum value: ${value}`);
}

function renderKotlinOpenEnum(name, schema) {
  if (schema.type !== "string" || !Array.isArray(schema.enum)) {
    throw new Error(`Kotlin open enum ${name} must be a string enum`);
  }
  const knownValues = schema.enum.flatMap((value) => [
    `        val ${renderKotlinIdentifier(value)}: ${name} =`,
    `            ${name}(${JSON.stringify(value)})`,
    "",
  ]);
  return [
    "// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.",
    "// Do not edit by hand. Run `make transport-types` from the repository root.",
    "",
    `package ${kotlinPackage}`,
    "",
    "import kotlinx.serialization.Serializable",
    "",
    "/**",
    " * An open wire enum. Known values are exposed as constants, while unknown",
    " * values remain decodable so newer runtimes stay compatible with this client.",
    " */",
    "@JvmInline",
    "@Serializable",
    `value class ${name}(val value: kotlin.String) {`,
    "    override fun toString(): kotlin.String = value",
    "",
    "    companion object {",
    ...knownValues,
    "    }",
    "}",
    "",
  ].join("\n");
}

async function readKotlinFiles(directory) {
  const entries = await readdir(directory, { withFileTypes: true }).catch(() => []);
  const files = new Map();
  for (const entry of entries) {
    if (entry.isFile() && entry.name.endsWith(".kt")) {
      const contents = await readFile(join(directory, entry.name), "utf8");
      files.set(
        entry.name,
        contents.replace(/[ \t]+$/gm, "").replace(/\n+$/, "\n"),
      );
    }
  }
  return files;
}

function reportKotlinDrift(current, generated) {
  const names = new Set([...current.keys(), ...generated.keys()]);
  return [...names]
    .sort()
    .filter((name) => current.get(name) !== generated.get(name));
}

function renderKotlinAgentListObservation(schema) {
  const counters = ["identity_revision", "owner_epoch", "publication_generation"];
  const properties = schema.properties ?? {};
  const fields = [...counters, "status"];
  if (
    Object.keys(properties).length !== fields.length ||
    schema.required?.length !== fields.length ||
    !fields.every((name) => schema.required.includes(name)) ||
    !counters.every((name) =>
      properties[name]?.type === "integer" && properties[name]?.format === "uint64"
    ) ||
    properties.status?.$ref !== "#/components/schemas/AgentListObservationStatus"
  ) {
    throw new Error("Update the Kotlin observation renderer to match its schema");
  }
  // The pinned generator maps uint64 to Int. Keep these new counters lossless
  // without changing existing client model types.
  return [
    "// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.",
    "// Do not edit by hand. Run `make transport-types` from the repository root.",
    "",
    `package ${kotlinPackage}`,
    "",
    "import kotlinx.serialization.SerialName",
    "import kotlinx.serialization.Serializable",
    "",
    "@Serializable",
    "data class AgentListObservation(",
    ...counters.flatMap((name) => [
      `    @SerialName("${name}")`,
      `    val ${name.replace(/_([a-z])/g, (_, letter) => letter.toUpperCase())}: kotlin.ULong,`,
      "",
    ]),
    '    @SerialName("status")',
    "    val status: AgentListObservationStatus,",
    ")",
    "",
  ].join("\n");
}

function renderKotlinAgentRosterSnapshot(schema) {
  const properties = schema.properties ?? {};
  const fields = [
    "agents",
    "contract_version",
    "event_log_epoch",
    "runtime_id",
    "visibility_scope_id",
  ];
  if (
    Object.keys(properties).length !== fields.length ||
    schema.required?.length !== fields.length ||
    !fields.every((name) => schema.required.includes(name)) ||
    properties.agents?.type !== "array" ||
    properties.agents?.items?.$ref !== "#/components/schemas/AgentRosterEntry" ||
    properties.contract_version?.type !== "integer" ||
    properties.contract_version?.const !== 1 ||
    properties.event_log_epoch?.type !== "string" ||
    properties.runtime_id?.type !== "string" ||
    properties.visibility_scope_id?.type !== "string"
  ) {
    throw new Error("Update the Kotlin AgentRosterSnapshot renderer to match its schema");
  }
  // OpenAPI Generator maps `type: integer, const: 1` to a kotlinx.serialization
  // string enum (`@SerialName("1")`), which fails decoding numeric JSON `1`.
  return [
    "// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.",
    "// Do not edit by hand. Run `make transport-types` from the repository root.",
    "",
    `package ${kotlinPackage}`,
    "",
    "import kotlinx.serialization.SerialName",
    "import kotlinx.serialization.Serializable",
    "",
    "@Serializable",
    "data class AgentRosterSnapshot(",
    '    @SerialName("agents")',
    "    val agents: kotlin.collections.List<AgentRosterEntry>,",
    "",
    '    @SerialName("contract_version")',
    "    val contractVersion: kotlin.Int,",
    "",
    '    @SerialName("event_log_epoch")',
    "    val eventLogEpoch: kotlin.String,",
    "",
    '    @SerialName("runtime_id")',
    "    val runtimeId: kotlin.String,",
    "",
    '    @SerialName("visibility_scope_id")',
    "    val visibilityScopeId: kotlin.String,",
    ")",
    "",
  ].join("\n");
}

function renderKotlinAgentEventWindow(schema) {
  const counters = ["event_head_seq", "oldest_retained_seq"];
  const properties = schema.properties ?? {};
  if (
    Object.keys(properties).length !== counters.length ||
    schema.required?.length !== counters.length ||
    !counters.every((name) => schema.required.includes(name)) ||
    !counters.every((name) =>
      properties[name]?.type === "integer" && properties[name]?.format === "uint64"
    )
  ) {
    throw new Error("Update the Kotlin AgentEventWindow renderer to match its schema");
  }
  return [
    "// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.",
    "// Do not edit by hand. Run `make transport-types` from the repository root.",
    "",
    `package ${kotlinPackage}`,
    "",
    "import kotlinx.serialization.SerialName",
    "import kotlinx.serialization.Serializable",
    "",
    "@Serializable",
    "data class AgentEventWindow(",
    '    @SerialName("event_head_seq")',
    "    val eventHeadSeq: kotlin.ULong,",
    "",
    '    @SerialName("oldest_retained_seq")',
    "    val oldestRetainedSeq: kotlin.ULong,",
    ")",
    "",
  ].join("\n");
}

function renderKotlinAgentLatestBrief(schema) {
  const properties = schema.properties ?? {};
  const fields = ["brief_id", "created_event_seq", "created_at", "preview"];
  const seqVariants = properties.created_event_seq?.oneOf ?? [];
  const hasUint64AndNull =
    seqVariants.length === 2 &&
    seqVariants.some((variant) => variant?.type === "integer" && variant?.format === "uint64") &&
    seqVariants.some((variant) => variant?.type === "null");
  if (
    Object.keys(properties).length !== fields.length ||
    schema.required?.length !== fields.length ||
    !fields.every((name) => schema.required.includes(name)) ||
    properties.brief_id?.type !== "string" ||
    !hasUint64AndNull ||
    properties.created_at?.type !== "string" ||
    properties.preview?.type !== "string"
  ) {
    throw new Error("Update the Kotlin AgentLatestBrief renderer to match its schema");
  }
  return [
    "// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.",
    "// Do not edit by hand. Run `make transport-types` from the repository root.",
    "",
    `package ${kotlinPackage}`,
    "",
    "import kotlinx.serialization.SerialName",
    "import kotlinx.serialization.Serializable",
    "",
    "@Serializable",
    "data class AgentLatestBrief(",
    '    @SerialName("brief_id")',
    "    val briefId: kotlin.String,",
    "",
    '    @SerialName("created_event_seq")',
    "    val createdEventSeq: kotlin.ULong? = null,",
    "",
    '    @SerialName("created_at")',
    "    val createdAt: kotlin.String,",
    "",
    '    @SerialName("preview")',
    "    val preview: kotlin.String,",
    ")",
    "",
  ].join("\n");
}

async function generateKotlinModels(openapi) {
  const schemas = openapi.components?.schemas;
  if (!schemas) {
    throw new Error("OpenAPI document does not define components.schemas");
  }

  const selectedNames = collectSchemaClosure(schemas, kotlinRoots);
  const aliases = selectedNames.filter((name) => schemas[name].type === "array");
  const openEnums = selectedNames.filter(
    (name) =>
      schemas[name].type === "string" && Array.isArray(schemas[name].enum),
  );
  const modelNames = selectedNames.filter((name) => schemas[name].type !== "array");
  const reducedOpenapi = {
    openapi: openapi.openapi,
    info: {
      title: "Holon client wire models",
      version: openapi.info.version,
    },
    paths: {},
    components: {
      schemas: Object.fromEntries(
        selectedNames.map((name) => [name, schemas[name]]),
      ),
    },
  };

  const temporaryRoot = await mkdtemp(join(tmpdir(), "holon-client-wire-"));
  try {
    const inputPath = join(temporaryRoot, "openapi.json");
    const outputPath = join(temporaryRoot, "generated");
    await writeFile(inputPath, `${JSON.stringify(reducedOpenapi, null, 2)}\n`);
    await execFileAsync(
      join(toolsDirectory, "node_modules", ".bin", "openapi-generator-cli"),
      [
        "generate",
        "-g",
        "kotlin",
        "-i",
        inputPath,
        "-o",
        outputPath,
        "--global-property",
        `models=${modelNames.join(":")},modelDocs=false,modelTests=false,apis=false,supportingFiles=false`,
        "--additional-properties",
        `packageName=${kotlinPackage.replace(/\.models$/, "")},serializationLibrary=kotlinx_serialization,library=jvm-retrofit2,generateOneOfAnyOfWrappers=true,dateLibrary=string`,
      ],
      { cwd: toolsDirectory },
    );

    const generatedDirectory = join(
      outputPath,
      "src",
      "main",
      "kotlin",
      ...kotlinPackage.split("."),
    );
    const generated = await readKotlinFiles(generatedDirectory);
    for (const name of aliases) {
      generated.set(`${name}.kt`, renderKotlinArrayAlias(name, schemas[name]));
    }
    for (const name of openEnums) {
      generated.set(`${name}.kt`, renderKotlinOpenEnum(name, schemas[name]));
    }
    generated.set(
      "AgentListObservation.kt",
      renderKotlinAgentListObservation(schemas.AgentListObservation),
    );
    generated.set(
      "AgentRosterSnapshot.kt",
      renderKotlinAgentRosterSnapshot(schemas.AgentRosterSnapshot),
    );
    generated.set(
      "AgentEventWindow.kt",
      renderKotlinAgentEventWindow(schemas.AgentEventWindow),
    );
    generated.set(
      "AgentLatestBrief.kt",
      renderKotlinAgentLatestBrief(schemas.AgentLatestBrief),
    );
    return generated;
  } finally {
    await rm(temporaryRoot, { force: true, recursive: true });
  }
}

const ast = await openapiTS(schemaUrl);
const generatedTypescript = `${typescriptHeader}${astToString(ast)}`;
const openapi = JSON.parse(await readFile(schemaUrl, "utf8"));
const generatedInboxSdk = await generateInboxSdkTypes(openapi);
const generatedKotlin = await generateKotlinModels(openapi);

if (check) {
  const currentTypescript = await readFile(typescriptOutputUrl, "utf8").catch(
    () => "",
  );
  const currentInboxSdk = await readFile(inboxSdkOutputUrl, "utf8").catch(
    () => "",
  );
  const currentKotlin = await readKotlinFiles(fileURLToPath(kotlinOutputUrl));
  const staleKotlin = reportKotlinDrift(currentKotlin, generatedKotlin);
  if (
    currentTypescript !== generatedTypescript ||
    currentInboxSdk !== generatedInboxSdk ||
    staleKotlin.length > 0
  ) {
    console.error(
      "Generated transport types are stale. Run `make transport-types` and commit the result.",
    );
    if (staleKotlin.length > 0) {
      console.error(`Stale Kotlin files: ${staleKotlin.join(", ")}`);
    }
    process.exitCode = 1;
  }
} else {
  await mkdir(dirname(fileURLToPath(typescriptOutputUrl)), { recursive: true });
  await writeFile(typescriptOutputUrl, generatedTypescript);
  await mkdir(dirname(fileURLToPath(inboxSdkOutputUrl)), { recursive: true });
  await writeFile(inboxSdkOutputUrl, generatedInboxSdk);

  const kotlinDirectory = fileURLToPath(kotlinOutputUrl);
  await rm(kotlinDirectory, { force: true, recursive: true });
  await mkdir(kotlinDirectory, { recursive: true });
  for (const [name, contents] of generatedKotlin) {
    await writeFile(join(kotlinDirectory, name), contents);
  }
}

await generateSwiftWire(openapi, check);
