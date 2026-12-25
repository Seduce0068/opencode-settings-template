//! DSH の再起動・停止・起動・状態確認を 1 コマンドで行う。
//!
//! `.desktop` から呼ばれるため、通知（notify-send）と終了コードを返す。
//! std のみ。外部クレートなし。

use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const UNIT: &str = "dsh-web-agentrouter.service";
const PUBLIC_URL: &str = "https://app.example.invalid/";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("status");

    let ok = match cmd {
        "restart" => restart(),
        "stop" => stop(),
        "start" => start(),
        "status" => status(),
        "open" => open(),
        "logs" => logs(),
        _ => {
            eprintln!("usage: dsh-ctl <restart|stop|start|status|open|logs>");
            std::process::exit(2);
        }
    };

    std::process::exit(if ok { 0 } else { 1 });
}

/// 再起動し、HTTP が応答するまで待つ。
///
/// ターン中に走ると実行中のターンが切れる点に注意。余裕を持たせるため
/// systemd 側の TimeoutStopSec=300 に任せ、こちらは 90 秒まで待つ。
fn restart() -> bool {
    notify("DSH", "再起動しています…");
    if !systemctl(&["restart", UNIT]) {
        notify("DSH", "再起動コマンドが失敗しました");
        return false;
    }
    if wait_ready(Duration::from_secs(120)) {
        notify("DSH", "再起動が完了しました");
        true
    } else {
        notify("DSH", "再起動したが HTTP が応答しません");
        false
    }
}

fn stop() -> bool {
    let ok = systemctl(&["stop", UNIT]);
    notify(
        "DSH",
        if ok {
            "停止しました"
        } else {
            "停止に失敗しました"
        },
    );
    ok
}

fn start() -> bool {
    let ok = systemctl(&["start", UNIT]);
    if ok && wait_ready(Duration::from_secs(120)) {
        notify("DSH", "起動しました");
        true
    } else {
        notify(
            "DSH",
            if ok {
                "起動したが HTTP が応答しません"
            } else {
                "起動に失敗しました"
            },
        );
        false
    }
}

fn status() -> bool {
    let active = systemctl(&["is-active", "--quiet", UNIT]);
    let since = systemctl_output(&["show", "-p", "ActiveEnterTimestamp", "--value", UNIT]);
    let state = if active { "running" } else { "stopped" };
    let msg = format!("{state}\n{since}");
    notify("DSH 状態", &msg);
    active
}

fn open() -> bool {
    Command::new("xdg-open")
        .arg(PUBLIC_URL)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn logs() -> bool {
    let ok = Command::new("x-terminal-emulator")
        .args(["-e", "journalctl", "--user", "-u", UNIT, "-f", "-n", "100"])
        .spawn()
        .is_ok();
    if !ok {
        notify("DSH", "端末を開けませんでした");
    }
    ok
}

fn systemctl(args: &[&str]) -> bool {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn systemctl_output(args: &[&str]) -> String {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "不明".into())
}

/// ローカルの 3081 番が 200/302 を返すまで待つ。
fn wait_ready(timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if local_http_ok() {
            // 起動直後は Caddy 側のトークン同期が遅れるので少し待つ
            thread::sleep(Duration::from_secs(2));
            return true;
        }
        thread::sleep(Duration::from_secs(3));
    }
    false
}

fn local_http_ok() -> bool {
    // std には HTTP クライアントがないため curl を使う。無ければ ss で待受だけ見る。
    if let Ok(out) = Command::new("curl")
        .args([
            "-s",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "--max-time",
            "5",
            "http://127.0.0.1:3081/",
        ])
        .output()
    {
        let code = String::from_utf8_lossy(&out.stdout);
        return matches!(code.trim(), "200" | "302" | "303" | "401");
    }
    Command::new("ss")
        .args(["-ltn", "sport = :3081"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(":3081"))
        .unwrap_or(false)
}

fn notify(title: &str, body: &str) {
    let _ = Command::new("notify-send")
        .args(["-a", "dsh-ctl", "-i", "utilities-terminal", title, body])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
