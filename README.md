# opencode-settings-template

OpenCode 向けのグローバル設定・カスタムエージェント定義・コマンド・MCP ランチャー・
補助スクリプトの汎用テンプレート（Tier 0 公開版）です。
個人環境固有のパス・ドメイン・バックアップ設定・作業ログを除外済みです。
プログラミング用途だけでなく、**Markdown 文書管理や Git の履歴運用**にもそのまま活用できるため、一般層への OpenCode 導入時のベース設定としても利用できます。

> 非公開 upstream と同期（最終同期日: 2026-12-28）

`opencode.jsonc` は全プラットフォームで同一構成を保ち、環境依存の差は次の 3 層で吸収します
（パス置換スクリプトや git フックは使いません）。

- Node 実行ファイル: PATH 上の `node` を使う
- モジュール解決: `mcp-paths.cjs` が候補ルートを順に探索する
- ブラウザ: ランチャーが Termux の Chromium の有無で引数を切り替える

シェルは PATH 上の `bash` を指定します（`"shell": "bash"`）。
Termux の `termux-exec` は opencode 起動時の環境から子プロセスへ継承されます。

## クイックスタート

```bash
git clone https://github.com/Seduce0068/opencode-settings-template
cd opencode-settings-template

# 1. opencode.jsonc が追跡外であることを確認
git ls-files | grep -E '(^|/)opencode\.jsonc$' && exit 1 || echo "OK"

# 2. MCP モジュールの解決ルートを確認
cat mcp-paths.cjs
```

ローカルで実際に運用する場合は、各自の環境に合わせて `opencode.jsonc` を作成してください
（`.gitignore` により追跡対象外です）。

## 構成と導線

| パス | 内容 | 入口 |
| --- | --- | --- |
| `AGENTS.md` | Tier 0 境界・編集規約・CI ゲート一覧 | [AGENTS.md](AGENTS.md) |
| `agents/` | 役割別カスタムエージェント定義（アーキテクチャ・セキュリティ・テスト・運用レビュー等） | `agents/` |
| `commands/` | ワークフロー・選定・クロスレビュー・テスト仕様書コマンド | `commands/` |
| `hooks/` / `profiles/` / `instructions/` | フック・プロファイル・システム指示テンプレート | `instructions/sovereign-persona.md` |
| `*-launcher.cjs` / `plugins/` | MCP ランチャーおよび Termux / TUI 通知プラグイン | `mcp-paths.cjs` |
| `references/test/` | ISO/IEC/IEEE 29119 準拠テスト仕様カタログ | [references/test/README.md](references/test/README.md) |
| `scripts/` | 補助 Rust / シェルスクリプト（`dsh-ctl`, `mcp-relay`, `termux-glibc` 等） | [scripts/dsh-ctl/README.md](scripts/dsh-ctl/README.md) / [scripts/mcp-relay/README.md](scripts/mcp-relay/README.md) / [scripts/termux-glibc/README.md](scripts/termux-glibc/README.md) |
| `templates/` | 除外パターン等の補助テンプレート（`antigravityignore` 等） | `templates/antigravityignore` |

## 前提

| 項目 | 要件 |
| --- | --- |
| `node` | PATH から解決できること |
| `bash` | PATH から解決できること（`shell` 設定） |
| MCP モジュール | 下記いずれかの `node_modules` に導入済みであること |
| `OPENCODE_LD_PRELOAD` | Termux の `libtermux-exec.so`（任意） |

### Windows 推奨前提（導入導線）

Windows 環境では、補助スクリプト（`scripts/*.rs` / `.sh`）やツール連携を安定して動かすため、以下 3 点を前提として導入することを推奨します。

- **Git Bash**（Git for Windows 同梱の `bash` / `sqlite3` / GNU ユーティリティ）
- **Rust ツールチェーン**（`rustup` 経由の `cargo` / `rustc`）
- **`rust-script`**（`cargo install rust-script`）

Git Bash のログインシェルで `~/.cargo/bin` や `~/.local/bin` が見えない場合は、`~/.bashrc` に冪等な PATH 追加を入れてください。

```bash
for d in "$HOME/.cargo/bin" "$HOME/.local/bin"; do
  case ":$PATH:" in *":$d:"*) ;; *) export PATH="$d:$PATH" ;; esac
done
```

### ドメイン不要のリモート接続（Tailscale・任意）

独自ドメインを持っていない環境でも、自宅 PC に [Tailscale](https://tailscale.com/) を導入するだけで、ポート開放なしに別 PC やスマホから安全に自宅 PC の OpenCode へ接続できます（スマホ連携は任意）。
固定回線・モバイル回線の双方で IPv6 が使える環境では、Tailscale が IPv6 経由の直接接続（Direct）を確立しやすくなり、CGNAT 越えの中継遅延を抑えられます（ポート直開きは不要）。
Android 等で **AdGuard（ローカル VPN）** を使っている場合は OS の VPN 枠が 1 つのため同時常駐できません。接続時だけ AdGuard を一時停止して Tailscale を ON にする手動切替で回避してください。詳細な手順は `agents-template` の `docs/SHARING-QUICKSTART.md` を参照してください。

`mcp-paths.cjs` は次の順でモジュールを探索します。

1. `OPENCODE_NODE_MODULES`（明示的な上書き用）
2. `$HOME/.local/share/opencode/mcp/node_modules`（推奨の固定ルート）
3. `$HOME/.config/opencode/node_modules`
4. `NPM_CONFIG_PREFIX` 配下の `node_modules`（Windows: `<prefix>\node_modules` / Unix: `<prefix>/lib/node_modules`）
5. Windows の npm グローバル既定（`%APPDATA%\npm\node_modules`、`%ProgramFiles%\nodejs\node_modules`）
6. Unix / Termux のグローバル既定（`$HOME/.npm-global/lib/node_modules`、`/usr/local/lib/node_modules`、
   `/usr/lib/node_modules`、`/data/data/com.termux/files/usr/lib/node_modules`）

既存のグローバル導入は 4〜6 で解決されるため、固定ルートへの再導入は必須ではありません。

## MCP モジュールの導入

Termux・Kubuntu とも同じコマンドで固定ルートへ導入できます。

```bash
mkdir -p "$HOME/.local/share/opencode/mcp"
npm install --prefix "$HOME/.local/share/opencode/mcp" \
  chrome-devtools-mcp@latest \
  @mozilla/firefox-mcp@latest \
  @playwright/mcp@latest \
  @modelcontextprotocol/server-memory@latest \
  time-mcp@latest
```

`package.json` と `package-lock.json` が生成され、バージョンが固定されます。

### Termux（Android・任意）

Google Play 版は更新停止・非互換のため避け、**F-Droid 版または GitHub Releases 版**の Termux を導入してください。
自宅 PC へ Tailscale 経由で SSH 接続するだけの軽量運用でも、端末ローカル運用でも利用できます。

```bash
pkg update && pkg upgrade -y
pkg install -y git openssh nodejs-lts bash chromium
export OPENCODE_LD_PRELOAD="/data/data/com.termux/files/usr/lib/libtermux-exec.so"
```

`OPENCODE_LD_PRELOAD` は必須ではありません。未設定の場合は空文字として展開され、
プリロードは行われません。

### Kubuntu

追加の環境変数は不要です。`node` と `bash` が PATH にあり、Google Chrome が導入済みであれば
`chrome-devtools` はそのまま動作します。Playwright は `~/.cache/ms-playwright` のブラウザを使うため、
未導入なら次を実行します。

```bash
npx playwright install chromium
```

### Windows (PowerShell・参考)

`{env:HOME}` を使うため、`HOME` をユーザープロファイルに設定します。

```powershell
setx HOME $env:USERPROFILE
```

`setx` で設定した値は、新しく起動したシェルから有効になります。`bash` と `node` が PATH に必要です。

グローバル導入した MCP モジュールは `%APPDATA%\npm\node_modules` および
`NPM_CONFIG_PREFIX`（設定時）から自動探索されます。独自の npm prefix を使っている場合は
`npm prefix -g` で配置先を確認し、必要に応じて `OPENCODE_NODE_MODULES` を明示指定してください。

```powershell
npm prefix -g
setx OPENCODE_NODE_MODULES "$env:APPDATA\npm\node_modules"
```

## MCP 構成

| サーバ | 起動方法 | 備考 |
| --- | --- | --- |
| chrome-devtools | `node` + `chrome-devtools-mcp-launcher.cjs` | Termux: システム Chromium / Kubuntu: Chrome 自動検出 |
| firefox | `node` + `firefox-mcp-launcher.cjs` | 専用プロファイル (`~/.local/share/firefox-mcp-profile`)・既定 `slim` プリセット・Firefox 153+ 要件 |
| playwright | `node` + `playwright-mcp-launcher.cjs` | Termux: platform を `linux` に提示し Chromium |
| memory | `node` + `mcp-node-launcher.cjs` | モジュールは `mcp-paths.cjs` が解決 |
| timemcp | `node` + `time-mcp-launcher.cjs` | 起動バナーを除去して JSON-RPC のみ転送 |
| serena | `{env:HOME}/.local/bin/serena` | 未導入環境では接続失敗（他へ影響なし） |

ランチャーはすべて `{env:HOME}/.config/opencode/` 配下に配置する想定で、
`mcp-paths.cjs`（モジュール解決・フラグ判定・Termux Chromium パス）を共有します。

## Termux のヘッドレスブラウザ

Termux には Playwright の Linux ARM64 ビルドを取得できますが、`playwright-core` は
`process.platform === "android"` を未サポートとして読み込み時に例外を投げます。
`playwright-mcp-launcher.cjs` が `linux` として提示してから読み込むことで回避します。

ブラウザは両 MCP とも `pkg install chromium` のシステム Chromium (Bionic) を使います。
glibc 版 Playwright ブラウザの構築手順は [scripts/termux-glibc/README.md](scripts/termux-glibc/README.md)
にあり、必要時に `--executable-path` を切り替えられます。

- 実行ファイル: `/data/data/com.termux/files/usr/lib/chromium/chrome`
- ランチャーが Chromium の存在を検出し、`--executablePath` と `--executable-path` を自動で付与する
- Android では sandbox と `/dev/shm` が使えないため、`--no-sandbox` と `--disable-dev-shm-usage` を自動で渡す
- `playwright-mcp-launcher.cjs` が `process.platform` を `linux` として提示する
- Kubuntu ではこれらの上書きを行わず、通常のブラウザ検出に任せる

Playwright の永続プロファイルは `~/.cache/ms-playwright/mcp-chromium-<workspace-hash>` に作成され、
自動出力は `~/.cache/playwright-mcp/output` に退避します。

## Serena の導入 (Termux)

Termux では `psutil` の公式 sdist が Android を拒否し、`cryptography` のソースビルドは
`dlopen` に失敗します。次の手順で導入します。

### 1. psutil の patched wheel

```bash
mkdir -p /data/data/com.termux/files/usr/tmp/serena && cd /data/data/com.termux/files/usr/tmp/serena
URL=$(curl -s https://pypi.org/pypi/psutil/7.0.0/json \
  | python3 -c 'import sys,json
urls = json.load(sys.stdin)["urls"]
print([u["url"] for u in urls if u["packagetype"] == "sdist"][0])')
curl -sL -o psutil.tar.gz "$URL" && tar xf psutil.tar.gz
OLD='LINUX = sys.platform.startswith("linux")'
NEW='LINUX = sys.platform.startswith(("linux", "android"))'
sed -i "s/$OLD/$NEW/" psutil-7.0.0/psutil/_common.py
uv build --wheel --out-dir wheels ./psutil-7.0.0
```

### 2. serena-agent の導入

```bash
pkg install -y python-cryptography
uv tool install -p "$(command -v python3)" --find-links wheels serena-agent
```

`cryptography` は Termux パッケージ版に差し替えます
（`python3.14` の部分は利用中の Python バージョンに合わせて読み替えてください）。

```bash
SYS=/data/data/com.termux/files/usr/lib/python3.14/site-packages
VENV=$HOME/.local/share/uv/tools/serena-agent/lib/python3.14/site-packages
rm -rf "$VENV/cryptography" && cp -a "$SYS/cryptography" "$VENV/cryptography"
```

### 3. pywebview の Android 対応

`pywebview` は Android で `ANDROID_APP_PATH` を参照し、未設定だと `os.path.exists(None)` で落ちます。
serena の MCP 環境変数に `ANDROID_APP_PATH={env:HOME}` を設定してください。

## 注意事項

- `opencode.jsonc` は秘密情報を含むため本テンプレートには含まれません。
  利用者は自分の環境に合わせて作成してください（`.gitignore` により追跡外です）。
- MCP モジュールは固定ルート（`mcp-paths.cjs`）経由で解決されます。利用前にパスを確認してください。
- 変更時は [AGENTS.md](AGENTS.md) の Tier 0 サニタイズ規約を確認してください。

## ライセンス

[AGPL-3.0-or-later](./LICENSE)

ただし `references/test/` のカタログは第三者成果物（OWASP の CC BY-SA、NIST の public domain、
ISO/IEC 15408 の有償標準等）を含み、各対象のライセンスと出典は
[references/test/README.md](references/test/README.md) に従います。
