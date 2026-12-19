import fs from "node:fs/promises";
import { isDeepStrictEqual } from "node:util";

export async function loadProjectionEvalSuite(filePath) {
  const content = await fs.readFile(filePath, "utf8");
  return validateProjectionEvalSuite(JSON.parse(content), { filePath });
}

function projectionMetrics(manifest) {
  const source = manifest.metrics ?? manifest;
  const metrics = {};
  for (const key of [
    "success",
    "verification",
    "tokens",
    "rounds",
    "tool_calls",
    "duration_ms",
    "stable_prefix_char_ratio",
    "stable_prefix_byte_ratio",
    "multibyte_char_ratio",
    "cjk_char_ratio"
  ]) {
    if (key in source) {
      metrics[key] = source[key];
    }
  }
  return metrics;
}

function roundRatio(numerator, denominator) {
  if (!denominator) {
    return 0;
  }
  return Math.round((numerator / denominator) * 1_000_000) / 1_000_000;
}

function isCjkCodePoint(codePoint) {
  return (
    (codePoint >= 0x3400 && codePoint <= 0x4dbf) ||
    (codePoint >= 0x4e00 && codePoint <= 0x9fff) ||
    (codePoint >= 0xf900 && codePoint <= 0xfaff) ||
    (codePoint >= 0x20000 && codePoint <= 0x2a6df) ||
    (codePoint >= 0x2a700 && codePoint <= 0x2b73f) ||
    (codePoint >= 0x2b740 && codePoint <= 0x2b81f) ||
    (codePoint >= 0x2b820 && codePoint <= 0x2ceaf)
  );
}

function countTextStats(text) {
  let chars = 0;
  let multibyteChars = 0;
  let cjkChars = 0;
  for (const ch of text) {
    chars += 1;
    const cp = ch.codePointAt(0);
    if (cp > 0x7f) {
      multibyteChars += 1;
    }
    if (isCjkCodePoint(cp)) {
      cjkChars += 1;
    }
  }
  return {
    chars,
    bytes: Buffer.byteLength(text, "utf8"),
    multibyteChars,
    cjkChars
  };
}

export function computeManifestPromptDiagnostics(manifest) {
  if (!manifest || typeof manifest !== "object") {
    return null;
  }
  const sections = [
    ...(Array.isArray(manifest.system_sections) ? manifest.system_sections : []),
    ...(Array.isArray(manifest.context_sections) ? manifest.context_sections : [])
  ].filter((section) => section && section.representation !== "omitted");

  if (sections.length === 0) {
    return null;
  }

  let totalChars = 0;
  let stablePrefixChars = 0;
  let totalBytes = 0;
  let stablePrefixBytes = 0;
  let hasAllBytes = true;
  let multibyteChars = 0;
  let cjkChars = 0;
  let hasContentText = false;

  for (const section of sections) {
    const isStablePrefix = section.stability === "stable" || section.stability === "agent_scoped";
    let chars = 0;
    let bytes = null;
    if (typeof section.content === "string") {
      hasContentText = true;
      const stats = countTextStats(section.content);
      chars = stats.chars;
      bytes = stats.bytes;
      multibyteChars += stats.multibyteChars;
      cjkChars += stats.cjkChars;
    } else {
      chars = Number(section.rendered_chars ?? 0);
      if (typeof section.rendered_bytes === "number") {
        bytes = section.rendered_bytes;
      } else {
        hasAllBytes = false;
      }
    }
    totalChars += chars;
    if (isStablePrefix) {
      stablePrefixChars += chars;
    }
    if (bytes !== null) {
      totalBytes += bytes;
      if (isStablePrefix) {
        stablePrefixBytes += bytes;
      }
    }
  }

  if (!hasContentText) {
    const fallbackTexts = [manifest.rendered_system_prompt, manifest.rendered_context_attachment]
      .filter((value) => typeof value === "string" && value.length > 0);
    if (fallbackTexts.length > 0) {
      hasContentText = true;
      for (const text of fallbackTexts) {
        const stats = countTextStats(text);
        multibyteChars += stats.multibyteChars;
        cjkChars += stats.cjkChars;
      }
    }
  }

  return {
    total_rendered_chars: totalChars,
    total_rendered_bytes: hasAllBytes ? totalBytes : null,
    stable_prefix_chars: stablePrefixChars,
    stable_prefix_bytes: hasAllBytes ? stablePrefixBytes : null,
    stable_prefix_char_ratio: roundRatio(stablePrefixChars, totalChars),
    stable_prefix_byte_ratio: hasAllBytes ? roundRatio(stablePrefixBytes, totalBytes) : null,
    multibyte_char_ratio: hasContentText ? roundRatio(multibyteChars, totalChars) : null,
    cjk_char_ratio: hasContentText ? roundRatio(cjkChars, totalChars) : null
  };
}

export function validateProjectionEvalSuite(suite, { filePath = "<memory>" } = {}) {
  ensureObject(suite, filePath);
  assertAllowedKeys(
    suite,
    [
      "schema_version",
      "suite_id",
      "baseline_command",
      "candidate_command",
      "repetitions",
      "shared_config",
      "cases"
    ],
    filePath
  );
  requireKeys(suite, ["schema_version", "suite_id", "baseline_command", "cases"], filePath);

  if (suite.schema_version !== 1) {
    throw new Error(`${filePath}.schema_version must be 1`);
  }
  ensureNonEmptyString(suite.suite_id, `${filePath}.suite_id`);
  ensureNonEmptyString(suite.baseline_command, `${filePath}.baseline_command`);
  if ("candidate_command" in suite && suite.candidate_command !== undefined) {
    ensureNonEmptyString(suite.candidate_command, `${filePath}.candidate_command`);
  }
  if ("repetitions" in suite && (!Number.isInteger(suite.repetitions) || suite.repetitions < 1)) {
    throw new Error(`${filePath}.repetitions must be a positive integer`);
  }
  if ("shared_config" in suite) {
    ensureObject(suite.shared_config, `${filePath}.shared_config`);
  }
  if (!Array.isArray(suite.cases) || suite.cases.length === 0) {
    throw new Error(`${filePath}.cases must be a non-empty array`);
  }

  const seenIds = new Set();
  for (const [index, entry] of suite.cases.entries()) {
    const label = `${filePath}.cases[${index}]`;
    ensureObject(entry, label);
    assertAllowedKeys(entry, ["id", "input", "assertions"], label);
    requireKeys(entry, ["id", "input", "assertions"], label);
    ensureNonEmptyString(entry.id, `${label}.id`);
    ensureNonEmptyString(entry.input, `${label}.input`);
    validateAssertions(entry.assertions, `${label}.assertions`);
    if (seenIds.has(entry.id)) {
      throw new Error(`${label}.id must be unique within the suite`);
    }
    seenIds.add(entry.id);
  }

  return suite;
}

export function evaluateProjectionCase({
  caseId,
  assertions,
  baselineManifest,
  candidateManifest = null
}) {
  ensureNonEmptyString(caseId, "caseId");
  validateAssertions(assertions, "assertions");
  ensureObject(baselineManifest, "baselineManifest");
  if (candidateManifest !== null) {
    ensureObject(candidateManifest, "candidateManifest");
  }

  const rows = [];
  let baselinePassedAssertions = 0;
  let candidatePassedAssertions = 0;
  let improvedAssertions = 0;
  let regressedAssertions = 0;
  let changedAssertions = 0;

  for (const [key, expected] of Object.entries(assertions)) {
    const baselineActual = lookupManifestValue(baselineManifest, key);
    const baselinePass = isDeepStrictEqual(baselineActual, expected);
    const candidateActual =
      candidateManifest === null ? undefined : lookupManifestValue(candidateManifest, key);
    const candidatePass =
      candidateManifest === null ? null : isDeepStrictEqual(candidateActual, expected);
    const changed =
      candidateManifest === null ? false : !isDeepStrictEqual(baselineActual, candidateActual);
    const improved = candidateManifest === null ? false : !baselinePass && candidatePass;
    const regressed = candidateManifest === null ? false : baselinePass && !candidatePass;

    if (baselinePass) {
      baselinePassedAssertions += 1;
    }
    if (candidatePass) {
      candidatePassedAssertions += 1;
    }
    if (changed) {
      changedAssertions += 1;
    }
    if (improved) {
      improvedAssertions += 1;
    }
    if (regressed) {
      regressedAssertions += 1;
    }

    rows.push({
      key,
      expected,
      baseline: { actual: baselineActual, pass: baselinePass },
      candidate:
        candidateManifest === null ? null : { actual: candidateActual, pass: candidatePass },
      changed,
      improved,
      regressed
    });
  }

  const totalAssertions = rows.length;
  const baseline = {
    pass: baselinePassedAssertions === totalAssertions,
    passed_assertions: baselinePassedAssertions,
    total_assertions: totalAssertions
  };
  const candidate =
    candidateManifest === null
      ? null
      : {
          pass: candidatePassedAssertions === totalAssertions,
          passed_assertions: candidatePassedAssertions,
          total_assertions: totalAssertions
        };

  return {
    schema_version: 1,
    case_id: caseId,
    ok: candidate ? candidate.pass : baseline.pass,
    baseline,
    candidate,
    metrics: {
      baseline: projectionMetrics(baselineManifest),
      candidate: candidateManifest === null ? null : projectionMetrics(candidateManifest)
    },
    diagnostics: {
      baseline: computeManifestPromptDiagnostics(baselineManifest),
      candidate:
        candidateManifest === null ? null : computeManifestPromptDiagnostics(candidateManifest)
    },
    delta:
      candidateManifest === null
        ? null
        : {
            changed_assertions: changedAssertions,
            improved_assertions: improvedAssertions,
            regressed_assertions: regressedAssertions
          },
    assertions: rows
  };
}

function lookupManifestValue(manifest, key) {
  for (const candidate of [manifest?.assertions, manifest?.results, manifest?.signals, manifest]) {
    if (candidate && typeof candidate === "object" && key in candidate) {
      return candidate[key];
    }
  }
  return undefined;
}

function validateAssertions(assertions, label) {
  ensureObject(assertions, label);
  const entries = Object.entries(assertions);
  if (entries.length === 0) {
    throw new Error(`${label} must contain at least one assertion`);
  }
  for (const [key, value] of entries) {
    if (!String(key).trim()) {
      throw new Error(`${label} keys must be non-empty strings`);
    }
    if (value === undefined) {
      throw new Error(`${label}.${key} must not be undefined`);
    }
  }
}

function ensureObject(value, label) {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    throw new Error(`${label} must be an object`);
  }
}

function ensureNonEmptyString(value, label) {
  if (typeof value !== "string" || !value.trim()) {
    throw new Error(`${label} must be a non-empty string`);
  }
}

function requireKeys(value, keys, label) {
  for (const key of keys) {
    if (!(key in value)) {
      throw new Error(`${label} is missing required key ${key}`);
    }
  }
}

function assertAllowedKeys(value, allowedKeys, label) {
  for (const key of Object.keys(value)) {
    if (!allowedKeys.includes(key)) {
      throw new Error(`${label} has unsupported key ${key}`);
    }
  }
}
