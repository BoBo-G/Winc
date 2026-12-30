//! 大文件格式化的临时空间按卷共享。仅在准备写一批数据时查询，不影响普通编辑和保存。

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::{Cancel, FormatError};
use winc_i18n::t;

/// 每写 8 MiB 重新采样。在空间紧张时允许只申请最后一小批。
const BATCH: u64 = 8 << 20;
/// 给其他操作留出一个普通文档的余量。不保证其他进程不会同时写入。
const HEADROOM: u64 = crate::document::EDIT_LIMIT;
/// 同卷的并发任务尚未结算的批次。已落盘的前几批由系统可用空间反映，不能再扣一遍。
static PENDING: Mutex<BTreeMap<u64, u64>> = Mutex::new(BTreeMap::new());

struct Batch {
    volume: u64,
    grant: u64,
    remaining: u64,
}

impl Batch {
    fn reserve(volume: u64, free: u64, needed: u64) -> io::Result<Self> {
        let mut pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
        let held = pending.get(&volume).copied().unwrap_or(0);
        let grant = free
            .saturating_sub(HEADROOM)
            .saturating_sub(held)
            .min(BATCH);
        if grant < needed {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                t!("format-temp-space"),
            ));
        }
        pending.insert(volume, held + grant);
        Ok(Self {
            volume,
            grant,
            remaining: grant,
        })
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        let mut pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = pending.get_mut(&self.volume) {
            *held -= self.grant;
            if *held == 0 {
                pending.remove(&self.volume);
            }
        }
    }
}

/// 在缓冲写入器下面计量，逐字符排版时不加锁。只有批次更新才查询卷和共享额度。
pub(crate) struct Writer<W> {
    file: W,
    dir: PathBuf,
    batch: Option<Batch>,
    cancel: Cancel,
}

impl<W: Write + Borrow<File>> Write for Writer<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if self.cancel.is_cancelled() {
            // write_all 会重试 Interrupted，取消必须让写入终止。
            return Err(io::Error::other(t!("format-cancelled")));
        }
        let needed = (bytes.len() as u64).min(BATCH);
        if self
            .batch
            .as_ref()
            .is_none_or(|batch| batch.remaining < needed)
        {
            self.batch = None;
            let (volume, free) = winc_backend::local::volume_space(self.file.borrow(), &self.dir)?;
            self.batch = Some(Batch::reserve(volume, free, needed)?);
        }
        let n = self.file.write(&bytes[..needed as usize])?;
        if let Some(batch) = &mut self.batch {
            batch.remaining -= n as u64;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn buffered<W: Write + Borrow<File>>(
    file: W,
    dir: PathBuf,
    cancel: &Cancel,
) -> BufWriter<Writer<W>> {
    BufWriter::with_capacity(
        128 << 10,
        Writer {
            file,
            dir,
            batch: None,
            cancel: cancel.clone(),
        },
    )
}

pub(crate) fn scratch(cancel: &Cancel) -> Result<BufWriter<Writer<File>>, FormatError> {
    if cancel.is_cancelled() {
        return Err(FormatError::Cancelled);
    }
    let dir = super::LargeText::formatted_dir();
    let file =
        winc_backend::local::scratch_file(&dir).map_err(|e| FormatError::Failed(e.to_string()))?;
    Ok(buffered(file, dir, cancel))
}

pub(super) fn copy<'a>(
    file: &'a File,
    path: &Path,
    cancel: &Cancel,
) -> BufWriter<Writer<&'a File>> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    buffered(file, dir.to_owned(), cancel)
}

/// 把文件交给重开逻辑前确认最后一批写入成功，并归还并发额度。
pub(crate) fn finish(mut writer: BufWriter<Writer<File>>) -> Result<File, FormatError> {
    writer
        .flush()
        .map_err(|e| FormatError::Failed(e.to_string()))?;
    Ok(writer.into_parts().0.file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_share_only_their_volume_and_release_after_an_error() {
        let volume = u64::MAX;
        let available = HEADROOM + BATCH + 42;
        let first = Batch::reserve(volume, available, 1).unwrap();
        let second = Batch::reserve(volume, available, 42).unwrap();
        assert_eq!(second.grant, 42);
        assert_eq!(
            Batch::reserve(volume, available, 1).err().unwrap().kind(),
            io::ErrorKind::StorageFull
        );
        assert!(Batch::reserve(volume - 1, available, BATCH).is_ok());
        drop(first);
        assert!(Batch::reserve(volume, available, BATCH).is_ok());
        drop(second);
        assert!(!PENDING.lock().unwrap().contains_key(&volume));
    }

    #[test]
    fn cancelling_a_buffered_candidate_stops_the_final_flush() {
        let cancel = Cancel::default();
        let mut out = scratch(&cancel).unwrap();
        out.write_all(b"first").unwrap();
        out.flush().unwrap();
        out.write_all(b"tail").unwrap();
        cancel.cancel();
        assert!(finish(out).is_err());
        assert!(matches!(scratch(&cancel), Err(FormatError::Cancelled)));
    }
}
