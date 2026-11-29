#!/usr/bin/env node
// Pre-publish guard for the @holon-run npm distribution. Verifies the exact
// package-name allowlist (scope ownership: anything outside this list fails
// closed before `npm publish` runs), version equality with the release,
// exact optionalDependencies pins, absence of install-time scripts (no
// postinstall downloads), and — via `npm pack --json` — the packed
// tarball shapes: the meta package must stay under 1MB with no binaries,
// platform packages must carry an executable `bin/holon` plus the bundled
// `agent_templates/github-solver`, and nothing else may be shipped.
//
// Platform packages must be materialized first (bin/holon placed by the
// release workflow or a local staging step); this script fails closed when
// they are not.
//
// Usage:
//   node packages/npm/scripts/verify-packages.mjs <version> [--root=<dir>]

import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const scriptDir = dirname(fileURLToPath(import.meta.url));

const META_DIR = 'holon';
const META_NAME = '@holon-run/holon';
const META_TARBALL_MAX_BYTES = 1_000_000;

const PLATFORMS = {
  'holon-darwin-arm64': {
    name: '@holon-run/holon-darwin-arm64',
    os: ['darwin'],
    cpu: ['arm64'],
    libc: undefined,
  },
  'holon-darwin-x64': {
    name: '@holon-run/holon-darwin-x64',
    os: ['darwin'],
    cpu: ['x64'],
    libc: undefined,
  },
  'holon-linux-x64-gnu': {
    name: '@holon-run/holon-linux-x64-gnu',
    os: ['linux'],
    cpu: ['x64'],
    libc: ['glibc'],
  },
};

const PLATFORM_NAMES = Object.values(PLATFORMS).map((platform) => platform.name);
const ALLOWED_PACKAGE_NAMES = [META_NAME, ...PLATFORM_NAMES];

function parseArgs(argv) {
  const options = { version: null, root: join(scriptDir, '..') };
  for (const arg of argv) {
    if (arg.startsWith('--root=')) {
      options.root = arg.slice('--root='.length);
    } else if (arg.startsWith('-')) {
      throw new Error(`unknown option: ${arg}`);
    } else if (options.version === null) {
      options.version = arg;
    } else {
      throw new Error(`unexpected extra argument: ${arg}`);
    }
  }
  if (options.version === null) {
    throw new Error('missing <version> argument');
  }
  return options;
}

function readPackage(root, dirName) {
  const manifestPath = join(root, dirName, 'package.json');
  return {
    path: manifestPath,
    exists: existsSync(manifestPath),
    json: existsSync(manifestPath) ? JSON.parse(readFileSync(manifestPath, 'utf8')) : null,
  };
}

function packPackage(root, dirName, destination) {
  const output = execFileSync(
    'npm',
    ['pack', '--json', '--pack-destination', destination],
    { cwd: join(root, dirName), encoding: 'utf8' },
  );
  const entries = JSON.parse(output);
  if (!Array.isArray(entries) || entries.length !== 1) {
    throw new Error(`npm pack for ${dirName} returned ${entries.length} entries`);
  }
  return entries[0];
}

function isExecutable(entry) {
  return Number.isInteger(entry.mode) && (entry.mode & 0o111) !== 0;
}

function assertManifests(root, version, problems) {
  const meta = readPackage(root, META_DIR);
  if (!meta.exists) {
    problems.push(`${META_DIR}/package.json is missing`);
    return;
  }
  const metaJson = meta.json;
  if (metaJson.name !== META_NAME) {
    problems.push(`meta package name is ${metaJson.name}; expected ${META_NAME}`);
  }
  if (metaJson.version !== version) {
    problems.push(`meta package version is ${metaJson.version}; expected ${version}`);
  }
  const expectedPins = Object.fromEntries(PLATFORM_NAMES.map((name) => [name, version]));
  if (JSON.stringify(metaJson.optionalDependencies) !== JSON.stringify(expectedPins)) {
    problems.push(
      `meta optionalDependencies must pin exactly ${JSON.stringify(expectedPins)}; found ${JSON.stringify(metaJson.optionalDependencies)}`,
    );
  }
  if (metaJson.scripts && Object.keys(metaJson.scripts).length > 0) {
    problems.push(`meta package must not run install-time scripts: ${JSON.stringify(Object.keys(metaJson.scripts))}`);
  }
  if (metaJson.dependencies) {
    problems.push(`meta package must not have dependencies: ${JSON.stringify(Object.keys(metaJson.dependencies))}`);
  }
  if (JSON.stringify(metaJson.bin) !== JSON.stringify({ holon: 'bin/holon.js' })) {
    problems.push(`meta bin must be { "holon": "bin/holon.js" }; found ${JSON.stringify(metaJson.bin)}`);
  }
  if (!Array.isArray(metaJson.files) || !metaJson.files.includes('bin')) {
    problems.push(`meta files must include "bin"; found ${JSON.stringify(metaJson.files)}`);
  }

  for (const [dirName, expectation] of Object.entries(PLATFORMS)) {
    const platform = readPackage(root, dirName);
    if (!platform.exists) {
      problems.push(`${dirName}/package.json is missing`);
      continue;
    }
    const json = platform.json;
    if (json.name !== expectation.name) {
      problems.push(`${dirName} package name is ${json.name}; expected ${expectation.name}`);
    }
    if (json.version !== version) {
      problems.push(`${dirName} version is ${json.version}; expected ${version}`);
    }
    if (ALLOWED_PACKAGE_NAMES.includes(json.name) === false) {
      problems.push(`${dirName} name ${json.name} is outside the @holon-run allowlist`);
    }
    if (json.scripts && Object.keys(json.scripts).length > 0) {
      problems.push(`${dirName} must not run install-time scripts`);
    }
    if (json.bin) {
      problems.push(`${dirName} must not declare a bin entry (only the meta package does)`);
    }
    if (JSON.stringify(json.os) !== JSON.stringify(expectation.os)) {
      problems.push(`${dirName} os must be ${JSON.stringify(expectation.os)}; found ${JSON.stringify(json.os)}`);
    }
    if (JSON.stringify(json.cpu) !== JSON.stringify(expectation.cpu)) {
      problems.push(`${dirName} cpu must be ${JSON.stringify(expectation.cpu)}; found ${JSON.stringify(json.cpu)}`);
    }
    if (JSON.stringify(json.libc) !== JSON.stringify(expectation.libc)) {
      problems.push(`${dirName} libc must be ${JSON.stringify(expectation.libc)}; found ${JSON.stringify(json.libc)}`);
    }
    if (JSON.stringify(json.files) !== JSON.stringify(['bin', 'agent_templates'])) {
      problems.push(`${dirName} files must be ["bin","agent_templates"]; found ${JSON.stringify(json.files)}`);
    }
  }
}

function assertTarballs(root, version, problems) {
  const destination = mkdtempSync(join(tmpdir(), 'holon-npm-verify-'));
  try {
    const metaPack = packPackage(root, META_DIR, destination);
    const metaFiles = metaPack.files.map((file) => file.path).sort();
    const expectedMetaFiles = ['README.md', 'bin/holon.js', 'package.json'];
    if (JSON.stringify(metaFiles) !== JSON.stringify(expectedMetaFiles)) {
      problems.push(`meta tarball files must be ${JSON.stringify(expectedMetaFiles)}; found ${JSON.stringify(metaFiles)}`);
    }
    if (metaPack.size >= META_TARBALL_MAX_BYTES) {
      problems.push(`meta tarball is ${metaPack.size} bytes; must stay under ${META_TARBALL_MAX_BYTES}`);
    }
    const shim = metaPack.files.find((file) => file.path === 'bin/holon.js');
    if (shim && !isExecutable(shim)) {
      problems.push('meta bin/holon.js must be executable in the tarball');
    }
    console.log(`meta tarball: ${metaPack.filename} (${metaPack.size} bytes)`);

    for (const dirName of Object.keys(PLATFORMS)) {
      const pack = packPackage(root, dirName, destination);
      const paths = pack.files.map((file) => file.path);
      const binary = pack.files.find((file) => file.path === 'bin/holon');
      if (!binary) {
        problems.push(`${dirName} tarball is missing bin/holon (materialize platform binaries first)`);
      } else if (!isExecutable(binary)) {
        problems.push(`${dirName} tarball bin/holon must be executable`);
      }
      const templateFiles = paths.filter((path) => path.startsWith('agent_templates/'));
      if (templateFiles.length === 0) {
        problems.push(`${dirName} tarball is missing agent_templates/github-solver`);
      }
      const unexpected = paths.filter(
        (path) =>
          path !== 'package.json' &&
          path !== 'README.md' &&
          !path.startsWith('bin/') &&
          !path.startsWith('agent_templates/'),
      );
      if (unexpected.length > 0) {
        problems.push(`${dirName} tarball has unexpected files: ${unexpected.join(', ')}`);
      }
      console.log(`${dirName} tarball: ${pack.filename} (${pack.size} bytes, ${paths.length} files)`);
    }
  } finally {
    rmSync(destination, { recursive: true, force: true });
  }
}

function main() {
  const { version, root } = parseArgs(process.argv.slice(2));
  const problems = [];
  assertManifests(root, version, problems);
  assertTarballs(root, version, problems);
  if (problems.length > 0) {
    console.error(`verify-packages failed (${problems.length} problems):`);
    for (const problem of problems) {
      console.error(`- ${problem}`);
    }
    process.exit(1);
  }
  console.log(`verify-packages passed for ${version} under ${root}`);
}

try {
  main();
} catch (error) {
  console.error(`verify-packages: ${error.message}`);
  process.exit(2);
}
