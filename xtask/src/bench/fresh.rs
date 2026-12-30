//! macOS 应用包首启与重开对照。每轮复制已验证的包，不预先执行副本或为其重新签名。
//! 独立文件仍可能共享底层数据与系统缓存，结果不能当作清空缓存后的冷盘数据。

use std::fmt::Write;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use super::{
    StartupFrame, StartupSeries, distribution, packaged_executable, samples_dir, startup_frames,
    verify_bundle,
};

/// 只在独占创建成功后取得清理权。保留目录外的安装包和已有测量记录。
struct Trial(PathBuf);

impl Trial {
    fn create(dir: &Path, run: usize) -> Result<Self, String> {
        let path = dir.join(format!("winc-startup-{}-{run}", std::process::id()));
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| format!("无法创建临时测量目录 {}：{e}", path.display()))?;
        Ok(Self(path))
    }

    fn copy(&self, source: &Path) -> Result<PathBuf, String> {
        let copy = self.0.join("winc.app");
        let path = "Contents/MacOS/winc";
        let original = fs::metadata(source.join(path)).map_err(|e| e.to_string())?;
        let dest = fs::metadata(&self.0).map_err(|e| e.to_string())?;
        // 从挂载的 DMG 跨卷复制时无法克隆。与制包流程一样用 ditto 保留扩展属性和签名。
        let mut command = if original.dev() == dest.dev() {
            let mut cp = Command::new("/bin/cp");
            cp.arg("-cRp");
            cp
        } else {
            Command::new("/usr/bin/ditto")
        };
        let status = command
            .arg(source)
            .arg(&copy)
            .status()
            .map_err(|e| format!("无法复制应用包：{e}"))?;
        if !status.success() {
            return Err(format!("复制应用包失败 {status}"));
        }
        let cloned = fs::metadata(copy.join(path)).map_err(|e| e.to_string())?;
        if (original.dev(), original.ino()) == (cloned.dev(), cloned.ino()) {
            return Err("临时副本仍指向原程序，不能测量新文件首启".into());
        }
        Ok(copy)
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0) {
            eprintln!("无法清理临时测量目录 {}：{e}", self.0.display());
        }
    }
}

/// 每轮先把本次复制和首帧关联，再对合计耗时求分位数。保留从启动起算的原指标。
#[derive(Default)]
struct InstallSeries {
    copy: Vec<f64>,
    total: Vec<f64>,
}

impl InstallSeries {
    fn record(&mut self, copied: Duration, frame: &mut StartupFrame) {
        let copy = copied.as_secs_f64() * 1_000.0;
        let total = copy + frame.ready;
        self.copy.push(copy);
        self.total.push(total);
        let _ = write!(
            frame.stages,
            " copy_ms={copy:.3} copy_to_first_present_ms={total:.3}"
        );
    }

    fn report(mut self) {
        for (name, times) in [
            ("复制应用包", &mut self.copy),
            ("从复制到全文就绪首帧", &mut self.total),
        ] {
            let (median, p95, max, _) = distribution(times);
            println!(
                "独立副本 · {name} {} 次，中位数 {median:.2} ms，p95 {p95:.2} ms，最大 {max:.2} ms",
                times.len()
            );
        }
    }
}

pub(super) fn measure(bundle: &Path, file: &Path, runs: usize) -> Result<(), String> {
    let bundle = winc_config::files::canonicalize(bundle).map_err(|e| e.to_string())?;
    packaged_executable(&bundle)?;
    let dir = samples_dir();
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut install = InstallSeries::default();
    let mut fresh = StartupSeries::default();
    let mut second = StartupSeries::default();
    let pause = Duration::from_millis(200);
    for run in 1..=runs {
        let trial = Trial::create(&dir, run)?;
        let started = Instant::now();
        let copy = trial.copy(&bundle)?;
        let exe = copy.join("Contents/MacOS/winc");
        let copied = started.elapsed();
        let mut first_frame = startup_frames(&exe, file)?;
        std::thread::sleep(pause);
        let second_frame = startup_frames(&exe, file)?;
        // 先验证原包，成对测完再核验副本，避免 codesign 预读新文件影响首轮测量。
        verify_bundle(&copy)?;
        install.record(copied, &mut first_frame);
        fresh.record(run, "location=fresh ", first_frame);
        second.record(run, "location=second ", second_frame);
        if run < runs {
            std::thread::sleep(pause);
        }
    }
    install.report();
    fresh.report("独立副本首次启动 · ");
    second.report("同副本重开 · ");
    Ok(())
}

#[test]
fn trials_own_only_new_directories_and_clean_up_after_errors() {
    let root = std::env::temp_dir();
    let trial = Trial::create(&root, 1).unwrap();
    let dir = trial.0.clone();
    let existing = dir.join("saved");
    fs::write(&existing, b"unchanged").unwrap();
    assert!(Trial::create(&root, 1).is_err());
    assert_eq!(fs::read(existing).unwrap(), b"unchanged");
    drop(trial);
    assert!(!dir.exists());
}

#[test]
fn copied_executable_is_independent_and_an_alias_is_rejected() {
    use std::os::unix::fs::symlink;

    let temp = Trial::create(&std::env::temp_dir(), 2).unwrap();
    let source = temp.0.join("Winc source.app");
    let binary = "Contents/MacOS/winc";
    fs::create_dir_all(source.join("Contents/MacOS")).unwrap();
    fs::write(source.join(binary), b"original").unwrap();
    {
        let trial = Trial::create(&temp.0, 1).unwrap();
        let copy = trial.copy(&source).unwrap();
        assert_eq!(fs::read(copy.join(binary)).unwrap(), b"original");
        fs::write(copy.join(binary), b"modified").unwrap();
    }
    assert_eq!(fs::read(source.join(binary)).unwrap(), b"original");
    let alias = temp.0.join("Alias.app");
    fs::create_dir_all(alias.join("Contents/MacOS")).unwrap();
    symlink(source.join(binary), alias.join(binary)).unwrap();
    let trial = Trial::create(&temp.0, 2).unwrap();
    assert!(trial.copy(&alias).is_err());
}
