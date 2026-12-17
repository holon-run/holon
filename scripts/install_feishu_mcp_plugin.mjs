#!/usr/bin/env node
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  accessSync,
  appendFileSync,
  constants as fsConstants,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const FIXTURE_DIR = join(REPO_ROOT, "tests/mcp_event_plugin/fixtures/feishu-mcp");
const PIN_PATH = join(FIXTURE_DIR, "plugin-pin.json");
const PKG_PATH = join(FIXTURE_DIR, "package.json");
const LOCK_PATH = join(FIXTURE_DIR, "package-lock.json");
const MIN_NODE_MAJOR = 22;
const SRI_SHA512_RE = /^sha512-[A-Za-z0-9+/]+=*$/;

function fail(message) {
  process.stderr.write(`install_feishu_mcp_plugin: ${message}\n`);
  process.exit(1);
}

function assertNodeVersion() {
  const major = Number(process.versions.node.split(".")[0]);
  if (!Number.isFinite(major) || major < MIN_NODE_MAJOR) {
    fail(`Node.js >= ${MIN_NODE_MAJOR} is required, found ${process.versions.node}`);
  }
}

function parseArgs(argv) {
  const opts = {
    installDir: join(REPO_ROOT, "target/feishu-mcp-plugin"),
    writeGithubEnv: false,
    refreshLockfile: false,
    preverifyTarball: null,
    expectedIntegrity: null,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    switch (arg) {
      case "--install-dir":
        opts.installDir = resolve(argv[++i] ?? fail("--install-dir requires a path"));
        break;
      case "--write-github-env":
        opts.writeGithubEnv = true;
        break;
      case "--refresh-lockfile":
        opts.refreshLockfile = true;
        break;
      case "--preverify-tarball":
        opts.preverifyTarball = resolve(argv[++i] ?? fail("--preverify-tarball requires a path"));
        break;
      case "--expected-integrity":
        opts.expectedIntegrity = argv[++i] ?? fail("--expected-integrity requires a sha512 SRI string");
        break;
      default:
        fail(`unexpected argument: ${arg}`);
    }
  }
  if (opts.refreshLockfile && opts.preverifyTarball) {
    fail("--refresh-lockfile and --preverify-tarball are mutually exclusive");
  }
  return opts;
}

function readJson(path) {
  if (!existsSync(path)) fail(`missing required file: ${path}`);
  return JSON.parse(readFileSync(path, "utf8"));
}

function runNpm(args, cwd) {
  const result = spawnSync("npm", args, {
    cwd,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    timeout: 180_000,
  });
  if (result.error) fail(`failed to execute npm: ${result.error.message}`);
  if (result.status !== 0) {
    const detail = [result.stdout, result.stderr].filter(Boolean).join("\n").trim();
    fail(`npm ${args.join(" ")} failed (exit ${result.status}):\n${detail}`);
  }
  return result;
}

function isStrictlyInside(parentDir, candidatePath) {
  const rel = relative(parentDir, candidatePath);
  return rel !== "" && !rel.startsWith("..") && !isAbsolute(rel);
}

function assertSafeInstallDir(installDir) {
  const resolvedDir = resolve(installDir);
  const allowedRoots = [join(REPO_ROOT, "target"), resolve(tmpdir())];
  if (process.env.RUNNER_TEMP) {
    allowedRoots.push(resolve(process.env.RUNNER_TEMP));
  }
  const safe = allowedRoots.some((root) => isStrictlyInside(root, resolvedDir));
  if (!safe) {
    fail(
      `refusing to wipe unsafe --install-dir ${resolvedDir}; must be a subdirectory under ${allowedRoots.join(", ")}`,
    );
  }
}

function isTruthyEnv(value) {
  return /^(1|true|yes)$/i.test(String(value ?? "").trim());
}

function verifyInstalledPlugin(installDir, pin) {
  const pkgDir = join(installDir, "node_modules", ...pin.packageName.split("/"));
  const installedPkgPath = join(pkgDir, "package.json");
  if (!existsSync(installedPkgPath)) {
    fail(`installed package manifest missing at ${installedPkgPath}`);
  }
  const installedPkg = readJson(installedPkgPath);
  if (installedPkg.name !== pin.packageName) {
    fail(`installed package name mismatch: expected ${pin.packageName}, got ${installedPkg.name}`);
  }
  if (installedPkg.version !== pin.packageVersion) {
    fail(`installed package version mismatch: expected ${pin.packageVersion}, got ${installedPkg.version}`);
  }
  const binPath = join(installDir, "node_modules/.bin", pin.binName);
  if (!existsSync(binPath)) {
    fail(`installed binary missing at ${binPath}`);
  }
  accessSync(binPath, fsConstants.X_OK);
  const resolvedBin = realpathSync(binPath);
  const resolvedPkgDir = realpathSync(pkgDir);
  if (!isStrictlyInside(resolvedPkgDir, resolvedBin)) {
    fail(`installed binary ${binPath} resolves outside package directory (${resolvedBin})`);
  }
  return binPath;
}

function writeGithubEnv(envName, value) {
  const githubEnv = process.env.GITHUB_ENV;
  if (!githubEnv) {
    fail("--write-github-env set but GITHUB_ENV is not defined");
  }
  appendFileSync(githubEnv, `${envName}=${value}\n`, "utf8");
}

function refreshLockfile(pin, pkg) {
  assert.equal(pkg.dependencies?.[pin.packageName], pin.packageVersion);
  const scratch = mkdtempSync(join(tmpdir(), "holon-feishu-lock-"));
  try {
    copyFileSync(PKG_PATH, join(scratch, "package.json"));
    runNpm(
      [
        "install",
        "--package-lock-only",
        "--omit=dev",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
        `--registry=${pin.registry}`,
      ],
      scratch,
    );
    const lockPath = join(scratch, "package-lock.json");
    const lock = readJson(lockPath);
    const entry = lock.packages?.[`node_modules/${pin.packageName}`];
    if (!entry) {
      fail(`generated package-lock.json missing node_modules/${pin.packageName}`);
    }
    if (entry.version !== pin.packageVersion) {
      fail(`resolved version ${entry.version} does not match pinned ${pin.packageVersion}`);
    }
    if (!SRI_SHA512_RE.test(entry.integrity ?? "")) {
      fail(`resolved integrity is invalid: ${entry.integrity}`);
    }
    if (typeof entry.resolved !== "string" || !entry.resolved.startsWith(`${pin.registry}/`)) {
      fail(`resolved tarball URL must come from ${pin.registry}, got ${entry.resolved}`);
    }
    copyFileSync(lockPath, LOCK_PATH);
    const updatedPin = {
      ...pin,
      tarballUrl: entry.resolved,
      integrity: entry.integrity,
      integrityStatus: "locked",
    };
    writeFileSync(PIN_PATH, `${JSON.stringify(updatedPin, null, 2)}\n`, "utf8");
    process.stdout.write(
      `${JSON.stringify({ mode: "refresh-lockfile", packageName: pin.packageName, packageVersion: pin.packageVersion, resolved: entry.resolved, integrity: entry.integrity }, null, 2)}\n`,
    );
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
}

function installFromPreverifyTarball(opts, pin) {
  if (isTruthyEnv(process.env.CI) || isTruthyEnv(process.env.GITHUB_ACTIONS) || opts.writeGithubEnv) {
    fail("--preverify-tarball is strictly for local pre-verification and is forbidden in CI");
  }
  if (!existsSync(opts.preverifyTarball)) {
    fail(`pre-verification tarball not found: ${opts.preverifyTarball}`);
  }
  if (!SRI_SHA512_RE.test(opts.expectedIntegrity ?? "")) {
    fail("--preverify-tarball requires --expected-integrity with a sha512-... SRI hash");
  }
  const bytes = readFileSync(opts.preverifyTarball);
  const actualIntegrity = `sha512-${createHash("sha512").update(bytes).digest("base64")}`;
  const actualSha256 = `sha256:${createHash("sha256").update(bytes).digest("hex")}`;
  if (actualIntegrity !== opts.expectedIntegrity) {
    fail(`tarball integrity mismatch: expected ${opts.expectedIntegrity}, got ${actualIntegrity}`);
  }

  assertSafeInstallDir(opts.installDir);
  rmSync(opts.installDir, { recursive: true, force: true });
  mkdirSync(opts.installDir, { recursive: true });
  writeFileSync(
    join(opts.installDir, "package.json"),
    `${JSON.stringify({ name: "holon-feishu-preverify-env", private: true }, null, 2)}\n`,
    "utf8",
  );
  runNpm(
    [
      "install",
      "--engine-strict",
      "--omit=dev",
      "--ignore-scripts",
      "--no-audit",
      "--no-fund",
      `--registry=${pin.registry}`,
      opts.preverifyTarball,
    ],
    opts.installDir,
  );
  const binPath = verifyInstalledPlugin(opts.installDir, pin);
  process.stdout.write(
    `${JSON.stringify(
      {
        mode: "local-tarball-preverify",
        warning: "Local tarball pre-verification only; does not substitute for final npm registry lockfile verification.",
        packageName: pin.packageName,
        packageVersion: pin.packageVersion,
        tarballIntegrity: actualIntegrity,
        tarballSha256: actualSha256,
        binEnv: pin.binEnv,
        binPath,
      },
      null,
      2,
    )}\n`,
  );
}

function installFromNpmRegistry(opts, pin, pkg) {
  if (pkg.dependencies?.[pin.packageName] !== pin.packageVersion) {
    fail(
      `package.json dependency ${pin.packageName} must pin exact version ${pin.packageVersion}, got ${pkg.dependencies?.[pin.packageName]}`,
    );
  }
  if (pin.integrityStatus !== "locked" || !SRI_SHA512_RE.test(pin.integrity ?? "")) {
    fail(
      `${pin.packageName}@${pin.packageVersion} does not yet have a locked npm registry integrity hash ` +
        `(integrityStatus=${pin.integrityStatus}). Publish ${pin.packageName}@${pin.packageVersion} to ` +
        `${pin.registry} and run 'node scripts/install_feishu_mcp_plugin.mjs --refresh-lockfile'.`,
    );
  }
  if (!existsSync(LOCK_PATH)) {
    fail(`missing npm lockfile at ${LOCK_PATH}; run --refresh-lockfile after publishing ${pin.packageName}@${pin.packageVersion}`);
  }
  const lock = readJson(LOCK_PATH);
  if (typeof lock.lockfileVersion !== "number" || lock.lockfileVersion < 3) {
    fail(`package-lock.json must use lockfileVersion >= 3, got ${lock.lockfileVersion}`);
  }
  if (lock.packages?.[""]?.dependencies?.[pin.packageName] !== pin.packageVersion) {
    fail(`package-lock.json root dependency mismatch for ${pin.packageName}`);
  }
  const entry = lock.packages?.[`node_modules/${pin.packageName}`];
  if (!entry) {
    fail(`package-lock.json missing node_modules/${pin.packageName}`);
  }
  if (entry.version !== pin.packageVersion) {
    fail(`package-lock.json version mismatch: expected ${pin.packageVersion}, got ${entry.version}`);
  }
  if (entry.resolved !== pin.tarballUrl) {
    fail(`package-lock.json resolved URL mismatch: expected ${pin.tarballUrl}, got ${entry.resolved}`);
  }
  if (entry.integrity !== pin.integrity) {
    fail(`package-lock.json integrity mismatch: expected ${pin.integrity}, got ${entry.integrity}`);
  }

  assertSafeInstallDir(opts.installDir);
  rmSync(opts.installDir, { recursive: true, force: true });
  mkdirSync(opts.installDir, { recursive: true });
  copyFileSync(PKG_PATH, join(opts.installDir, "package.json"));
  copyFileSync(LOCK_PATH, join(opts.installDir, "package-lock.json"));

  runNpm(
    [
      "ci",
      "--engine-strict",
      "--omit=dev",
      "--ignore-scripts",
      "--no-audit",
      "--no-fund",
      `--registry=${pin.registry}`,
    ],
    opts.installDir,
  );
  const binPath = verifyInstalledPlugin(opts.installDir, pin);
  if (opts.writeGithubEnv) {
    writeGithubEnv(pin.binEnv, binPath);
  }
  process.stdout.write(
    `${JSON.stringify(
      {
        mode: "npm-registry",
        packageName: pin.packageName,
        packageVersion: pin.packageVersion,
        tarballUrl: pin.tarballUrl,
        integrity: pin.integrity,
        binEnv: pin.binEnv,
        binPath,
      },
      null,
      2,
    )}\n`,
  );
}

assertNodeVersion();
const opts = parseArgs(process.argv.slice(2));
const pin = readJson(PIN_PATH);
const pkg = readJson(PKG_PATH);

if (opts.refreshLockfile) {
  refreshLockfile(pin, pkg);
} else if (opts.preverifyTarball) {
  installFromPreverifyTarball(opts, pin);
} else {
  installFromNpmRegistry(opts, pin, pkg);
}
