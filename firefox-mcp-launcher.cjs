#!/usr/bin/env node
/**
 * Cross-platform launcher for Mozilla Firefox MCP (@mozilla/firefox-mcp).
 *
 * The package is resolved from mcp-paths.cjs instead of a hard-coded npm
 * prefix, so the same configuration works across machines.
 *
 * Safe defaults applied unless explicitly overridden by caller flags/env:
 * - --tool-preset slim: excludes evaluate_script, webextension, and downloads
 *   to keep the default attack surface minimal.
 * - --profile-path "$HOME/.local/share/firefox-mcp-profile": isolates MCP
 *   sessions from the user's regular Firefox profile (skipped when
 *   --connect-existing or --android-device is specified).
 * - --firefox-path: resolved from FIREFOX_PATH or PATH when a custom Firefox
 *   tarball/shim (e.g. ~/.local/bin/firefox) is installed outside /usr/bin.
 */
"use strict";

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { hasFlag, resolveHomeDir, resolveModule, spawnNode } = require("./mcp-paths.cjs");

const ENTRY = "@mozilla/firefox-mcp/dist/index.js";

function findFirefoxInPath() {
  const pathEnv = process.env.PATH || "";
  const dirs = pathEnv.split(path.delimiter).filter(Boolean);
  const candidates =
    process.platform === "win32" ? ["firefox.exe", "firefox.cmd"] : ["firefox"];

  for (const dir of dirs) {
    for (const bin of candidates) {
      const full = path.join(dir, bin);
      try {
        fs.accessSync(full, fs.constants.X_OK);
        if (fs.statSync(full).isFile()) {
          return fs.realpathSync(full);
        }
      } catch {
        // continue
      }
    }
  }
  return null;
}

const entry = resolveModule(ENTRY);
if (!entry) {
  const installPrefix = process.platform === "win32"
    ? '%USERPROFILE%\\.local\\share\\opencode\\mcp'
    : '"$HOME/.local/share/opencode/mcp"';
  process.stderr.write(
    `Mozilla Firefox MCP not found. Install it with:\n` +
      `  npm install --prefix ${installPrefix} @mozilla/firefox-mcp@latest\n`,
  );
  process.exit(1);
}

const args = process.argv.slice(2);

if (
  !hasFlag(args, "--tool-preset", "--tools", "--enable-script", "--enable-privileged-context") &&
  !process.env.TOOL_PRESET
) {
  args.push("--tool-preset", "slim");
}

if (
  !hasFlag(args, "--profile-path", "--connect-existing", "--android-device") &&
  process.env.CONNECT_EXISTING !== "true"
) {
  const home = resolveHomeDir() || os.homedir();
  const profileDir = path.join(home, ".local", "share", "firefox-mcp-profile");
  fs.mkdirSync(profileDir, { recursive: true, mode: 0o700 });
  if (process.platform !== "win32") {
    fs.chmodSync(profileDir, 0o700);
  }
  args.push("--profile-path", profileDir);
}

if (!hasFlag(args, "--firefox-path", "--connect-existing", "--android-device")) {
  const explicitPath = process.env.FIREFOX_PATH;
  const resolved =
    explicitPath && fs.existsSync(explicitPath) ? explicitPath : findFirefoxInPath();
  if (resolved) {
    args.push("--firefox-path", resolved);
  }
}

spawnNode(entry, args);
