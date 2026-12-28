//! 轻量匿名统计：首帧后按 UTC 日后台上报基础环境，静默容错、绝不阻塞主流程。
//! 成功按天休眠至下个 UTC 零点加抖动；临时失败补试 2 次（5m/30m）后当日熔断，4xx 立即熔断。

#![allow(clippy::disallowed_methods, reason = "遥测状态文件与安装方式检测")]

use std::collections::hash_map::RandomState;
use std::fmt::Write as _;
use std::hash::BuildHasher;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use winc_config::Json;

const BACKOFFS: [i64; 2] = [300, 1800];
const JITTER_MAX: u64 = 900;
const WALL_POLL: Duration = Duration::from_secs(600);

static STARTED: OnceLock<Instant> = OnceLock::new();
static CTX: OnceLock<Ctx> = OnceLock::new();
static INIT: AtomicBool = AtomicBool::new(false);
static WORKER: AtomicBool = AtomicBool::new(false);
static FILE_LOCK: Mutex<()> = Mutex::new(());
static GATE: LazyLock<(Mutex<(bool, u64)>, Condvar)> =
    LazyLock::new(|| (Mutex::new((false, 0)), Condvar::new()));

#[derive(Clone)]
struct Ctx {
    file: PathBuf,
    url: String,
    proto: &'static str,
    version: &'static str,
    channel: &'static str,
    cold_start: &'static str,
}

enum Outcome {
    Ok,
    Retry,
    Reject,
}

pub(crate) fn note_process_start() {
    let _ = STARTED.set(Instant::now());
}

pub(crate) fn start(config_enabled: Option<bool>, state_path: Option<&Path>) {
    if cfg!(test) || INIT.swap(true, Ordering::AcqRel) {
        return;
    }
    let (Some(file), Some((url, proto)), Some((version, channel))) = (
        state_path.and_then(winc_config::telemetry_path),
        resolve_endpoint(),
        parse_version(winc_version::VERSION),
    ) else {
        return;
    };
    if arch().is_none() {
        return;
    }
    let cold_start = match STARTED.get().map_or(0, |t| t.elapsed().as_millis()) {
        0..100 => "<100ms",
        100..250 => "100-250ms",
        250..500 => "250-500ms",
        _ => ">=500ms",
    };
    let _ = CTX.set(Ctx {
        file,
        url,
        proto,
        version,
        channel,
        cold_start,
    });
    set_enabled(config_enabled != Some(false));
}

pub(crate) fn set_enabled(enabled: bool) {
    let effective = enabled && env_allows();
    {
        let mut g = GATE.0.lock().unwrap_or_else(|e| e.into_inner());
        *g = (effective, g.1.wrapping_add(1));
        GATE.1.notify_all();
    }
    if effective
        && !cfg!(test)
        && let Some(ctx) = CTX.get().cloned()
        && !WORKER.swap(true, Ordering::AcqRel)
        && std::thread::Builder::new()
            .name("winc-telemetry".into())
            .spawn(move || run_worker(ctx))
            .is_err()
    {
        WORKER.store(false, Ordering::Release);
    }
}

fn run_worker(ctx: Ctx) {
    let fallback_jitter = RandomState::new().hash_one(std::process::id()) % JITTER_MAX;
    let (mut day, mut fails, mut done, mut next_due) = (String::new(), 0u8, false, None::<i64>);
    loop {
        let epoch = {
            let mut g = GATE.0.lock().unwrap_or_else(|e| e.into_inner());
            while !g.0 {
                g = GATE.1.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            g.1
        };
        let now = now_unix();
        let today = utc_day(now);
        if day != today {
            (day, fails, done, next_due) = (today.clone(), 0, false, None);
        }
        let (saved_id, saved_day) = {
            let _l = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            load_state(&ctx.file)
        };
        let jitter = jitter_for(saved_id.as_deref(), fallback_jitter);
        if saved_day.as_deref() == Some(today.as_str()) || done {
            done = true;
            let target = next_due
                .filter(|&t| t > now)
                .unwrap_or_else(|| next_midnight(now) + jitter);
            next_due = Some(target);
            let _ = wait_until(target, epoch);
            continue;
        }
        let wait_at = next_due.take().filter(|&t| t > now).unwrap_or(now + 5);
        if !wait_until(wait_at, epoch) || !gate_ok(epoch) || !env_allows() {
            next_due = None;
            continue;
        }
        let send_now = now_unix();
        let send_day = utc_day(send_now);
        if day != send_day {
            (day, fails, done) = (send_day.clone(), 0, false);
        }
        let Some(id) = prepare_id(&ctx.file, &send_day, epoch) else {
            next_due = Some(next_midnight(send_now) + jitter);
            continue;
        };
        let outcome = send_json(&ctx, &build_payload(&ctx, &id));
        let after = now_unix();
        let after_day = utc_day(after);
        if day != after_day {
            (day, fails, done) = (after_day.clone(), 0, false);
        }
        let next_day = next_midnight(after) + jitter_for(Some(&id), fallback_jitter);
        next_due = Some(match outcome {
            Outcome::Ok => {
                let _l = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let _ = save_state(&ctx.file, &id, Some(&after_day));
                done = true;
                next_day
            }
            Outcome::Reject => {
                done = true;
                next_day
            }
            Outcome::Retry => {
                let backoff = BACKOFFS.get(usize::from(fails)).copied();
                fails = fails.saturating_add(1);
                backoff.map_or_else(
                    || {
                        done = true;
                        next_day
                    },
                    |s| after.saturating_add(s).min(next_day),
                )
            }
        });
    }
}

fn build_payload(ctx: &Ctx, id: &str) -> Vec<u8> {
    let raw = winc_i18n::active_tag();
    let tag = raw
        .trim()
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .replace('_', "-");
    let parts: Vec<&str> = tag.split('-').collect();
    let alpha = |s: &str| s.bytes().all(|b| b.is_ascii_alphabetic());
    let locale = if (2..=3).contains(&parts[0].len()) && alpha(parts[0]) {
        let (mut out, mut i) = (parts[0].to_owned(), 1);
        if parts.get(i).is_some_and(|p| p.len() == 4 && alpha(p)) {
            let _ = write!(out, "-{}", parts[i]);
            i += 1;
        }
        if let Some(&p) = parts.get(i)
            && ((p.len() == 2 && alpha(p))
                || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit())))
        {
            let _ = write!(out, "-{p}");
        }
        if out.len() <= 16 { out } else { "other".into() }
    } else {
        "other".into()
    };
    Json::object([
        ("schemaVersion", Json::Number(1.0)),
        ("installId", Json::String(id.into())),
        ("appVersion", Json::String(ctx.version.into())),
        ("channel", Json::String(ctx.channel.into())),
        ("os", Json::String(winc_i18n::PLATFORM.into())),
        ("arch", Json::String(arch().unwrap_or("").into())),
        ("installKind", Json::String(install_kind().into())),
        ("locale", Json::String(locale)),
        ("coldStart", Json::String(ctx.cold_start.into())),
    ])
    .compact()
    .into_bytes()
}

fn gate_ok(epoch: u64) -> bool {
    let g = GATE.0.lock().unwrap_or_else(|e| e.into_inner());
    g.0 && g.1 == epoch
}

fn wait_until(target: i64, epoch: u64) -> bool {
    let mut g = GATE.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if !g.0 || g.1 != epoch {
            return false;
        }
        let rem = target.saturating_sub(now_unix());
        if rem <= 0 {
            return true;
        }
        let step = Duration::from_secs(u64::try_from(rem).unwrap_or(0)).min(WALL_POLL);
        g = GATE
            .1
            .wait_timeout(g, step)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

fn jitter_for(id: Option<&str>, fallback: u64) -> i64 {
    let n = id.map_or(fallback, |s| {
        u64::from_le_bytes(
            Sha256::digest(s.as_bytes())[..8]
                .try_into()
                .unwrap_or([0; 8]),
        )
    });
    i64::try_from(n % JITTER_MAX).unwrap_or(0)
}

fn env_allows() -> bool {
    let off = |k: &str, vals: &[&str]| {
        std::env::var(k)
            .ok()
            .is_some_and(|v| vals.contains(&v.trim().to_ascii_lowercase().as_str()))
    };
    !off("DO_NOT_TRACK", &["1", "true"]) && !off("WINC_TELEMETRY", &["0", "false", "off", "no"])
}

fn resolve_endpoint() -> Option<(String, &'static str)> {
    let rt = std::env::var("WINC_TELEMETRY_ENDPOINT").ok();
    let url = rt.as_deref().or(option_env!("WINC_TELEMETRY_ENDPOINT"))?;
    crate::web::resolve_endpoint(url)
}

fn send_json(ctx: &Ctx, body: &[u8]) -> Outcome {
    let mut cmd = crate::web::curl();
    if ctx.proto == "=http" {
        cmd.args(["--noproxy", "127.0.0.1,localhost,::1"]);
    }
    const FLAGS: &[&str] = &[
        "-s",
        "-m",
        "5",
        "--connect-timeout",
        "3",
        "--max-redirs",
        "0",
        "-X",
        "POST",
        "--data-binary",
        "@-",
        "-w",
        "%{http_code}",
    ];
    let Ok(mut child) = cmd
        .args(FLAGS)
        .args(["--proto", ctx.proto, "-H", "Content-Type: application/json"])
        .args(["-A", &format!("Winc/{}", ctx.version)])
        .args([
            "-o",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
            "--",
            &ctx.url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Outcome::Retry;
    };
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(body).is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Outcome::Retry;
    }
    let Ok(out) = child.wait_with_output() else {
        return Outcome::Retry;
    };
    match std::str::from_utf8(&out.stdout)
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
    {
        Some(200..=299) if out.status.success() => Outcome::Ok,
        Some(429) => Outcome::Retry,
        Some(400..=499) => Outcome::Reject,
        _ => Outcome::Retry,
    }
}

fn prepare_id(path: &Path, today: &str, epoch: u64) -> Option<String> {
    let _l = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !gate_ok(epoch) {
        return None;
    }
    let (id, day) = load_state(path);
    if day.as_deref() == Some(today) {
        return None;
    }
    if let Some(id) = id {
        return Some(id);
    }
    let id = uuid_v4();
    let _ = save_state(path, &id, None);
    Some(id)
}

fn load_state(path: &Path) -> (Option<String>, Option<String>) {
    let Some(json) = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| Json::parse(&s))
    else {
        return (None, None);
    };
    let id = json
        .get("installId")
        .and_then(Json::as_str)
        .filter(|s| {
            let b = s.as_bytes();
            b.len() == 36
                && b[14] == b'4'
                && matches!(b[19], b'8' | b'9' | b'a' | b'b')
                && b.iter().enumerate().all(|(i, &c)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        c == b'-'
                    } else {
                        c.is_ascii_digit() || matches!(c, b'a'..=b'f')
                    }
                })
        })
        .map(str::to_owned);
    let day = json
        .get("lastSentDay")
        .and_then(Json::as_str)
        .filter(|s| {
            let b = s.as_bytes();
            b.len() == 10
                && b.iter().enumerate().all(|(i, &c)| {
                    if matches!(i, 4 | 7) {
                        c == b'-'
                    } else {
                        c.is_ascii_digit()
                    }
                })
        })
        .map(str::to_owned);
    (id, day)
}

fn save_state(path: &Path, id: &str, day: Option<&str>) -> std::io::Result<()> {
    let mut fields = vec![("installId", Json::String(id.into()))];
    if let Some(d) = day {
        fields.push(("lastSentDay", Json::String(d.into())));
    }
    winc_config::files::write_private(path, format!("{}\n", Json::object(fields).compact()))
}

fn parse_version(raw: &'static str) -> Option<(&'static str, &'static str)> {
    let v = raw.trim();
    if v.is_empty() || v.len() > 64 || v.starts_with("0.0.") || v.contains('+') {
        return None;
    }
    let ch = match v.split_once('-').map(|(_, p)| p) {
        None => "stable",
        Some(p) if p.starts_with("nightly.") => "nightly",
        Some(p) if ["alpha.", "beta.", "rc."].iter().any(|t| p.starts_with(t)) => "beta",
        Some(_) => return None,
    };
    Some((v, ch))
}

const fn arch() -> Option<&'static str> {
    if cfg!(target_arch = "aarch64") {
        Some("arm64")
    } else if cfg!(target_arch = "x86_64") {
        Some("x86_64")
    } else {
        None
    }
}

fn install_kind() -> &'static str {
    let exe = std::env::current_exe().ok();
    #[cfg(target_os = "macos")]
    {
        let dmg = exe.as_deref().and_then(Path::parent).is_some_and(|d| {
            d.ends_with("Contents/MacOS")
                && d.ancestors().nth(2).and_then(Path::extension) == Some("app".as_ref())
        });
        if dmg { "dmg" } else { "other" }
    }
    #[cfg(target_os = "linux")]
    {
        if crate::shell_command::current_appimage().is_some() {
            return "appimage";
        }
        if crate::updates::from_pacman() {
            return "arch";
        }
        if exe.as_deref() != Some(Path::new("/usr/bin/winc")) {
            return "other";
        }
        if std::fs::read_dir("/var/lib/dpkg/info").is_ok_and(|rd| {
            rd.flatten().any(|e| {
                let name = e.file_name();
                let s = name.to_string_lossy();
                s == "winc.list" || (s.starts_with("winc:") && s.ends_with(".list"))
            })
        }) || Path::new("/usr/share/doc/winc/NOTICE").is_file()
        {
            return "deb";
        }
        if Path::new("/usr/share/licenses/winc/NOTICE").is_file() {
            "rpm"
        } else {
            "other"
        }
    }
    #[cfg(target_os = "windows")]
    {
        let Some(exe) = exe.as_deref() else {
            return "other";
        };
        if exe
            .to_string_lossy()
            .to_ascii_lowercase()
            .replace('/', "\\")
            .contains("\\microsoft\\winget\\packages\\")
        {
            return "winget";
        }
        if crate::updates::from_scoop(exe) {
            return "scoop";
        }
        if let Some(kind) = crate::updates::installer_kind(exe) {
            return kind;
        }
        if winc_config::files::portable_dir().is_some()
            || exe
                .parent()
                .is_some_and(|d| d.join("winc-pty.exe").is_file())
        {
            "portable"
        } else {
            "other"
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = exe;
        "other"
    }
}

fn uuid_v4() -> String {
    let mut h = Sha256::new();
    for i in 0u64..4 {
        h.update(
            RandomState::new()
                .hash_one((i, std::process::id()))
                .to_le_bytes(),
        );
    }
    if let Ok(d) = SystemTime::now().duration_since(UNIX_EPOCH) {
        h.update(d.as_nanos().to_le_bytes());
    }
    let mut b: [u8; 16] = h.finalize()[..16].try_into().unwrap_or([0; 16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(36);
    for (i, byte) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        .try_into()
        .unwrap_or(i64::MAX)
}

fn next_midnight(now: i64) -> i64 {
    now.div_euclid(86_400)
        .saturating_add(1)
        .saturating_mul(86_400)
}

fn utc_day(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let y = yoe as i64 + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}
