#!/usr/bin/env node
// Stamps (or, with --check, verifies) the npm distribution package versions
// for a runtime release: the meta package version, its exact
// optionalDependencies pins, and every platform package version must all
// equal the runtime release version (the tag name with its leading `v`
// removed). The release workflow stamps from the tag after validating that
// the tag matches Cargo.toml, so npm package versions always equal the
// runtime version without per-release manual bumps of these files.
//
// Usage:
//   node packages/npm/scripts/stamp-version.mjs <version> [--check] [--root=<dir>]
//
// <version>  release version, e.g. 0.63.0 (a leading `v` is tolerated)
// --check    verify only; exit 1 on any mismatch instead of writing files
// --root     package tree root (default: packages/npm). Missing package
//            directories are skipped so partial/staged trees can be stamped.

import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const scriptDir = dirname(fileURLToPath(import.meta.url));

const PACKAGES = [
  'holon',
  'holon-darwin-arm64',
  'holon-darwin-x64',
  'holon-linux-x64-gnu',
];

const PLATFORM_PACKAGE_NAMES = [
  '@holon-run/holon-darwin-arm64',
  '@holon-run/holon-darwin-x64',
  '@holon-run/holon-linux-x64-gnu',
];

function parseArgs(argv) {
  const options = { version: null, check: false, root: join(scriptDir, '..') };
  for (const arg of argv) {
    if (arg === '--check') {
      options.check = true;
    } else if (arg.startsWith('--root=')) {
      options.root = arg.slice('--root='.length);
    } else if (arg === '--root' || arg === '--check=') {
      throw new Error(`bad argument form: ${arg} (use --root=<dir>)`);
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

function normalizeVersion(raw) {
  const version = raw.trim().replace(/^v/, '');
  if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z][0-9A-Za-z.-]*)?$/.test(version)) {
    throw new Error(`not a release version: ${raw}`);
  }
  return version;
}

function readPackage(dir) {
  return JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));
}

function writePackage(dir, pkg) {
  writeFileSync(join(dir, 'package.json'), `${JSON.stringify(pkg, null, 2)}\n`);
}

function main() {
  const { version, check, root } = parseArgs(process.argv.slice(2));
  const problems = [];
  let stamped = 0;
  for (const dirName of PACKAGES) {
    const dir = join(root, dirName);
    const manifestPath = join(dir, 'package.json');
    if (!existsSync(manifestPath)) {
      continue;
    }
    const pkg = readPackage(dir);
    const changes = [`version ${pkg.version} -> ${version}`];
    pkg.version = version;
    if (dirName === 'holon') {
      const pins = pkg.optionalDependencies || {};
      for (const name of PLATFORM_PACKAGE_NAMES) {
        if (pins[name] !== version) {
          changes.push(`optionalDependencies.${name} ${pins[name]} -> ${version}`);
        }
        pins[name] = version;
      }
      pkg.optionalDependencies = pins;
    }
    if (check) {
      const baseline = readPackage(dir);
      if (JSON.stringify(baseline) !== JSON.stringify(pkg)) {
        problems.push(`${dirName}: version mismatch (expected ${version}): ${changes.join('; ')}`);
      }
      continue;
    }
    writePackage(dir, pkg);
    stamped += 1;
    console.log(`stamped ${dirName}: ${changes.join('; ')}`);
  }
  if (stamped === 0 && !check) {
    problems.push(`no packages found under ${root}`);
  }
  if (problems.length > 0) {
    console.error(problems.join('\n'));
    process.exit(1);
  }
  if (check) {
    console.log(`version check passed: ${version}`);
  }
}

try {
  main();
} catch (error) {
  console.error(`stamp-version: ${error.message}`);
  process.exit(2);
}
