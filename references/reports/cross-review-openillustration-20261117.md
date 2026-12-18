---
type: Reference
title: "openIllustration 6パス・クロスレビュー進捗"
description: "修正なし（read-only）エージェントチームで観点を変え5回レビューし、6回目で重複・妥当性を吸収して todo へ追加するための作業記録。"
tags:
  - cross-review
  - openillustration
  - progress
generated:
  by: dsh (lead)
  at: "2026-11-17T19:30:00+09:00"
status: in-progress
---

## 目標

プロジェクト全体を様々な観点でクロスレビューする。修正は行わないエージェントチームをふんだんに使い、5回繰り返し、6回目で重複・妥当性などを吸収してプロジェクトルートの `todo.md` に追加する（2026-11-17 ユーザー指示で変更）。

## 対象と既知資産

- 対象リポジトリ: `/home/<user>/work/openIllustration`（master、origin/master と同期、作業ツリー clean、2026-11-17 確認）
- 既存レビュー: `docs/REVIEW_REPORT.md`（623行、複数回のクロスレビュー記録）
- 既存タスク棚卸し: `docs/TASK_INVENTORY.md`（351行）
- todo 追記先: **プロジェクトルートの `todo.md`**（2026-11-17 のユーザー指示で変更。グローバル `~/.config/opencode/todo.md` には追記しない）
  - 運用は `~/.agents/AGENTS.md` 第12節、`~/.config/opencode/AGENTS.md` 第1節、プロジェクト `AGENTS.md` に明記済み。

## パス計画と進捗

| パス | ラウンド | 観点（エージェント数） | 状態 |
| --- | --- | --- | --- |
| 1 | 1 | セキュリティ / アーキテクチャ / 運用 / テスト品質（起動8体、完了4体） | 完了 2026-11-17 |
| 2 | 2 | 認証プロトコル / 決済ステートマシン（2体、並行チームが R1/R2 をカバー） | 完了 2026-11-17 |
| 3 | 3 | Rustコード正確性 / フロントエンド / 並行・DB / CLI・スクリプト（4体） | 完了 2026-11-17 |
| 4 | 4 | CI・E2E / 設定・シークレット / 可観測性 / 依存・ライセンス（4体） | 未着手 |
| 5 | 5 | ドキュメント整合 / 要件トレーサビリティ / 敵対的検証 / 既存レビューの妥当性（4体） | 未着手 |
| 6 | 6 | 重複排除・妥当性判定・todo 追記 | 未着手 |

## エージェント共通ルール

- 読み取り専用（`read` / `glob` / `grep`、および `git log` / `git diff` / `git show` / `wc` 等の非破壊コマンドのみ）。`edit` / `write` 禁止。ビルド・テスト実行禁止（成果物を生成するため）。
- 出力は日本語。各指摘に `{ID, 重大度, file:line, 根拠（実際のコード/設定）, 説明, 推奨対応, 既知/新規, 確信度}` を付ける。
- 「既知/新規」は `docs/TASK_INVENTORY.md` と `docs/REVIEW_REPORT.md` を照合して判定する。新規指摘を優先する。
- 推測は推測と明記し、事実確認できないものは「要確認」とする。コード・設定の実テキストを根拠にする。

## 並行する他チームの資産（統合対象）

- `docs/UNKNOWN_TASKS_INVESTIGATION.md`（2026-11-17T19:37:13+09:00 作成、別エージェントチームが同一目標で6ラウンド調査中）。本ファイルは他チーム所有のため lead は編集しない。6回目の統合時に内容を吸収する。
- 親による Runtime Proof（2026-11-17、実コード確認）:
  - R1-17: `validate_age` は `server/src/lib.rs:1297`（`/auth/verify` のみ）と定義 `:2457` にのみ存在し `oidc.rs` に呼び出しなし。**確定**。
  - R1-18: `server/src/oidc.rs:61` で `Path=/auth/refresh`、ログアウトは `/auth/logout`（`lib.rs:1418`）。Cookie が送られない。**確定**。
  - R1-19: `server/src/oidc.rs:256` に `nbf` 定義のみ、`validate_nbf` 設定なし。**確定**。
  - R1-10: `client/index.html:7` の Tailwind CDN と `:9` の Google Fonts に SRI なし。**確定**。
  - R1-12: `client/src/lib.rs:8` で `API_BASE` が `http://localhost:3000` 固定。**確定**。

## 指摘の蓄積

### パス1

#### p1-ops2（運用・保守 / SRE視点）完了 2026-11-17

新規 8件・既知 2件。主な新規指摘:

| ID | 重大度 | 根拠 | 概要 |
| --- | --- | --- | --- |
| O1 | 高 | `docs/BACKUP_RESTORE_RUNBOOK.md:101-105`, `scripts/backup-rotate.sh:95-96` | Runbook は `verify_backup` と `verify_audit_log` の両方を必須とするが自動化は `verify_backup` のみ。監査連鎖が壊れたスナップショットが「検証済み」として保持され、古い健全世代消滅後に復旧不能 |
| O2 | 中 | `docs/OPERATIONAL_POLICY.md:102-144`, `scripts/backup-rotate.sh:9-23` | 環境変数リファレンスにバックアップ/運用変数（`BACKUP_GPG_RECIPIENT` / `ALERT_CMD` / `RETENTION_DAYS` 等）が欠落 |
| O4 | 中 | `docs/KEY_ROTATION_RUNBOOK.md:85-87`, `server/src/lib.rs:118-142` | 鍵ローテーションの確認に使う `openillustration_http_errors_total` は全4xx/5xxの単一合計でラベルなし。「増えていない」確認が成立しない |
| O5 | 中 | `scripts/backup-rotate.sh:116-133` | `sort -zr` はファイル名順、削除判定は `stat -c %Y`（mtime）で混在。Runbook 説明と乖離 |
| O6 | 中 | `server/src/bin/restore_db.rs:165-177` | 置換後 `validate_backup` 失敗時に safety copy への自動ロールバックが無く、壊れた DB が残る |
| O7 | 中 | `server/src/lib.rs:642-656` | drain タイムアウトを警告ログのみで飲み込み、強制切断後も exit 0 |
| O10 | 低 | `docs/BACKUP_RESTORE_RUNBOOK.md:169-175` | 「未解決事項」に実装済みの暗号化・オフサイト・通知が重複して残り、現行状態と矛盾 |
| O3 | 中 | 既知 | アラート通知失敗が `|| true` で握りつぶされる（既知: 通知先ラッパー未接続） |
| O8, O9 | 中 | 既知 | IP ゲート配下のプローブ経路、CI 停止中の代替ゲート（記録済み） |

総評: バックアップ基盤自体は作り込まれているが「検証済みと宣言する経路」と「自動化された経路」のずれ（O1/O2/O10）、失敗を上位に伝えない経路（O3/O7）がサイレント障害化の原因。O1〜O4 を本番移行ゲートの優先課題とすべき。

#### p1-security（セキュリティ視点）完了 2026-11-17

新規 6件（High 4 / Medium 2）・既知 6件。主な新規指摘:

| ID | 重大度 | 根拠 | 概要 |
| --- | --- | --- | --- |
| S1 | High | `server/src/oidc.rs:757,766-769`, `server/src/lib.rs:307-310` | `refresh()` が `revoked_subs_before` を検査せず、閾値より新しい `iat` を発行するため sub 単位全失効がリフレッシュで回避される（fail-open） |
| S2 | High | `server/src/lib.rs:2241-2245` | `PINATA_JWT` 未設定時に `QmMockPinata...` を発行する fail-open。本番で設定忘れでもアップロード 200 で副作用がサイレント継続 |
| S3 | High | `server/migrations/001_initial_schema.sql:18`, `server/src/lib.rs:2415-2423` | 新規投稿が既定 `Approved` で保存され、レビューなしで即公開・販売可能（設計意図の確認が必要） |
| S4 | Medium | `server/src/lib.rs:1988-1992,2006-2015` | BAN の `duration_days` が監査ログ記録のみで DB に期限保存されず、期間指定でも無期限 BAN |
| S10 | Medium | `server/src/lib.rs:1230-1247` | 監査理由 `reason` が認証済み全ユーザーへ全文公開。エクスポートの既定マスク方針を迂回 |
| S11 | Medium | `server/src/payments.rs:411-419,444-448` | ウォレット所有証明の成功が永続化されず、verify が bind 済みを要求しない（ADR-0003 の証跡 GAP） |
| S5,S6,S7,S8,S9,S12 | — | 既知 | UNKNOWN R1-17（年齢ゲート）, R1-18（Cookie Path）, R1-10（CDN/SRI）, R2-09（非Approved配信）, R1-19（nbf）, R1-23（pending上限） |

総評: 残リスクは「認証・認可の各経路への一貫したポリシー適用」と「本番設定の fail-closed 強制」に集中。S1/S2/S5/S6 を優先ゲート候補とする。

#### p1-test2（テスト品質視点）完了 2026-11-17

新規 7件・既知 1件。H-1（価格テスト空文化）は修正済みを確認。主な指摘:

| ID | 重大度 | 根拠 | 概要 |
| --- | --- | --- | --- |
| T1 | Medium | `tests.rs:7197-7198,7220-7226`, `lib.rs:92-93` | 404 エラーカウンタが絶対値 `>= 1` のみ。グローバル `AtomicU64` で他テストの4xxに依存する順序フレーク。before との差分を検証すべき |
| T2 | Medium | `tests.rs:81-102,925-926,1118-1119,1142,6866-6868` | 環境変数を remove したまま復元せず、`ENV_LOCK` 外で env を読むテストもある。外部で `ALLOW_IPV4_LOCALHOST=1` を設定すると順序依存で失敗し得る |
| T3 | Medium | `tests.rs:6137-6143,6166-6176` | BAN 監査 details が `contains("30")` のみで、duration_days の格納キーを固定できていない（S4 と関連） |
| T4〜T8 | Low | 各テスト | 拒否理由未検証、`/policy/age` の値がブラックリスト依存、Cookie 属性の部分一致、checksum fixture が `abc`、必須フィールド欠落テストに対照正常系なし |

総評: 弱点は「絶対値アサーション」「env 初期値の未復元」「監査詳細の部分文字列一致」の3点。変異シナリオは未実行の推論で、採用前に実測推奨。

#### 親による追加 Runtime Proof（新規高重大度の裏取り）

- S1: `server/src/oidc.rs:766-769` で失効閾値より新しい `iat` を `max(now_ts, threshold+1)` として明示発行。**確定**。
- S2: `server/src/lib.rs:2241-2245` で `PINATA_JWT` 未設定時に `"mock_jwt"` を既定値とし `QmMockPinata...` を返す。**確定**。
- S3: `001_initial_schema.sql:18` が `status ... DEFAULT 'Approved'`、upload insert は status 未指定。**確定**。
- S4: `lib.rs:1988-1992` で期間検証、`2006-2015` で `is_banned=TRUE` 更新＋監査 details に `duration_days` 文字列を記録のみ。期限列なし。**確定**。

#### p1-arch2（アーキテクチャ・状態管理視点）完了 2026-11-17

新規 5件・既知 3件。主な指摘:

| ID | 重大度 | 根拠 | 概要 |
| --- | --- | --- | --- |
| A1 | Medium | `server/src/lib.rs:477-484` | リモート DB では `acquire_instance_lock` をスキップし warn のみ。複数ライター検出不能 |
| A2 | Medium | `server/src/lib.rs:153-166` | 書き込みロックのキーが `Connection` の実体アドレス。別接続経路では直列化が効かない |
| A3 | Medium | `server/src/payments.rs:467-471,506-508` | 決済ステータス更新が `begin_write_tx` を通らず直接 `db.transaction()`。書き込み直列化の枠外 |
| A4 | Medium | `server/src/lib.rs:875-894,909-930` | IPFS/ドレイン/モデレーション周期の不正値が警告なしで既定へフォールバック（設定ごとに扱いが不一致） |
| A5 | High | 既知（規約）/新規（ガード欠如） | `ALLOW_MOCK_AUTH=1` に本番ガードがなく、設定だけで mock_token・ゼロ署名受理＋CORS dev 既定が有効化 |
| A6 | Medium | 既知 | 失効状態がメモリと DB の二重管理で、更新途中失敗で不整合、他プロセス更新は反映されない |
| A7, A8 | Low | 新規 | ADR-0001 と ARCHITECTURE_DIAGRAM の現行記載が実装（OIDC/RS256/年齢ポリシー、`/policy/age`、`/metrics`）より古い |

総評: 中核の直列化・排他は「ローカルDB・単一プロセス」前提で設計されているが、リモートDB、決済ロックバイパス、設定サイレントフォールバック、mock 本番ガード欠如が残る。

#### 親による追加 Runtime Proof（アーキテクチャ指摘）

- A1: `lib.rs:477-484` で `local_path` がある場合のみロック取得、else で warn。**確定**。
- A2: `lib.rs:153` の `write_lock` が `db as *const Connection as usize` をキーに使用。**確定**（アドレス再利用リスクは推論）。
- A3: `payments.rs:467-471` が直接 `state.db.transaction()`、`lib.rs:170-179` の `begin_write_tx` は別経路。**確定**。
- A4: `lib.rs:875-894,909-930` の各パーサが `.unwrap_or(既定値)` で warn なし。**確定**。

### パス1 まとめ

- 起動エージェント8体（うち初期4体は失敗、再起動4体すべて完了）。採用候補: 新規 High 6件（O1, S1, S2, S3, A5 ＋ UNKNOWN R1-09/R1-10 等）、新規 Medium 15件以上。
- 既知との重複は S5〜S9/S12, O3/O8/O9, A6 を除外。他チーム UNKNOWN の R1/R2 也很重要で、6回目の統合対象に含める。
- 全指摘を 6回目の重複排除・妥当性判定へ引き継ぐ。

## パス2（認証プロトコル / 決済ステートマシン）完了 2026-11-17

並行チームが R1/R2（認証・決済・要件・設計）をカバー済みのため、重複を避け「暗号学的・ステートマシン的_correctness_」に特化した2体を起動。

### p2-auth（認証プロトコル）

| ID | 重大度 | 根拠 | 概要 |
| --- | --- | --- | --- |
| P2A-1 | High | `oidc.rs:761-770` vs `:630-650`, `lib.rs:307-311` | **S1 と同一根本原因（重複）**。refresh が失効閾値を `+1` で乗り越え、閾値自体も更新しない |
| P2A-2 | Medium | `oidc.rs:615-622` vs `:757`, `lib.rs:1333` | OIDC callback に `ensure_user_not_banned` が無く、BAN 用户在ログインでセッション再取得（BAN 無効化） |
| P2A-3 | High(潜在) | `jpki.rs:17-46,73-79`, `lib.rs:1320-1339` | JPKI 提示証明書が自己署名を受理（発行者・トラストチェーン・失効・proof 検証皆無）。任意鍵を「本人確認済み」として登録しうる。現状モック専用のため潜在 |
| P2A-4 | Low〜中 | `oidc.rs:607-612` | code flow なのに `at_hash` を必須化。OIDC 仕様では code flow は OPTIONAL で、準拠 OP を誤拒否しうる |

親 Runtime Proof: P2A-2 は `oidc.rs` に `ensure_user_not_banned` が `:757`（refresh）にのみ存在し callback に無し。**確定**。P2A-3 は `jpki.rs:36-46` が X.509 parse＋validity＋公開鍵抽出のみ、`:73-79` が自己署名証明書を成功ケース。**確定**。P2A-4 は `:607-612` で `at_hash` 欠落を即 401。**確定**。

### p2-pay（決済ステートマシン）

| ID | 重大度 | 根拠 | 概要 |
| --- | --- | --- | --- |
| P2P-1 | Medium | `ADR-0003:82-83`, `payments.rs:461-465`, `tests.rs:4299-4321` | ADR は reorg 検知→`DETECTED` 逆行を要求するが実装・テストとも「確定を戻さない」。外部 reorg で誤確定が残る |
| P2P-2 | Medium | `payments.rs:431-435,449-458`, `ADR-0003:86-89` | `MISMATCH` が拒否リストに無く、verifier の別結果で自動 `FINALIZED` へ復帰し手動対応要件が破られる |
| P2P-3 | Low〜中 | `payments.rs:373-387` | `reject_if_expired` が `FAILED`/`MISMATCH` も `EXPIRED` で上書きし手掛かりを消す |
| P2P-4 | Low | `payments.rs:364-370` vs `:404,437` | `get_order` が期限判定せず `PENDING` を返し続け、利用者が期限後送金してしまう |
| P2P-5 | Medium | `payments.rs:86-95,40-55,32-38,444-448`, `ADR-0003:99-101` | `PaymentVerification` にコントラクト同一性フィールドが無く、別 ERC20 の Transfer でも照合を通過しうる（構造的課題） |

親 Runtime Proof: P2P-1 は ADR `:82-83` が reorg 逆行を要求、`payments.rs:464` は `>= required_confirmations` で即 `FINALIZED`。**確定**。P2P-2 は拒否リストが `EXPIRED`/`FAILED` のみ。**確定**。P2P-3 は SQL が `status NOT IN (FINALIZED, EXPIRED)`。**確定**。P2P-5 は `PaymentVerification` に contract フィールド無し、`ALLOWED_CHAINS` にアドレスはあるが verifier へ渡す経路なし。**確定**。

### パス2 まとめ

- 起動2体・完了2体（失敗なし）。S1/P2A-1 の重複を吸収。
- 新規候補: P2A-2, P2A-3, P2A-4, P2P-1〜5（計8件）。いずれも親 Runtime Proof 済み。
- 6回目の統合へ引き継ぐ。

## パス3（Rustコード正確性 / フロントエンド / 並行・DB / CLI・スクリプト）2026-11-17

起動4体、すべて完了。P3R-1 は P3D-5 と同一根本原因（safety copy 秒精度）として重複吸収。

### p3-cli（CLI・スクリプト）完了

| ID | 重大度 | 根拠 | 概要 |
| --- | --- | --- | --- |
| P3S-1 | 中 | `scripts/backup-cron-wrapper.sh:9-17` | 環境ファイルを `source` しており事実上 eval。所有者・0600 検証が無く、Runbook の要求（openillustration/600）と乖離 |
| P3S-2 | 中 | `scripts/backup-rotate.sh:84-105`, `deploy/*.service` | `umask` 未設定で chmod 失敗時も警告のみ。平文/.gpg が 0644 で生成され他ユーザーから読める |
| P3S-3 | 中 | `scripts/backup-rotate.sh:121-133` | プロセス置換 `< <(find...|sort)` の終了コードが伝播せず、find 失敗時に `kept=0 pruned=0 complete` で exit 0（fail-open） |
| P3S-4 | 中 | `scripts/backup-rotate.sh:95-105,121-133`, `backup_db.rs:112-153` | gpg 部分失敗の `.gpg` が残り min_keep 枠に算入／復旧対象に誤選択。復号ラウンドトリップ検証なし |
| P3S-5 | 中 | `scripts/prepare-distribution.sh:15-38,58-84` | cargo-deny 未インストール時に `> DEPENDENCIES.tsv` で空化、古い LICENSE 本文が残り矛盾成果物 |
| P3S-6 | 低 | `server/src/bin/*_db.rs` の `--database-token` | トークンを CLI 引数で渡すと `ps`/cmdline/履歴に平文残存 |
| P3S-7 | 低 | `scripts/backup-rotate.sh:35-42,118` | `RETENTION_DAYS` に上限が無く、オーバーフローで cutoff が未来側に回り全削除しうる |
| P3S-8 | 低 | `e2e/ci-e2e.sh:49-58,72-83` | Node/Chrome バージョンのパース失敗時に下限チェックが丸ごとスキップ（fail-open） |

### p3-db（並行・DB）完了

| ID | 重大度 | 根拠 | 概要 |
| --- | --- | --- | --- |
| P3D-1 | 中 | `migrations/006,008,009`, `lib.rs:963-991` | purge の WHERE 列（expires_at/revoked_at）にインデックス無し。300秒ごとの全表スキャン DELETE が書き込みロックを占有 |
| P3D-2 | 中 | `lib.rs:950-957,1037-1041,1812-1900` | `finalize_due_reports` が1件の失敗でループ全体を停止。先頭が失敗し続けると後続が無期限に未確定（Reported 公開停止が永続） |
| P3D-3 | 中 | `migration.rs:205-219,262-269,283-313` | version を `split('_').next()` で抽出し重複番号を検証しない。`003_a.sql`/`003_b.sql` で checksum 不一致起動不能 or 黙ってスキップ |
| P3D-4 | 中 | `migration.rs:23-52` | cwd の `./migrations` が `$CARGO_MANIFEST_DIR` より優先され、明示指定が実質効かない。古い SQL が適用されうる |
| P3D-5 | 低 | `restore_db.rs:144-150` | safety copy 名が秒精度で、同一秒の `--force` 2回実行で上書き |
| P3D-6 | 低 | `migration.rs:283-313` | `verify_migrations` が未適用ファイルを無視（起動フローでは run が先のため実害限定的） |
| P3D-7 | 低 | `backup_db.rs:116-155` | 検証が「テーブル数>0」と「_migrations>0」のみで、必須テーブル欠落を見逃す |

### p3-client（フロントエンド）完了

| ID | 重大度 | 根拠 | 概要 |
| --- | --- | --- | --- |
| P3C-1 | 中 | `client/src/lib.rs:600-605,645-647,670-675,790-792` | Ledger/Moderation が API 失敗を空状態として描画し「記録なし」と誤表示（R1-11 は別箇所） |
| P3C-2 | 中 | `client/src/lib.rs:710-732` | 投票が 403 等で拒否されても UI が無音（`res` が Ok かつ r.ok() の時だけ再取得） |
| P3C-3 | 低〜中 | `client/src/lib.rs:663-676,703,729` | fetch_reports に世代/abort が無く、古いレスポンスが最新状態を上書きしうる |
| P3C-4 | 低 | `client/src/lib.rs:353-361,399` | チェックサム一致時点で空キャンバスを表示し、JXL デコード後にちらつく |
| P3C-5 | 低 | `client/src/lib.rs:543-552` | アップロードのネットワークエラー時に status が「Generating...」のまま残る |
| P3C-6 | 低 | `client/src/lib.rs:371-378,426-453` | 監査ログ取得失敗が空パネルとして表示され VERIFIED と併存 |
| P3C-7 | 低 | `client/src/lib.rs:483-496,575` | ファイル選択キャンセル時に古い File が signal に残り誤送信 |
| P3C-8 | 低(要確認) | `client/src/jxl.rs:102-126` | buf 長と channels の整合検証が無く、想定外値で単色画像が VERIFIED 表示（jxl_oxide の実際の挙動は未検証） |

親 Runtime Proof: P3S-3 は `done < <(find...|sort -zr)` で終了コード非伝播。**確定**。P3S-1 は `source "$env_file"` で所有権/モード検査なし。**確定**。P3D-3 は `filename.split('_').next()` で重複番号検証なし。**確定**。P3C-2 は `if let Ok(r) = res && r.ok()` のみで else なし。**確定**。

総評: バックアップ系は「意図した保護が効いていない」箇所（source/umask/終了コード）が共通課題。失敗時の部分成果物が後続へ混入する経路は一時生成＋atomic 置換で一括対策可能。クライアントは「非同期失敗を空状態として描画」する経路に弱点が集中。

### p3-rust（Rustコード正確性）完了

| ID | 重大度 | 根拠 | 概要 |
| --- | --- | --- | --- |
| P3R-1 | 中 | `restore_db.rs:145-149` | **P3D-5 と重複**（safety copy 秒精度） |
| P3R-2 | 中 | `backup_db.rs:112-153` | VACUUM INTO 成功後の検証失敗時に出力を削除せず、不正スナップショットが残り次回実行を「already exists」で拒否 |
| P3R-3 | 中 | `verify_audit_export.rs:62` | `verify_audit_snapshot()` のみで `snapshot.verify_chain()` を呼ばず、連鎖/Merkle 不正でも `OK` と表示（署名対象に root を含むため設計解釈の余地あり） |
| P3R-4 | 中 | `restore_db.rs:165-170` | rename 失敗時の safety copy 復元が `let _ = fs::copy(...)` で結果を握りつぶし、target 欠落/破損のまま exit 1（既知 O6 とは別経路） |
| P3R-5 | 低〜中 | `common/src/age.rs:248-253` | 2/29 生まれの非閏年で 2/28 に age 加算されず 1日遅延。法律上の扱いの明文化・統一が必要（安全側意図の可能性） |
| P3R-6 | 低 | `migration.rs:197,256` | `fs::read_dir` のエントリを `filter_map(|e| e.ok())` で握りつぶし、読み取り不能なマイグレーションをサイレントスキップ |

親 Runtime Proof: P3R-2 は `tables==0`/`migrations==0` で `return Err` するが出力削除なし。**確定**。P3R-3 は `verify_audit_snapshot` のみ呼び出し。**確定**。P3R-4 は `let _ = std::fs::copy(&copy, &target)`。**確定**。P3R-5 は `(today_month, today_day) < (birth_month, birth_day)` で 2/28<2/29。**確定**（意図確認要）。未レビュー: `verify_backup.rs`（エージェントが時間切れで明示）。

### パス3 まとめ

- 起動4体・完了4体、重複1件（P3R-1=P3D-5）を吸収。新規候補: P3S-1〜8, P3D-1〜7, P3C-1〜8, P3R-2〜6（計29件）。
- 6回目の統合へ引き継ぐ。
