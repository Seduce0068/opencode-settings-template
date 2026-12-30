#!/usr/bin/env node
/**
 * Cross-platform launcher for Playwright MCP.
 *
 * Termux/Android caveats:
 * - playwright-core throws at load time when process.platform is "android".
 *   The property is redefined to "linux" before the CLI is loaded.
 * - /etc/os-release is absent, so the host platform is pinned explicitly.
 * - The system Chromium is used instead of a downloaded Playwright browser,
 *   because Android has no usable glibc browser build.
 *
 * On desktop Linux none of the overrides are applied: Playwright resolves the
 * platform and the installed browser normally.
 *
 * Android/Termux has no usable Chromium sandbox, so --no-sandbox is the default
 * when the system Chromium is used. Set CHROME_NO_SANDBOX=0 to keep the sandbox
 * enabled; browsing may then fail on Termux. Running the browser in a container
 * or on a desktop host is a safer alternative to disabling the sandbox.
 */
"use strict";

const fs = require("node:fs");
const { TERMUX_CHROMIUM, hasFlag, resolveModule } = require("./mcp-paths.cjs");

// glibc browser builds are incompatible with Bionic libtermux-exec.so;
// strip it from LD_PRELOAD for the child process (see scripts/termux-glibc/README.md).
if (process.env.LD_PRELOAD) {
  process.env.LD_PRELOAD = process.env.LD_PRELOAD.split(":")
    .filter((entry) => !entry.includes("libtermux-exec"))
    .join(":");
  if (!process.env.LD_PRELOAD) delete process.env.LD_PRELOAD;
}

const ENTRY = "@playwright/mcp/cli.js";

const cli = resolveModule(ENTRY);
if (!cli) {
  const installPrefix = process.platform === "win32"
    ? '%USERPROFILE%\\.local\\share\\opencode\\mcp'
    : '"$HOME/.local/share/opencode/mcp"';
  process.stderr.write(
    `Playwright MCP not found. Install it with:\n` +
      `  npm install --prefix ${installPrefix} @playwright/mcp@latest\n`,
  );
  process.exit(1);
}

if (process.platform === "android") {
  Object.defineProperty(process, "platform", {
    value: "linux",
    writable: false,
    enumerable: true,
    configurable: true,
  });

  if (!process.env.PLAYWRIGHT_HOST_PLATFORM_OVERRIDE) {
    process.env.PLAYWRIGHT_HOST_PLATFORM_OVERRIDE = "ubuntu24.04-arm64";
  }
}

const args = process.argv.slice(2);
const useNoSandbox = process.env.CHROME_NO_SANDBOX !== "0";

if (fs.existsSync(TERMUX_CHROMIUM) && !hasFlag(args, "--executable-path")) {
  if (useNoSandbox) args.push("--no-sandbox");
  args.push("--executable-path", TERMUX_CHROMIUM);
}

process.argv = [process.argv[0], process.argv[1], ...args];
require(cli);
