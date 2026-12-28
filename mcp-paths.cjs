"use strict";

/**
 * Cross-platform module resolution for Node-based MCP servers.
 *
 * The same opencode.jsonc is shared by Termux (Android), desktop Linux, and
 * Windows. Node's absolute path and the npm global prefix differ per platform,
 * so the launchers resolve packages from a list of candidate roots instead of
 * embedding a platform-specific absolute path in the configuration.
 *
 * Resolution order:
 *   1. OPENCODE_NODE_MODULES (explicit override, kept for compatibility)
 *   2. <home>/.local/share/opencode/mcp/node_modules (documented fixed root)
 *   3. <home>/.config/opencode/node_modules (legacy per-config root)
 *   4. NPM_CONFIG_PREFIX (Windows: <prefix>\node_modules, Unix: <prefix>/lib/node_modules)
 *   5. Windows global npm roots: %APPDATA%\npm\node_modules (or
 *      <home>\AppData\Roaming\npm\node_modules on win32), %ProgramFiles%\nodejs\node_modules
 *   6. Unix/Termux global roots: <home>/.npm-global/lib/node_modules,
 *      /usr/local/lib/node_modules, /usr/lib/node_modules,
 *      /data/data/com.termux/files/usr/lib/node_modules
 */

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const TERMUX_CHROMIUM = "/data/data/com.termux/files/usr/lib/chromium/chrome";

/**
 * Normalize a non-empty string environment value, returning null when blank.
 *
 * @param {unknown} value
 * @returns {string | null}
 */
function nonEmpty(value) {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

/**
 * Build the ordered, deduplicated list of candidate node_modules roots.
 *
 * @param {object} [options]
 * @param {NodeJS.ProcessEnv} [options.env]
 * @param {string} [options.platform]
 * @param {string} [options.homeDir]
 * @param {typeof path} [options.pathModule]
 * @returns {string[]}
 */
function buildModuleRoots(options = {}) {
  const env = options.env || process.env;
  const platform = options.platform || process.platform;
  const isWin = platform === "win32";
  const p = options.pathModule || (isWin ? path.win32 : path);
  const home =
    nonEmpty(env.HOME) ||
    nonEmpty(env.USERPROFILE) ||
    nonEmpty(options.homeDir !== undefined ? options.homeDir : os.homedir());

  const candidates = [];
  const add = (candidate) => {
    const val = nonEmpty(candidate);
    if (val) candidates.push(val);
  };

  add(env.OPENCODE_NODE_MODULES);

  if (home) {
    add(p.join(home, ".local", "share", "opencode", "mcp", "node_modules"));
    add(p.join(home, ".config", "opencode", "node_modules"));
  }

  const npmPrefix = nonEmpty(env.NPM_CONFIG_PREFIX) || nonEmpty(env.npm_config_prefix);
  if (npmPrefix) {
    add(
      isWin
        ? p.join(npmPrefix, "node_modules")
        : p.join(npmPrefix, "lib", "node_modules"),
    );
  }

  const appData = nonEmpty(env.APPDATA);
  if (appData) {
    add(p.join(appData, "npm", "node_modules"));
  } else if (isWin && home) {
    add(p.join(home, "AppData", "Roaming", "npm", "node_modules"));
  }

  if (isWin) {
    const programFiles = nonEmpty(env.ProgramFiles);
    if (programFiles) {
      add(p.join(programFiles, "nodejs", "node_modules"));
    }
  } else {
    if (home) {
      add(p.join(home, ".npm-global", "lib", "node_modules"));
    }
    add("/usr/local/lib/node_modules");
    add("/usr/lib/node_modules");
    add("/data/data/com.termux/files/usr/lib/node_modules");
  }

  const seen = new Set();
  const roots = [];
  for (const root of candidates) {
    const key = isWin ? root.toLowerCase() : root;
    if (!seen.has(key)) {
      seen.add(key);
      roots.push(root);
    }
  }
  return roots;
}

const moduleRoots = buildModuleRoots();

/**
 * Check whether any of the given CLI flag names is already present in args,
 * either as a standalone token (`--flag`) or with `=` (`--flag=value`).
 *
 * @param {string[]} args Argument list to inspect.
 * @param {...string} names Flag names to match.
 * @returns {boolean}
 */
function hasFlag(args, ...names) {
  return args.some((arg) =>
    names.some((name) => arg === name || arg.startsWith(`${name}=`)),
  );
}

/**
 * Resolve a package entry point relative to one of the known module roots.
 *
 * @param {string} relativeEntry Path under node_modules, e.g.
 *   "@playwright/mcp/cli.js".
 * @param {object} [options]
 * @param {string[]} [options.roots]
 * @param {typeof path} [options.pathModule]
 * @param {(p: string) => boolean} [options.existsSync]
 * @returns {string | null} Absolute path when it exists, otherwise null.
 */
function resolveModule(relativeEntry, options = {}) {
  if (typeof relativeEntry !== "string" || relativeEntry.length === 0) {
    return null;
  }
  const p = options.pathModule || path;
  const exists = options.existsSync || fs.existsSync;
  const roots = options.roots || moduleRoots;

  if (p.isAbsolute(relativeEntry)) {
    return null;
  }
  for (const root of roots) {
    const resolvedRoot = p.resolve(root);
    const candidate = p.resolve(resolvedRoot, relativeEntry);
    const rel = p.relative(resolvedRoot, candidate);
    if (!rel || rel.startsWith("..") || p.isAbsolute(rel)) {
      continue;
    }
    if (exists(candidate)) return candidate;
  }
  return null;
}

/**
 * Spawn a Node entry point with inherited stdio and signal forwarding.
 *
 * @param {string} entry Absolute path to the entry point.
 * @param {string[]} args Arguments passed to the entry point.
 * @returns {void}
 */
function spawnNode(entry, args) {
  const { spawn } = require("node:child_process");
  const child = spawn(process.execPath, [entry, ...args], {
    stdio: "inherit",
    env: process.env,
  });

  for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) {
    process.on(signal, () => child.kill(signal));
  }

  child.on("error", (error) => {
    process.stderr.write(`mcp launcher: ${error.message}\n`);
    process.exitCode = 1;
  });

  child.on("close", (code, signal) => {
    process.exitCode = signal ? 1 : (code ?? 1);
  });
}

module.exports = {
  TERMUX_CHROMIUM,
  buildModuleRoots,
  hasFlag,
  moduleRoots,
  resolveModule,
  spawnNode,
};
