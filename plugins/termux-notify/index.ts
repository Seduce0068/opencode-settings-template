/**
 * termux-notify: OpenCode イベントを Termux (スマホ) 通知へ転送するサーバプラグイン
 *
 * V2 の Plugin API でサーバイベントを購読し、既存の notify.rs
 * (rust-script キャッシュ済み・約 0.2 秒) を呼び出して通知する。
 * グローバル設定ディレクトリ配下 (plugins/) に置くため、全プロジェクトで
 * 自動的に有効になる (opencode.jsonc への登録は不要)。
 *
 * イベント対応 (NOTIFICATIONS テーブル):
 *   session.execution.succeeded -> complete (タスク完了)
 *   session.execution.failed    -> error    (エラー発生)
 *   permission.asked            -> wait     (入力待ち: 許可要求)
 *   form.created                -> wait     (入力待ち: 質問)
 *   タスク開始 (session.execution.started) の通知は行わない。
 *
 * 通知タイミング (バックグラウンド作業):
 *   タスク開始時には通知しない。完了通知のみを送る。
 *   バックグラウンドシェル (shell.created から shell.exited まで) や
 *   子セッション (subagent) が実行中の間は "タスク完了" を通知しない。
 *   バックグラウンド作業がすべて終わると合成入力 (synthetic) でセッションが
 *   再開 (wake) される。最後の作業終了後 10 秒間新しい作業がなければ通知する。
 *   追跡はマーカーファイルで行い、対応するイベントは次のとおり:
 *     shell.created             -> jobs/<sessionID>__shell__<shellID> 作成
 *     shell.exited              -> 同マーカー削除
 *     session.created           -> jobs/<parentID>__child__<childID> 作成
 *     session.execution.started -> 子セッション実行開始でも作成 (冪等)
 *     session.execution.{succeeded,failed,interrupted}
 *                               -> 子セッションのマーカー削除
 *     session.deleted           -> 当該セッションのマーカー削除
 *   マーカーは TTL (12 時間) を過ぎると自動削除する。
 *
 * フィルタ:
 *   execution.* は root セッションのみ通知する (サブエージェントの
 *   開始/完了はノイズになるため除外)。permission.asked / form.created は
 *   全セッションを対象にする (放置するとタスクが停止するため)。
 *   セッション情報の取得に失敗した場合は通知側へ倒す (fail-open)。
 *
 * 重複排除 (claim):
 *   V2 のイベントストリームはサーバ全体へ配信され、プラグインは
 *   ロケーション (プロジェクト) ごとにロードされる。そのため同一イベントが
 *   複数インスタンスへ届き、単純に通知するとロケーション数だけ重複する。
 *   イベント ID ごとに claim ファイルを O_EXCL (open "wx") で作成し、
 *   作成できた 1 インスタンスだけが通知する。
 *   claim は ~/.local/share/opencode/termux-notify-claims/ に置き、
 *   TTL (1 時間) を過ぎたファイルは順次削除する。
 *   ファイルシステム異常時は fail-open (重複を許容し通知を継続) とする。
 *
 * 設定変更:
 *   NOTIFICATIONS に定義を追加/削除する。定義のないイベントは無視される。
 *
 * タイトル:
 *   セッションタイトルは既定で通知本文へ含めない。含めるのは
 *   OPENCODE_NOTIFY_INCLUDE_TITLE=1 を設定した場合だけ (opt-in)。
 *   DEBUG ログには設定に関係なくタイトル・本文を出力しない。
 *
 * ログ:
 *   失敗時は ~/.local/share/opencode/termux-notify.log へ追記する。
 *   通知失敗はセッション処理へ影響させない (fire-and-forget)。
 *   OPENCODE_NOTIFY_DEBUG=1 で検証ログ (claim/skip/sent) を同ログへ出力する。
 *
 * 依存:
 *   rust-script (PATH 上), ~/.config/opencode/notify.rs, termux-api
 */

import { Plugin } from "@opencode/plugin"
import { spawn } from "node:child_process"
import {
  appendFileSync,
  closeSync,
  mkdirSync,
  openSync,
  readdirSync,
  statSync,
  unlinkSync,
} from "node:fs"
import { homedir } from "node:os"
import { join } from "node:path"

const NOTIFY_SCRIPT = join(homedir(), ".config/opencode/notify.rs")
const LOG = join(homedir(), ".local/share/opencode/termux-notify.log")
const CLAIM_DIR = join(homedir(), ".local/share/opencode/termux-notify-claims")
const CLAIM_TTL_MS = 60 * 60 * 1000
const JOB_DIR = join(homedir(), ".local/share/opencode/termux-notify-jobs")
const JOB_TTL_MS = 12 * 60 * 60 * 1000
const BG_QUIET_MS = 10 * 1000
const DEBUG = process.env.OPENCODE_NOTIFY_DEBUG === "1"
/** セッションタイトルを通知本文へ含める opt-in スイッチ (既定は含めない)。 */
const INCLUDE_TITLE = process.env.OPENCODE_NOTIFY_INCLUDE_TITLE === "1"

interface PendingCompletion {
  eventID: string
  title?: string
  timer?: ReturnType<typeof setTimeout>
}

const pendingCompletions = new Map<string, PendingCompletion>()
const backgroundActivity = new Set<string>()

type NotifyType = "start" | "complete" | "error" | "wait"

/**
 * 通知本文を組み立てる。既定では固定文言のみを返し、
 * OPENCODE_NOTIFY_INCLUDE_TITLE=1 のときだけタイトルを後置する。
 */
function withTitle(base: string, title?: string): string {
  return INCLUDE_TITLE && title ? `${base}: ${title}` : base
}

const NOTIFICATIONS: Record<string, { type: NotifyType; message: string }> = {
  "session.execution.succeeded": { type: "complete", message: "タスク完了" },
  "session.execution.failed": { type: "error", message: "エラー発生" },
  "permission.asked": { type: "wait", message: "入力待ち (許可要求)" },
  "form.created": { type: "wait", message: "入力待ち (質問)" },
}

/** execution.* は root セッションのみ通知する対象イベント。 */
const ROOT_ONLY = new Set([
  "session.execution.succeeded",
  "session.execution.failed",
])

interface OpenCodeEvent {
  id?: string
  created?: number
  type?: string
  data?: {
    sessionID?: string
    parentID?: string
    id?: string
    info?: {
      id?: string
      metadata?: { sessionID?: string }
    }
  }
}

interface SessionInfoLike {
  title?: string
  parentID?: string | null
}

interface PluginContextLike {
  event: {
    subscribe(options?: { signal?: AbortSignal }): AsyncIterable<OpenCodeEvent>
  }
  session: {
    get(input: { sessionID: string }): Promise<SessionInfoLike>
  }
}

function log(line: string): void {
  try {
    appendFileSync(LOG, `${new Date().toISOString()} ${line}\n`)
  } catch {
    // 診断ログの失敗は無視する。
  }
}

/**
 * イベント ID ごとに claim ファイルを O_EXCL で作成する。
 * 作成できたインスタンスだけが true を受け取り、グローバルで 1 回の通知になる。
 * claim ディレクトリの障害時は fail-open (重複を許容) で true を返す。
 */
function sanitizeSegment(raw: string): string {
  const cleaned = raw.replace(/[^A-Za-z0-9_-]/g, "_")
  return cleaned.length > 0 ? cleaned : "unknown"
}

function claim(eventID: string): boolean {
  const name = sanitizeSegment(eventID)
  try {
    mkdirSync(CLAIM_DIR, { recursive: true, mode: 0o700 })
    try {
      closeSync(openSync(join(CLAIM_DIR, name), "wx", 0o600))
    } catch (error) {
      if ((error as { code?: string }).code === "EEXIST") {
        if (DEBUG) {
          log(`skip duplicate id=${name}`)
        }
        return false
      }
      throw error
    }
    if (DEBUG) {
      log(`claim id=${name}`)
    }
    sweepClaims()
    return true
  } catch (error) {
    log(`ERROR claim id=${name}: ${String(error)}`)
    return true
  }
}

/** TTL を過ぎた claim ファイルを削除する (ベストエフォート)。 */
function sweepClaims(): void {
  try {
    const now = Date.now()
    for (const name of readdirSync(CLAIM_DIR)) {
      try {
        const path = join(CLAIM_DIR, name)
        if (now - statSync(path).mtimeMs > CLAIM_TTL_MS) {
          unlinkSync(path)
        }
      } catch {
        // 個別の失敗は無視する。
      }
    }
  } catch {
    // sweep の失敗は無視する。
  }
}

/** TTL を過ぎたファイルをディレクトリから削除する (ベストエフォート)。 */
function sweepDir(dir: string, ttlMs: number): void {
  try {
    const now = Date.now()
    for (const name of readdirSync(dir)) {
      try {
        const path = join(dir, name)
        if (now - statSync(path).mtimeMs > ttlMs) {
          unlinkSync(path)
        }
      } catch {
        // 個別の失敗は無視する。
      }
    }
  } catch {
    // ディレクトリ未作成などの失敗は無視する。
  }
}

/** バックグラウンド作業マーカーを登録する (冪等)。 */
function addJob(sessionID: string, kind: "shell" | "child", jobID: string): void {
  const safeSession = sanitizeSegment(sessionID)
  const name = `${safeSession}__${kind}__${sanitizeSegment(jobID)}`
  try {
    mkdirSync(JOB_DIR, { recursive: true, mode: 0o700 })
    closeSync(openSync(join(JOB_DIR, name), "w", 0o600))
    if (safeSession) {
      backgroundActivity.add(safeSession)
      cancelCompletionTimer(safeSession)
    }
    if (DEBUG) {
      log(`bg-add ${name}`)
    }
    sweepDir(JOB_DIR, JOB_TTL_MS)
  } catch (error) {
    log(`ERROR bg-add ${name}: ${String(error)}`)
  }
}

/** サフィックスに一致する作業マーカーを削除する (冪等)。 */
function removeJobs(kind: "shell" | "child", jobID: string): void {
  const suffix = `__${kind}__${sanitizeSegment(jobID)}`
  try {
    const affectedSessions = new Set<string>()
    for (const name of readdirSync(JOB_DIR)) {
      if (name.endsWith(suffix)) {
        try {
          unlinkSync(join(JOB_DIR, name))
          const separator = name.indexOf("__")
          if (separator > 0) {
            affectedSessions.add(name.slice(0, separator))
          }
        } catch {
          // 個別の失敗は無視する。
        }
      }
    }
    if (DEBUG) {
      log(`bg-remove ${suffix}`)
    }
    for (const sessionID of affectedSessions) {
      scheduleCompletion(sessionID)
    }
  } catch {
    // ディレクトリ未作成などの失敗は無視する。
  }
}

/** セッションに未完了のバックグラウンド作業があるか (判定不能時は false)。 */
function hasPending(sessionID: string): boolean {
  try {
    const prefix = `${sanitizeSegment(sessionID)}__`
    for (const name of readdirSync(JOB_DIR)) {
      if (name.startsWith(prefix)) {
        return true
      }
    }
  } catch {
    // 判定不能時は pending なしに倒す (fail-open: 通知する)。
  }
  return false
}

/** 保留中の完了タイマーを取り消す。作業開始時に呼び出す。 */
function cancelCompletionTimer(sessionID: string): void {
  const pending = pendingCompletions.get(sessionID)
  if (pending?.timer) {
    clearTimeout(pending.timer)
    pending.timer = undefined
    if (DEBUG) {
      log(`bg-quiet-reset session=${sessionID}`)
    }
  }
}

/** バックグラウンド作業がなく、静穏時間が経過した後に完了通知を送る。 */
function scheduleCompletion(sessionID: string): void {
  const pending = pendingCompletions.get(sessionID)
  if (!pending) {
    return
  }
  cancelCompletionTimer(sessionID)
  if (hasPending(sessionID)) {
    return
  }

  pending.timer = setTimeout(() => {
    pending.timer = undefined
    if (pendingCompletions.get(sessionID) !== pending) {
      return
    }
    if (hasPending(sessionID)) {
      return
    }
    if (claim(pending.eventID)) {
      notify("complete", withTitle("タスク完了", pending.title))
    }
    pendingCompletions.delete(sessionID)
    backgroundActivity.delete(sessionID)
  }, BG_QUIET_MS)
  pending.timer.unref()
  if (DEBUG) {
    log(`bg-quiet-start session=${sessionID} ms=${BG_QUIET_MS}`)
  }
}

/** notify.rs を fire-and-forget で起動する。失敗しても例外を外へ出さない。 */
function notify(type: NotifyType, message: string): void {
  if (DEBUG) {
    // タイトル・本文は残さず、種別と文字数だけを記録する。
    log(`sent type=${type} chars=${message.length}`)
  }

  try {
    const child = spawn("rust-script", [NOTIFY_SCRIPT, type, message], {
      detached: true,
      stdio: "ignore",
    })
    child.on("error", (error) => {
      log(`ERROR type=${type} spawn: ${String(error)}`)
    })
    child.on("exit", (code) => {
      if (code !== 0) {
        log(`ERROR type=${type} exit=${String(code)}`)
      } else if (DEBUG) {
        log(`exit type=${type} code=0`)
      }
    })
    child.unref()
  } catch (error) {
    log(`ERROR type=${type} spawn: ${String(error)}`)
  }
}

async function handle(ctx: PluginContextLike, event: OpenCodeEvent): Promise<void> {
  const type = event.type
  if (!type) {
    return
  }
  const data = event.data
  const sessionID = data?.sessionID

  // --- バックグラウンド作業マーカーの維持 (通知対象外イベントも使う) ---

  if (type === "shell.created") {
    const info = data?.info
    if (info?.id && info.metadata?.sessionID) {
      addJob(info.metadata.sessionID, "shell", info.id)
    }
    return
  }

  if (type === "shell.exited") {
    if (typeof data?.id === "string" && data.id.length > 0) {
      removeJobs("shell", data.id)
    }
    return
  }

  if (type === "session.created") {
    if (sessionID && typeof data?.parentID === "string") {
      addJob(data.parentID, "child", sessionID)
    }
    return
  }

  if (type === "session.deleted") {
    if (sessionID) {
      removeJobs("child", sessionID)
    }
    return
  }

  // --- 通知判定 ---

  const mapping = NOTIFICATIONS[type]
  const isExecution = type.startsWith("session.execution.")
  if (!mapping && !isExecution) {
    return
  }

  let session: SessionInfoLike | undefined
  if (sessionID) {
    try {
      session = await ctx.session.get({ sessionID })
    } catch {
      // fail-open: 情報が取れなくても通知は送る。
    }
  }

  // 子セッション (subagent) 実行のマーカー維持 (terminal は interrupted も含む)。
  if (isExecution && sessionID) {
    if (type === "session.execution.started") {
      cancelCompletionTimer(sanitizeSegment(sessionID))
    }
    const parentID = session?.parentID
    if (typeof parentID === "string" && parentID.length > 0) {
      if (type === "session.execution.started") {
        addJob(parentID, "child", sessionID)
      } else {
        removeJobs("child", sessionID)
      }
    }
  }

  if (!mapping) {
    return
  }

  if (ROOT_ONLY.has(type) && session?.parentID) {
    return
  }

  const title =
    INCLUDE_TITLE && typeof session?.title === "string" ? session.title : undefined
  const claimKey =
    typeof event.id === "string" && event.id.length > 0
      ? event.id
      : `${type}:${sessionID ?? "unknown"}:${String(event.created ?? "unknown")}`
  const safeSessionID = sessionID ? sanitizeSegment(sessionID) : undefined
  if (type === "session.execution.succeeded" && safeSessionID && backgroundActivity.has(safeSessionID)) {
    const pending = pendingCompletions.get(safeSessionID)
    if (pending?.timer) {
      clearTimeout(pending.timer)
    }
    pendingCompletions.set(safeSessionID, { eventID: claimKey, title })
    scheduleCompletion(safeSessionID)
    return
  }

  if (!claim(claimKey)) {
    return
  }

  notify(mapping.type, withTitle(mapping.message, title))
}

export default Plugin.define({
  id: "termux-notify",
  async setup(ctx) {
    const controller = new AbortController()

    void (async () => {
      try {
        for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
          void handle(ctx as PluginContextLike, event as OpenCodeEvent).catch((error) => {
            log(`ERROR handle: ${String(error)}`)
          })
        }
      } catch (error) {
        if (!controller.signal.aborted) {
          log(`ERROR subscribe: ${String(error)}`)
        }
      }
    })()

    return () => controller.abort()
  },
})
