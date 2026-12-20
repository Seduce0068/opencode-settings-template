# AGENTS.md

このリポジトリ（`opencode-settings-template`）は、OpenCode 向けグローバル設定・カスタムエージェント・コマンド・MCP ランチャーのクリーンな公開テンプレート（Tier 0）です。

## 編集・運用ルール

- **シークレット・個人情報厳禁**: API キー・トークン・実ドメイン・個人メールアドレス・ローカル固有の絶対パス（`/home/<user>` 以外の実ユーザー名や社内・自宅 LAN IP）をコミットしないこと。
- **`opencode.jsonc` は追跡禁止**: ローカル環境固有の認証設定やプロバイダ鍵を含む `opencode.jsonc` は `.gitignore` で除外したまま維持すること。
- **プレースホルダと環境変数の利用**: スクリプトや設定例では `${HOME}`・`example.invalid`・環境変数プレースホルダを使用すること。
- **スキル定義の規約**: `skills/*/SKILL.md` を追加する場合は、YAML フロントマターに `name:` と `description:` を必須記載すること。
- **ライセンス**: コード・ドキュメントは [AGPL-3.0-or-later](./LICENSE) に準拠すること。
  ただし `references/test/` のカタログは OWASP（CC BY-SA）・NIST（public domain）・ISO/IEC 15408（有償標準）等の第三者成果物を含み、
  各対象のライセンスと出典は [references/test/README.md](references/test/README.md) に従う。

## CI ゲートとローカル確認

PR 作成前に以下を確認すること。

- `.github/workflows/check.yml`: 追跡ファイルのシークレットパターン検査、`opencode.jsonc` 非追跡ガード、
  `AGENTS.md` / `skills/*/SKILL.md` 検証、シェル・Python・JSON 構文検査。
- `.github/workflows/secret-scan.yml`: `Seduce0068/workflows` の `secret-gates.yml`（SHA ピン留め）によるコミット履歴スキャン。

```bash
# opencode.jsonc が追跡外かつ .gitignore に含まれることを確認
! git ls-files | grep -qE '(^|/)opencode\.jsonc$' && grep -qxF 'opencode.jsonc' .gitignore
```
