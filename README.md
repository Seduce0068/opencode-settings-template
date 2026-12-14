# opencode-settings-template

OpenCode 向けのグローバル設定・カスタムエージェント定義・コマンド・MCP ランチャー・補助スクリプトの汎用テンプレートです（個人環境固有のパス・ドメイン・バックアップ設定・作業ログを除外済み）。

## 構成

- `agents/`: 役割別カスタムエージェント定義（アーキテクチャ・セキュリティ・テスト・運用レビュー等）
- `commands/`: ワークフロー・選定・クロスレビュー・テスト仕様書コマンド
- `hooks/` / `profiles/` / `instructions/`: フック・プロファイル・システム指示テンプレート
- `*-launcher.cjs` / `plugins/`: MCP ランチャーおよび Termux 通知プラグイン
- `references/test/`: ISO/IEC/IEEE 29119 準拠テスト仕様カタログ
- `scripts/`: 各種補助 Rust / シェルスクリプト（URL・パスは環境変数またはプレースホルダへ置換済み）

## ライセンス

[AGPL-3.0-or-later](./LICENSE)
