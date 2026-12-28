# opencode-settings-template

OpenCode 向けのグローバル設定・カスタムエージェント定義・コマンド・MCP ランチャー・補助スクリプトの汎用テンプレート（Tier 0 公開版）です。個人環境固有のパス・ドメイン・バックアップ設定・作業ログを除外済みです。

## クイックスタート

```bash
git clone https://github.com/Seduce0068/opencode-settings-template
cd opencode-settings-template

# 1. opencode.jsonc が追跡外であることを確認
git ls-files | grep -E '(^|/)opencode\.jsonc$' && exit 1 || echo "OK"

# 2. MCP モジュールの解決ルートを確認
cat mcp-paths.cjs
```

ローカルで実際に運用する場合は、各自の環境に合わせて `opencode.jsonc` を作成してください（`.gitignore` により追跡対象外です）。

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

## 注意事項

- `opencode.jsonc` は秘密情報を含むため本テンプレートには含まれません。利用者は自分の環境に合わせて作成してください（`.gitignore` により追跡外です）。
- MCP モジュールは固定ルート（`mcp-paths.cjs`）経由で解決されます。利用前にパスを確認してください。Windows ネイティブ環境では `%APPDATA%\npm\node_modules` および `NPM_CONFIG_PREFIX` 配下を自動探索し、任意の配置先を使う場合は環境変数 `OPENCODE_NODE_MODULES` で上書きできます（例: `setx OPENCODE_NODE_MODULES "$env:APPDATA\npm\node_modules"`）。
- 変更時は [AGENTS.md](AGENTS.md) の Tier 0 サニタイズ規約を確認してください。

## ライセンス

[AGPL-3.0-or-later](./LICENSE)

ただし `references/test/` のカタログは第三者成果物（OWASP の CC BY-SA、NIST の public domain、ISO/IEC 15408 の有償標準等）を含み、
各対象のライセンスと出典は [references/test/README.md](references/test/README.md) に従います。
