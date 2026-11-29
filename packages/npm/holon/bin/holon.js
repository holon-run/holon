#!/usr/bin/env node
'use strict';

// Bin launcher for the @holon-run/holon meta package.
//
// The meta package ships no binaries and runs no install scripts. npm
// selects the platform package for this process.platform/process.arch pair
// through optionalDependencies, and this launcher resolves that package's
// real `holon` binary and executes it with full argv, stdio, exit-code, and
// signal passthrough.
//
// The launcher sets HOLON_NPM_INSTALL=1 in the child environment so runtime
// upgrade tooling can recognize npm-managed installs: this channel upgrades
// with `npm i -g @holon-run/holon@latest` and must never self-replace the
// binary that npm owns.

const { spawn } = require('node:child_process');
const os = require('node:os');

const BINARY_SUBPATH = 'bin/holon';
const NPM_INSTALL_MARKER_ENV = 'HOLON_NPM_INSTALL';

// platform+arch -> platform package. Keep this map exactly in sync with the
// meta package's optionalDependencies and the release workflow matrix.
// linux-arm64 is deliberately not published yet.
const PLATFORM_PACKAGES = {
  'darwin+arm64': '@holon-run/holon-darwin-arm64',
  'darwin+x64': '@holon-run/holon-darwin-x64',
  'linux+x64': '@holon-run/holon-linux-x64-gnu',
};

// Signals that only reach this launcher (for example `kill <launcher-pid>`)
// are forwarded to the child; signals from a controlling terminal reach the
// child directly because both share the foreground process group.
const FORWARD_SIGNALS = ['SIGINT', 'SIGTERM', 'SIGHUP', 'SIGQUIT'];

function supportedPlatformsHelp() {
  return [
    'Supported platforms:',
    ...Object.entries(PLATFORM_PACKAGES).map(
      ([key, name]) => `  ${key.padEnd(14)} ${name}`,
    ),
    '  linux-arm64 is not published yet: https://github.com/holon-run/holon/issues/4695',
  ];
}

function fail(lines) {
  process.stderr.write(['holon (npm shim):'].concat(lines).join('\n') + '\n');
  process.exitCode = 1;
}

function resolveBinaryPath() {
  const key = `${process.platform}+${process.arch}`;
  const platformPackage = PLATFORM_PACKAGES[key];
  if (!platformPackage) {
    fail([`no platform package exists for ${process.platform}-${process.arch}.`].concat(
      supportedPlatformsHelp(),
    ));
    return null;
  }
  const spec = `${platformPackage}/${BINARY_SUBPATH}`;
  try {
    return require.resolve(spec);
  } catch (error) {
    fail(
      [
        `cannot resolve ${spec} (${error.code || error.message}).`,
        'The platform package for this system was not installed.',
        'On Linux this usually means musl/Alpine: this release ships glibc builds only.',
        'A partial install can be repaired with: npm install -g @holon-run/holon',
      ].concat(supportedPlatformsHelp()),
    );
    return null;
  }
}

function run() {
  const binaryPath = resolveBinaryPath();
  if (!binaryPath) {
    return;
  }

  let child;
  // Install the signal listeners before spawning. Across exec, a caught
  // signal resets to the default disposition in the child, but an ignored
  // one is inherited as ignored: a shell script backgrounding this launcher
  // leaves SIGINT/SIGQUIT ignored (POSIX job behavior), so a child spawned
  // before this launcher installs its handlers would inherit that ignored
  // state, making signal forwarding a silent no-op and the launcher hang.
  // Registering first guarantees the child starts with default dispositions
  // for every forwarded signal.
  for (const signal of FORWARD_SIGNALS) {
    process.on(signal, () => {
      if (child && !child.killed) {
        child.kill(signal);
      }
    });
  }

  child = spawn(binaryPath, process.argv.slice(2), {
    stdio: 'inherit',
    env: { ...process.env, [NPM_INSTALL_MARKER_ENV]: '1' },
  });

  child.on('error', (error) => {
    // The process could not be spawned or killed; no 'exit' event is
    // guaranteed, so exit explicitly after reporting.
    fail(
      [`failed to execute ${binaryPath}: ${error.message}`].concat(
        supportedPlatformsHelp(),
      ),
    );
    process.exit(1);
  });

  child.on('exit', (code, signal) => {
    for (const signalName of FORWARD_SIGNALS) {
      process.removeAllListeners(signalName);
    }
    if (signal) {
      // Preserve signal death for shells and job control: restore the
      // default disposition (listeners removed above), then re-raise.
      process.kill(process.pid, signal);
      const signalNumber = os.constants.signals[signal];
      process.exit(signalNumber ? 128 + signalNumber : 1);
    }
    process.exit(code == null ? 1 : code);
  });
}

run();
