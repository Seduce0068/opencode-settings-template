# mcp-relay

複数の MCP サーバーを 1 本に束ね、ツール名に名前空間を付ける std のみの Rust 実装。

## Phase 2（実装済み）

`search_tools` と `call_tool` の 2 本から全ツールに到達できる。定義を全部並べずに済む。

| メソッド | 役割 |
| --- | --- |
| `search_tools` | 名前の部分一致で探す。`prefix` でバックエンドを絞れる |
| `call_tool` | `search_tools` の結果をそのまま渡して実行 |

実測: `search_tools {query: "query-docs"}` → `context7__query-docs` が 1 件。
`call_tool {name: "context7__resolve-library-id"}` → Tokio のメタデータが返る。

## Phase 1（実装済み）

| 機能 | 内容 |
| --- | --- |
| 名前空間 | `context7__query-docs` のように `<prefix>__<tool>` で並べる |
| 転送 | `tools/call` は接頭辞を剥がして該当の下流へ送る |
| 許可リスト | `allow` が空なら全ツール、非空ならそこに載る接頭辞だけ通す |
| 部分障害 | 下流の起動に失敗しても他のバックエンドは動き続ける |

## 設定

`~/.config/mcp-relay/backends.toml`:

```toml
[[backend]]
prefix = "context7"
command = ["npx", "-y", "@upstash/context7-mcp"]
allow = []
```

## 実測

| 項目 | 値 |
| --- | --- |
| 束ねたツール数 | **60**（context7 2 + notebooklm 55 + ファサード 2） |
| initialize | 応答する |
| tools/list | 接頭辞つきで列挙される |
| tools/call | `context7__resolve-library-id` が Tokio を返す |
| 未知の名前空間 | `-32602 unknown namespace` |
| 接頭辞なし | `-32602 tool name needs a namespace prefix` |
| テスト | 8 件通過 |
| clippy | 0 |

## 未実装

- Phase 3: memory / HA / jarvis の統合
- Phase 3: memory / HA / jarvis の統合
- Phase 4: HTTP の MCP（Tavily / Exa）
- Phase 5: 認証の集約

## 参照

`notes/2026-12-06-mcp-relay-hub-design.md`（設計）
