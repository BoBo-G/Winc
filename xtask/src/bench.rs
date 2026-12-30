//! 基准（`cargo xtask bench`）：构建 release，测启动时间、空载内存和滚动帧耗时，对照预算。

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::samples::{samples, samples_dir};
use crate::{build_release, root};

#[cfg(target_os = "macos")]
mod fresh;

/// 从外部启动进程到呈现文件首帧的启动预算（毫秒）。
///
/// 取自调参：把各样本文件的实测启动中位数向上整到 200 ms，超出即视为启动变慢。
/// 作用范围是 `bench` 对启动中位数的判定；样本或构建方式变化后需重新标定。
const BUDGET_STARTUP_MS: f64 = 200.0;
/// 空载物理内存预算（MB）。
///
/// 取自调参：各样本文件空载时的物理内存为 40–48 MB（M4 Pro，2× 缩放，120 Hz 显示器）。
/// 作用范围是 `bench` 对空载物理内存的判定；样本或缓存策略变化后需重新标定。
const BUDGET_IDLE_MB: f64 = 50.0;
/// 滚动单帧耗时的 p95 预算（毫秒）。
///
/// 取 120 Hz 下一帧间隔（8.3 ms）的四分之一，其余时间留给同一帧内的输入处理与合成器。
/// 各样本文件实测的 p95 为 1.0–1.6 ms（M4 Pro）。
const BUDGET_SCROLL_P95_MS: f64 = 2.0;
/// 一次按键从处理到出帧的 p95 耗时预算（毫秒），用于 Vim 模式的按键与编辑区的键入。
///
/// 取 120 Hz 下一帧间隔（8.3 ms）的一半：按键的处理与随后一帧的绘制在同一个刷新周期内完成。
const BUDGET_KEY_P95_MS: f64 = 4.0;

/// Markdown 预览滚动单帧耗时的 p95 预算（毫秒）。
///
/// 预览按比例字体排版，每帧绘制的文字与图形多于等宽的代码区，预算高于 [`BUDGET_SCROLL_P95_MS`]。
/// 本仓库的 `README.md` 实测 p95 为 1.6–1.9 ms（M4 Pro）。
const BUDGET_PREVIEW_P95_MS: f64 = 3.0;

fn executable() -> std::path::PathBuf {
    root()
        .join("target/release")
        .join(if cfg!(windows) { "winc.exe" } else { "winc" })
}

/// 首帧中位数、最近秩 p95、最大值和超过常用启动预算的次数。保留慢样本。
fn distribution(times: &mut [f64]) -> (f64, f64, f64, usize) {
    times.sort_by(f64::total_cmp);
    let n = times.len();
    let median = (times[(n - 1) / 2] + times[n / 2]) / 2.0;
    let slow = times.iter().filter(|&&ms| ms > BUDGET_STARTUP_MS).count();
    (median, times[n - 1 - n / 20], times[n - 1], slow)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Package<'a> {
    Installed(&'a Path),
    Fresh(&'a Path),
}

fn startup_options(args: &[String]) -> Result<(&Path, usize, Option<Package<'_>>), String> {
    const USAGE: &str =
        "用法：cargo xtask bench --startup 文件 [正整数次数] [--app 应用包 | --fresh-app 应用包]";
    let (args, package) = match args {
        [rest @ .., flag, app] if flag == "--app" && !app.is_empty() => {
            (rest, Some(Package::Installed(Path::new(app))))
        }
        [rest @ .., flag, app] if flag == "--fresh-app" && !app.is_empty() => {
            (rest, Some(Package::Fresh(Path::new(app))))
        }
        _ => (args, None),
    };
    let (file, runs) = match args {
        [file] => (file, 100),
        [file, n] => (
            file,
            n.parse::<usize>().ok().filter(|&n| n > 0).ok_or(USAGE)?,
        ),
        _ => return Err(USAGE.into()),
    };
    if file.is_empty() || matches!(file.as_str(), "--app" | "--fresh-app") {
        return Err(USAGE.into());
    }
    Ok((Path::new(file), runs, package))
}

/// 先核对包标识和测量钩子，避免不支持静默测量的应用正常启动并一直等待用户关闭。
/// 检查会读程序文件，在计时前进行。只接受开发者明确指定的可信 Winc 应用包。
fn packaged_executable(bundle: &Path) -> Result<PathBuf, String> {
    if !cfg!(target_os = "macos") {
        return Err("--app 只能在 macOS 上使用".into());
    }
    let bundle = std::path::absolute(bundle).map_err(|e| e.to_string())?;
    let exe = bundle.join("Contents/MacOS/winc");
    if bundle.extension().is_none_or(|ext| ext != "app") || !exe.is_file() {
        return Err(format!("找不到 Winc 应用包 {}", bundle.display()));
    }
    verify_bundle(&bundle)?;
    let bytes = std::fs::read(&exe).map_err(|e| e.to_string())?;
    // 缺少正文校验的旧包会把错误页也统计成首帧。
    if ![
        b"WINC_BENCH_REQUIRE_TEXT".as_slice(),
        b"first_present_epoch_ms",
    ]
    .iter()
    .all(|key| bytes.windows(key.len()).any(|window| window == *key))
    {
        return Err(format!(
            "应用不支持校验正文的静默启动测量 {}",
            bundle.display()
        ));
    }
    Ok(exe)
}

fn verify_bundle(bundle: &Path) -> Result<(), String> {
    let requirement = format!("-R=identifier \"{}\"", crate::dmg::BUNDLE_ID);
    let status = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "--deep", &requirement])
        .arg(bundle)
        .status()
        .map_err(|e| format!("无法运行 codesign：{e}"))?;
    if !status.success() {
        return Err(format!("Winc 应用包验证失败 {}", bundle.display()));
    }
    Ok(())
}

/// 按需复测已有的大文件。输出每次实测，便于对照异常样本，不给自选文件强加统一通过线。
pub fn startup(args: &[String]) -> Result<(), String> {
    let (file, runs, bundle) = startup_options(args)?;
    let path = std::path::absolute(file).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("找不到样本文件 {}", path.display()));
    }
    let exe = match bundle {
        Some(Package::Fresh(bundle)) => {
            #[cfg(target_os = "macos")]
            return fresh::measure(bundle, &path, runs);
            #[cfg(not(target_os = "macos"))]
            return Err(format!(
                "只能在 macOS 上测量新应用副本 {}",
                bundle.display()
            ));
        }
        Some(Package::Installed(bundle)) => packaged_executable(bundle)?,
        None => {
            build_release(&[])?;
            executable()
        }
    };
    let mut series = StartupSeries::default();
    for i in 1..=runs {
        series.record(i, "", startup_frames(&exe, &path)?);
        if i < runs {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    series.report("");
    Ok(())
}

#[derive(Default)]
struct StartupSeries {
    ready: Vec<f64>,
    readable: Vec<f64>,
    spawned: Vec<f64>,
    entry: Vec<f64>,
    entry_to_ready: Vec<f64>,
}

impl StartupSeries {
    fn record(&mut self, run: usize, group: &str, frame: StartupFrame) {
        use std::fmt::Write;

        let StartupFrame {
            ready,
            readable,
            spawned,
            entry,
            mut stages,
        } = frame;
        // 按同一次启动配对。旧包没有入口时间，不能用父进程返回或参数解析完成的时刻代替。
        if let Some(entry) = entry {
            let elapsed = ready - entry;
            self.entry.push(entry);
            self.entry_to_ready.push(elapsed);
            let _ = write!(stages, " entry_to_first_present_ms={elapsed:.3}");
        }
        println!(
            "run={run} {group}first_present_ms={ready:.3} first_readable_ms={readable:.3} spawn_return_ms={spawned:.3}{stages}"
        );
        self.ready.push(ready);
        self.readable.push(readable);
        self.spawned.push(spawned);
    }

    fn report(mut self, group: &str) {
        for (name, times) in [
            ("父进程启动调用返回", &mut self.spawned),
            ("正文可读", &mut self.readable),
            ("全文就绪首帧", &mut self.ready),
        ] {
            let runs = times.len();
            let (median, p95, max, slow) = distribution(times);
            println!(
                "{group}{name} {runs} 次，中位数 {median:.2} ms，p95 {p95:.2} ms，最大 {max:.2} ms，超过 {BUDGET_STARTUP_MS} ms 共 {slow} 次"
            );
        }
        for (name, times) in [
            ("启动到进入应用", &mut self.entry),
            ("进入应用到全文就绪首帧", &mut self.entry_to_ready),
        ] {
            if !times.is_empty() {
                let (median, p95, max, _) = distribution(times);
                println!(
                    "{group}{name} {} 次，中位数 {median:.2} ms，p95 {p95:.2} ms，最大 {max:.2} ms",
                    times.len()
                );
            }
        }
    }
}

/// 跑一遍全部基准，返回所有指标是否都在预算内。
///
/// # Errors
///
/// 构建 release、生成样本或启动被测程序失败时返回错误描述。
pub fn bench(runs: usize) -> Result<bool, String> {
    build_release(&[])?;

    samples().map_err(|e| e.to_string())?;

    let exe = executable();
    let dir = samples_dir();
    let large = dir.join("large.rs");
    let mut ok = true;

    println!();
    println!("{:<34} {:>10} {:>10}  结果", "指标", "实测", "预算");

    let mut startup = Vec::with_capacity(runs);
    for _ in 0..runs {
        startup.push(startup_once(&exe, &large)?);
        std::thread::sleep(Duration::from_millis(200));
    }
    startup.sort_by(f64::total_cmp);
    let median = startup[startup.len() / 2];
    ok &= report(
        &format!("启动中位数（{runs} 次，large.rs）"),
        median,
        BUDGET_STARTUP_MS,
        "ms",
    );

    // 大文件：启动时先建行索引，高亮从可见区域附近开始推算。
    for name in ["huge.txt", "huge.rs"] {
        let path = dir.join(name);
        let mut times: Vec<f64> = (0..5)
            .map(|_| startup_once(&exe, &path))
            .collect::<Result<_, _>>()?;
        times.sort_by(f64::total_cmp);
        ok &= report(
            &format!("启动中位数（5 次，{name}）"),
            times[2],
            BUDGET_STARTUP_MS,
            "ms",
        );
    }

    let (p50, p95) = scroll_once(&exe, &large, "scroll")?;
    println!("{:<34} {:>8.2}ms", "滚动 p50（large.rs）", p50);
    ok &= report("滚动 p95（large.rs）", p95, BUDGET_SCROLL_P95_MS, "ms");

    for name in ["huge.txt", "huge.rs"] {
        let (_, p95) = scroll_once(&exe, &dir.join(name), "scroll")?;
        ok &= report(
            &format!("滚动 p95（{name}）"),
            p95,
            BUDGET_SCROLL_P95_MS,
            "ms",
        );
    }

    // Vim 模式：按键处理加随后一帧的耗时；键入的耗时用于核对关闭 Vim 模式时没有额外开销。
    let (p50, p95) = scroll_once(&exe, &large, "vim")?;
    println!("{:<34} {:>8.2}ms", "Vim 按键到出帧 p50（large.rs）", p50);
    ok &= report(
        "Vim 按键到出帧 p95（large.rs）",
        p95,
        BUDGET_KEY_P95_MS,
        "ms",
    );
    let (p50, p95) = scroll_once(&exe, &large, "typing")?;
    println!("{:<34} {:>8.2}ms", "键入到出帧 p50（large.rs）", p50);
    ok &= report("键入到出帧 p95（large.rs）", p95, BUDGET_KEY_P95_MS, "ms");

    let (p50, p95) = scroll_once(&exe, &dir.join("long.md"), "live-typing")?;
    println!("{:<34} {:>8.2}ms", "预览中键入到出帧 p50（long.md）", p50);
    println!(
        "{:<34} {:>8.2}ms",
        "预览中键入到出帧 p95（long.md，仅供参考）", p95
    );

    let (p50, p95) = scroll_once(&exe, &root().join("README.md"), "live-moves")?;
    println!(
        "{:<34} {:>8.2}ms",
        "预览中移动光标出帧 p50（README.md）", p50
    );
    println!(
        "{:<34} {:>8.2}ms",
        "预览中移动光标出帧 p95（README.md，仅供参考）", p95
    );

    let (_, p95) = scroll_once(&exe, &root().join("README.md"), "preview")?;
    ok &= report(
        "预览滚动 p95（README.md）",
        p95,
        BUDGET_PREVIEW_P95_MS,
        "ms",
    );

    // 快速转动鼠标滚轮：帧间隔、画面落后于滚轮的格数、最后一格之后画面停止的耗时。只列出，
    // 不对照预算。
    let wheel = wheel_once(&exe, &large)?;
    for (name, key, unit) in [
        (
            "滚轮帧间隔 p50（large.rs，仅供参考）",
            "interval_p50_ms",
            "ms",
        ),
        (
            "滚轮帧间隔 p95（large.rs，仅供参考）",
            "interval_p95_ms",
            "ms",
        ),
        (
            "滚轮落后 p95（large.rs，仅供参考）",
            "lag_p95_notches",
            "格",
        ),
        (
            "滚轮落后最大（large.rs，仅供参考）",
            "lag_max_notches",
            "格",
        ),
        ("滚轮停下后到位（large.rs，仅供参考）", "settle_ms", "ms"),
    ] {
        let value = field(&wheel, key).unwrap_or(f64::NAN);
        println!("{name:<34} {value:>8.2}{unit}");
    }

    // 分帧完成的任务：大文件查找（每帧一个时间片）、跳到末尾后推算高亮。只列出，不对照预算。
    for (name, mode, file) in [
        (
            "查找不存在的词（huge.txt，仅供参考）",
            "find:zqxjwv",
            "huge.txt",
        ),
        (
            "跳到末尾推算高亮（large.rs，仅供参考）",
            "highlight",
            "large.rs",
        ),
    ] {
        let (ms, frames) = progress_once(&exe, &dir.join(file), mode)?;
        println!("{name:<34} {ms:>8.1}ms  {frames:.0} 帧");
    }

    for name in ["large.rs", "minified.js", "huge.txt", "huge.rs"] {
        if let Some((footprint, rss)) = memory_once(&exe, &dir.join(name), "idle")? {
            ok &= report(
                &format!("空载物理内存（{name}）"),
                footprint,
                BUDGET_IDLE_MB,
                "MB",
            );
            println!("{:<34} {:>8.0}MB", format!("RSS（{name}，仅供参考）"), rss);
        }
    }

    // 打开本仓库后在全部文件中搜索、建立 ⌘P 的文件表：仓库会变大，只列出，不对照预算。
    for (name, mode) in [
        ("搜索「fn」后物理内存（本仓库，仅供参考）", "search:fn"),
        ("建好 ⌘P 文件表后物理内存（本仓库，仅供参考）", "picker"),
    ] {
        if let Some((footprint, _)) = memory_once(&exe, &root(), mode)? {
            println!("{name:<34} {footprint:>8.1}MB");
        }
    }

    println!();
    println!(
        "{}",
        if ok {
            "全部达标"
        } else {
            "有指标超出预算"
        }
    );
    Ok(ok)
}

fn report(name: &str, value: f64, budget: f64, unit: &str) -> bool {
    let pass = value <= budget;
    println!(
        "{name:<34} {value:>8.1}{unit} {budget:>8.0}{unit}  {}",
        if pass { "✓" } else { "✗ 超出" }
    );
    pass
}

fn epoch_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// 返回从 winc 的输出里取到的 `WINC <key>=<value>` 中的数值。
fn field(output: &str, key: &str) -> Option<f64> {
    output
        .split_whitespace()
        .find_map(|w| w.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
}

/// 返回启动被测程序的命令：测量模式为 `mode`（即 `WINC_BENCH` 的值），配置和状态放在
/// `target/samples/home` 里。
///
/// 程序读取用户目录中的配置（见 `winc_config::config_path`）。预算按默认配置标定，开发者自己的
/// 设置（例如显示换行符、平滑滚动）会改变测得的耗时，因此各平台读取用户目录的位置都指向这个目录，
/// 不同机器上的结果才可比较。
fn app(exe: &Path, mode: &str) -> Command {
    let home = samples_dir().join("home");
    let mut command = Command::new(exe);
    // 测量旧版 macOS 应用包时也为 Core Foundation 指定独立的用户目录。
    #[cfg(target_os = "macos")]
    command.env("CFFIXED_USER_HOME", &home);
    command
        .env("WINC_BENCH", mode)
        .env("HOME", &home)
        .env("APPDATA", &home)
        .env("LOCALAPPDATA", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"));
    command
}

#[cfg(target_os = "macos")]
#[test]
fn startup_uses_the_sample_home_for_macos_preferences() {
    let command = app(Path::new("winc.app/Contents/MacOS/winc"), "startup");
    let value = |name: &str| {
        command
            .get_envs()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value)
    };
    let home = samples_dir().join("home");
    assert_eq!(value("WINC_BENCH"), Some(std::ffi::OsStr::new("startup")));
    assert_eq!(value("HOME"), Some(home.as_os_str()));
    assert_eq!(value("CFFIXED_USER_HOME"), Some(home.as_os_str()));
}

/// 从外部启动一次 `exe`，返回进程启动到首帧呈现的毫秒数。
///
/// # Errors
///
/// 进程启动失败，或输出里没有首帧时间戳 `first_present_epoch_ms` 时返回错误描述。
fn startup_once(exe: &Path, file: &Path) -> Result<f64, String> {
    startup_frames(exe, file).map(|frame| frame.ready)
}

#[derive(Debug)]
struct StartupFrame {
    ready: f64,
    readable: f64,
    spawned: f64,
    /// 子进程进入应用时距外部启动的毫秒数。旧包不提供。
    entry: Option<f64>,
    stages: String,
}

/// 分开记录全文就绪和首先可读的时间。项目默认预算始终检查前者。
fn startup_frames(exe: &Path, file: &Path) -> Result<StartupFrame, String> {
    let started = epoch_ms();
    let child = app(exe, "startup")
        .env("WINC_BENCH_REQUIRE_TEXT", "1")
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    // 这是父进程观测到的返回时间，可能晚于子进程的 run_entry。不能把两者当成连续阶段。
    let spawned = epoch_ms() - started;
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!("启动样本失败 {}", output.status));
    }
    startup_frame(&String::from_utf8_lossy(&output.stdout), started, spawned)
}

/// 每轮保留从进程启动起算的时间点（毫秒）。窗口创建与后台读取并行，不能把输出顺序
/// 当作串行耗时相减。没有发生的阶段不补零，全文就绪时间已在主指标中列出。
fn startup_frame(stdout: &str, started: f64, spawned: f64) -> Result<StartupFrame, String> {
    use std::fmt::Write;

    if stdout.lines().any(|line| line == "WINC startup_failed=1") {
        return Err("启动样本未成功打开为文本，无法测量全文就绪时间".into());
    }
    if !started.is_finite() || !spawned.is_finite() || spawned < 0.0 {
        return Err("父进程启动计时异常".into());
    }
    let (mut entry, mut preview, mut present) = (None, None, None);
    let mut stages = String::new();
    for word in stdout
        .lines()
        .filter_map(|line| line.strip_prefix("WINC "))
        .flat_map(str::split_whitespace)
    {
        let Some((name, value)) = word.split_once("_epoch_ms=") else {
            continue;
        };
        let ms = value
            .parse::<f64>()
            .ok()
            .map(|epoch| epoch - started)
            .filter(|ms| ms.is_finite() && *ms >= 0.0)
            .ok_or_else(|| format!("启动时间戳 {name} 异常"))?;
        let previous = match name {
            "run_entry" => entry.replace(ms),
            "first_preview" => preview.replace(ms),
            "first_present" => present.replace(ms),
            _ => None,
        };
        if previous.is_some() {
            return Err(format!("启动时间戳 {name} 重复"));
        }
        if name != "first_present" {
            let _ = write!(stages, " {name}_ms={ms:.3}");
        }
    }
    let ready = present.ok_or("winc 没有输出首帧时间戳")?;
    let readable = preview.unwrap_or(ready);
    if entry.is_some_and(|ms| ms > readable) || readable > ready {
        return Err("应用入口或首帧时间戳顺序异常，无法统计启动耗时".into());
    }
    Ok(StartupFrame {
        ready,
        readable,
        spawned,
        entry,
        stages,
    })
}

/// 启动后连续滚动，返回（单帧耗时的 p50，毫秒；p95，毫秒）。
///
/// `mode` 是测量模式：`scroll` 滚动文本，`preview` 先切换到只显示预览再滚动。
///
/// # Errors
///
/// 进程启动失败，或输出里缺少滚动耗时与帧率时返回错误描述。
fn scroll_once(exe: &Path, file: &Path, mode: &str) -> Result<(f64, f64), String> {
    let output = app(exe, mode)
        .arg(file)
        .stderr(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let p50 = field(&stdout, "p50_ms").ok_or("winc 没有输出滚动耗时")?;
    let p95 = field(&stdout, "p95_ms").ok_or("winc 没有输出滚动耗时")?;
    Ok((p50, p95))
}

/// 以滚轮测量模式打开 `file`，返回 winc 的输出（含 `WINC wheel_frames=…` 一行）。
///
/// # Errors
///
/// 进程启动失败，或输出里缺少滚轮测量的结果时返回错误描述。
fn wheel_once(exe: &Path, file: &Path) -> Result<String, String> {
    let output = app(exe, "wheel")
        .arg(file)
        .stderr(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    field(&stdout, "wheel_frames").ok_or("winc 没有输出滚轮测量结果")?;
    Ok(stdout)
}

/// 以测量模式 `mode`（`find:…`、`highlight`）打开 `file`，返回（做完用的毫秒数，帧数）。
///
/// # Errors
///
/// 进程启动失败，或输出里缺少耗时或帧数时返回错误描述。
fn progress_once(exe: &Path, file: &Path, mode: &str) -> Result<(f64, f64), String> {
    let output = app(exe, mode)
        .arg(file)
        .stderr(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let ms = field(&stdout, "progress_ms").ok_or("winc 没有输出耗时")?;
    let frames = field(&stdout, "progress_frames").ok_or("winc 没有输出帧数")?;
    Ok((ms, frames))
}

/// 以测量模式 `mode` 打开 `path`，返回三次采样中物理内存居中的一组。
///
/// 返回（物理内存 MB，RSS MB）；不在 macOS 上时返回 `None`。
///
/// # Errors
///
/// 进程启动失败，或 `footprint`、`ps` 的输出无法解析时返回错误描述。
fn memory_once(exe: &Path, path: &Path, mode: &str) -> Result<Option<(f64, f64)>, String> {
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }

    let mut child = app(exe, mode)
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let pid = child.id().to_string();
    let result = memory_samples(&pid);
    let _ = child.kill();
    let _ = child.wait();
    result.map(Some)
}

/// macOS 的备用呈现缓冲在最后一次呈现两秒后才可回收。启动 2.5 秒后开始采样，
/// 每隔 250 毫秒再测一次，避免单次采样恰好落在回收之前。保留同一次采样的 RSS。
fn memory_samples(pid: &str) -> Result<(f64, f64), String> {
    std::thread::sleep(Duration::from_millis(2500));
    let mut samples = [(0_u64, 0_u64); 3];
    for (i, sample) in samples.iter_mut().enumerate() {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(250));
        }
        let footprint = Command::new("footprint")
            .args(["-p", pid, "-f", "bytes"])
            .output()
            .map_err(|e| e.to_string())?;
        let rss = Command::new("ps")
            .args(["-o", "rss=", "-p", pid])
            .output()
            .map_err(|e| e.to_string())?;
        let bytes = String::from_utf8_lossy(&footprint.stdout)
            .split_once("Footprint:")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .and_then(|value| value.parse().ok())
            .ok_or("无法解析 footprint 输出")?;
        let rss_kb = String::from_utf8_lossy(&rss.stdout)
            .trim()
            .parse()
            .map_err(|_| "无法解析 ps 输出")?;
        *sample = (bytes, rss_kb);
    }
    samples.sort_by_key(|&(bytes, _)| bytes);
    let (bytes, rss_kb) = samples[1];
    Ok((bytes as f64 / 1_048_576.0, rss_kb as f64 / 1024.0))
}
