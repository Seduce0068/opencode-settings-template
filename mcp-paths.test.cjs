"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { describe, it } = require("node:test");

const { buildModuleRoots, hasFlag, resolveModule } = require("./mcp-paths.cjs");

describe("buildModuleRoots (Windows)", () => {
  it("resolves Windows global npm roots in priority order", () => {
    const roots = buildModuleRoots({
      platform: "win32",
      pathModule: path.win32,
      homeDir: "C:\\Users\\alice",
      env: {
        OPENCODE_NODE_MODULES: "D:\\custom\\node_modules",
        USERPROFILE: "C:\\Users\\alice",
        NPM_CONFIG_PREFIX: "D:\\npm-prefix",
        APPDATA: "C:\\Users\\alice\\AppData\\Roaming",
        ProgramFiles: "C:\\Program Files",
      },
    });

    assert.deepEqual(roots, [
      "D:\\custom\\node_modules",
      "C:\\Users\\alice\\.local\\share\\opencode\\mcp\\node_modules",
      "C:\\Users\\alice\\.config\\opencode\\node_modules",
      "D:\\npm-prefix\\node_modules",
      "C:\\Users\\alice\\AppData\\Roaming\\npm\\node_modules",
      "C:\\Program Files\\nodejs\\node_modules",
    ]);
  });

  it("falls back to USERPROFILE\\AppData\\Roaming\\npm\\node_modules when APPDATA is unset", () => {
    const roots = buildModuleRoots({
      platform: "win32",
      pathModule: path.win32,
      homeDir: "C:\\Users\\alice",
      env: {
        USERPROFILE: "C:\\Users\\alice",
        npm_config_prefix: "E:\\global-npm",
      },
    });

    assert.deepEqual(roots, [
      "C:\\Users\\alice\\.local\\share\\opencode\\mcp\\node_modules",
      "C:\\Users\\alice\\.config\\opencode\\node_modules",
      "E:\\global-npm\\node_modules",
      "C:\\Users\\alice\\AppData\\Roaming\\npm\\node_modules",
    ]);
  });

  it("deduplicates Windows roots case-insensitively and ignores blank env vars", () => {
    const roots = buildModuleRoots({
      platform: "win32",
      pathModule: path.win32,
      homeDir: "C:\\Users\\alice",
      env: {
        OPENCODE_NODE_MODULES: "   ",
        HOME: "C:\\Users\\alice",
        NPM_CONFIG_PREFIX: "c:\\users\\alice\\appdata\\roaming\\npm",
        APPDATA: "C:\\Users\\alice\\AppData\\Roaming",
      },
    });

    assert.deepEqual(roots, [
      "C:\\Users\\alice\\.local\\share\\opencode\\mcp\\node_modules",
      "C:\\Users\\alice\\.config\\opencode\\node_modules",
      "c:\\users\\alice\\appdata\\roaming\\npm\\node_modules",
    ]);
  });

  it("excludes Unix/Termux system roots on Windows", () => {
    const roots = buildModuleRoots({
      platform: "win32",
      pathModule: path.win32,
      homeDir: "C:\\Users\\alice",
      env: {
        APPDATA: "C:\\Users\\alice\\AppData\\Roaming",
      },
    });

    assert.ok(!roots.some((r) => r.includes("/usr/") || r.includes("com.termux")));
  });
});

describe("buildModuleRoots (POSIX)", () => {
  it("resolves Unix/Termux roots and uses lib/node_modules for NPM_CONFIG_PREFIX", () => {
    const roots = buildModuleRoots({
      platform: "linux",
      pathModule: path.posix,
      homeDir: "/home/alice",
      env: {
        HOME: "/home/alice",
        NPM_CONFIG_PREFIX: "/opt/npm-global",
      },
    });

    assert.deepEqual(roots, [
      "/home/alice/.local/share/opencode/mcp/node_modules",
      "/home/alice/.config/opencode/node_modules",
      "/opt/npm-global/lib/node_modules",
      "/home/alice/.npm-global/lib/node_modules",
      "/usr/local/lib/node_modules",
      "/usr/lib/node_modules",
      "/data/data/com.termux/files/usr/lib/node_modules",
    ]);
  });

  it("also includes APPDATA\\npm\\node_modules when APPDATA is present on non-win32", () => {
    const roots = buildModuleRoots({
      platform: "linux",
      pathModule: path.posix,
      homeDir: "/home/alice",
      env: {
        HOME: "/home/alice",
        APPDATA: "/mnt/c/Users/alice/AppData/Roaming",
      },
    });

    assert.ok(roots.includes("/mnt/c/Users/alice/AppData/Roaming/npm/node_modules"));
  });
});

describe("resolveModule", () => {
  it("resolves package from Windows %APPDATA%\\npm\\node_modules", () => {
    const roots = buildModuleRoots({
      platform: "win32",
      pathModule: path.win32,
      homeDir: "C:\\Users\\alice",
      env: {
        USERPROFILE: "C:\\Users\\alice",
        APPDATA: "C:\\Users\\alice\\AppData\\Roaming",
      },
    });
    const expected =
      "C:\\Users\\alice\\AppData\\Roaming\\npm\\node_modules\\@playwright\\mcp\\cli.js";

    const resolved = resolveModule("@playwright/mcp/cli.js", {
      roots,
      pathModule: path.win32,
      existsSync: (candidate) => candidate === expected,
    });

    assert.equal(resolved, expected);
  });

  it("prefers NPM_CONFIG_PREFIX over APPDATA on Windows", () => {
    const roots = buildModuleRoots({
      platform: "win32",
      pathModule: path.win32,
      homeDir: "C:\\Users\\alice",
      env: {
        USERPROFILE: "C:\\Users\\alice",
        NPM_CONFIG_PREFIX: "D:\\npm-global",
        APPDATA: "C:\\Users\\alice\\AppData\\Roaming",
      },
    });
    const fromPrefix = "D:\\npm-global\\node_modules\\time-mcp\\dist\\index.js";
    const fromAppData =
      "C:\\Users\\alice\\AppData\\Roaming\\npm\\node_modules\\time-mcp\\dist\\index.js";

    const resolved = resolveModule("time-mcp/dist/index.js", {
      roots,
      pathModule: path.win32,
      existsSync: (candidate) => candidate === fromPrefix || candidate === fromAppData,
    });

    assert.equal(resolved, fromPrefix);
  });

  it("rejects absolute paths and path traversal on Windows", () => {
    const roots = ["C:\\Users\\alice\\AppData\\Roaming\\npm\\node_modules"];
    const opts = { roots, pathModule: path.win32, existsSync: () => true };

    assert.equal(resolveModule("C:\\Windows\\System32\\cmd.exe", opts), null);
    assert.equal(resolveModule("..\\..\\evil.js", opts), null);
    assert.equal(resolveModule("", opts), null);
  });

  it("resolves real files on disk via APPDATA and OPENCODE_NODE_MODULES", () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "mcp-paths-test-"));
    try {
      const appData = path.join(tmpDir, "AppData");
      const pkgEntry = path.join(
        appData,
        "npm",
        "node_modules",
        "demo-mcp",
        "index.js",
      );
      fs.mkdirSync(path.dirname(pkgEntry), { recursive: true });
      fs.writeFileSync(pkgEntry, "module.exports = {};\n");

      const roots = buildModuleRoots({
        platform: process.platform,
        homeDir: path.join(tmpDir, "home"),
        env: { APPDATA: appData },
      });

      assert.equal(resolveModule("demo-mcp/index.js", { roots }), pkgEntry);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});

describe("hasFlag", () => {
  it("matches standalone flags and equals-value flags", () => {
    assert.equal(hasFlag(["--foo", "bar"], "--foo"), true);
    assert.equal(hasFlag(["--foo=bar"], "--foo"), true);
    assert.equal(hasFlag(["--foobar"], "--foo"), false);
  });
});
