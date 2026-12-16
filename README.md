# opencode-settings-template

OpenCode 向けのグローバル設定・カスタムエージェント定義・コマンド・MCP ランチャー・補助スクリプトの汎用テンプレートです（個人環境固有のパス・ドメイン・バックアップ設定・作業ログを除外済み）。

## 構成

- `agents/`: 役割別カスタムエージェント定義（アーキテクチャ・セキュリティ・テスト・運用レビュー等）
- `commands/`: ワークフロー・選定・クロスレビュー・テスト仕様書コマンド
- `hooks/` / `profiles/` / `instructions/`: フック・プロファイル・システム指示テンプレート
- `*-launcher.cjs` / `plugins/`: MCP ランチャーおよび Termux 通知プラグイン
- `references/test/`: ISO/IEC/IEEE 29119 準拠テスト仕様カタログ
- `scripts/`: 各種補助 Rust / シェルスクリプト（URL・パスは環境変数またはプレースホルダへ置換済み）

## 注意事項

- `opencode.jsonc` は秘密情報を含むため本テンプレートには含まれません。利用者は自分の環境に合わせて作成してください（`.gitignore` により追跡外です）。
- MCP モジュールは固定ルート（`mcp-paths.cjs`）経由で解決されます。利用前にパスを確認してください。
- `templates/` に文書テンプレートが含まれます。

詳細は各ディレクトリの README と、設定ファイルのコメントを参照してください。

## ライセンス

[AGPL-3.0-or-later](./LICENSE)

ただし `references/test/` のカタログは第三者成果物（OWASP の CC BY-SA、NIST の public domain、ISO/IEC 15408 の有償標準等）を含み、
各対象のライセンスと出典は同ディレクトリの README に従います。
