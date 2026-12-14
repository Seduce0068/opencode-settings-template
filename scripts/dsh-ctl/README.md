# dsh-ctl

DSH の再起動・停止・起動・状態確認をアプリケーションメニューから行う。

## インストール

```bash
~/.config/opencode/scripts/dsh-ctl/install.sh
```

## メニューに追加される項目

| 名前 | 動作 |
| --- | --- |
| DSH を再起動 | `systemctl --user restart` → HTTP 応答まで待つ |
| DSH を停止 | `systemctl --user stop` |
| DSH を起動 | `systemctl --user start` → HTTP 応答まで待つ |
| DSH の状態 | 稼働状態と起動時刻を通知 |
| DSH を開く | `https://app.example.invalid/` をブラウザで開く |
| DSH のログ | 端末で `journalctl -f` |

## 注意

- **再起動は実行中のターンを切る。** ターンが走っていないことを確認してから使う。
- `KillMode=mixed` / `TimeoutStopSec=300` により、子プロセスには猶予がある。
- 再起動後、Caddy 側のトークン同期に数秒かかる。`dsh-ctl` はローカル 3081 が応答するまで待つ。
