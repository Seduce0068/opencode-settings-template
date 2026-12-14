---
description: 過去のセッションログを raw log から検索する
agent: build
---

次のコマンドを実行し、結果を報告してください。秘密情報を含めないでください。

```bash
~/.config/opencode/scripts/session-search.py "$ARGUMENTS" -n 10
```

報告:

- 該当したセッションのタイトル・日時・役割
- 抜粋
- 根拠に使う場合は session ID を添える
- 必要なら `session-search.py "<query>" --json` で詳細を取る
