//! 按范围读取文件，以及用少量改动生成完整的新内容。

use super::*;

/// 用 `data` 替换原文件从 `offset` 起的 `length` 字节。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    /// 在原文件中的起点。
    pub offset: u64,
    /// 替换掉的字节数。
    pub length: u64,
    /// 新的内容。
    pub data: Vec<u8>,
}

impl FileAccess<'_> {
    /// 读取从 `offset` 起至多 `len` 字节（不超过 1 MiB），返回数据和文件信息。
    ///
    /// # Errors
    ///
    /// 目标越界、读取期间文件有变化、读取失败、超时或取消时返回错误。
    pub fn read_range(
        &self,
        path: &Path,
        offset: u64,
        len: usize,
    ) -> io::Result<(Vec<u8>, Metadata)> {
        self.check()?;
        let len = len.min(crate::remote::MAX_READ as usize);
        if crate::is_remote(path) {
            return self
                .session
                .ok_or(io::ErrorKind::NotConnected)?
                .read_range(path, self, offset, len as u32);
        }
        let mut version = None;
        let write = None::<fn(&mut dyn io::Write) -> io::Result<()>>;
        let range = Some((offset, len));
        let data = self.local(path, write, Some(&mut version), &[], None, range)?;
        Ok((data, version.ok_or(io::ErrorKind::NotFound)?))
    }

    /// 对 `source` 的内容应用 `patches` 后原子保存到 `path`。`patches` 按起点排列，互不重叠。
    /// 以 `read` 的范围和连接读取原文件，文件信息须等于 `seen`。`version` 为目标应有的版本。
    ///
    /// # Errors
    ///
    /// 改动超出文件、文件版本不符、传输失败或写入失败时返回错误，目标文件保持不变。
    pub fn patch_checked(
        &self,
        path: &Path,
        (source, seen, read): (&Path, Metadata, &FileAccess<'_>),
        patches: &[Patch],
        version: &mut Option<Metadata>,
        protected: &[PathBuf],
    ) -> io::Result<()> {
        // 原地保存由发布时的目标版本检查保护，不能把旧偏移套到上次写入的新版本上。
        if source == path && *version != Some(seen) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let mut length = seen.len;
        let mut end = 0;
        for patch in patches {
            let next = patch.offset.checked_add(patch.length);
            let next = next.filter(|&next| patch.offset >= end && next <= seen.len);
            end = next.ok_or(io::ErrorKind::InvalidInput)?;
            length = (length - patch.length)
                .checked_add(patch.data.len() as u64)
                .ok_or(io::ErrorKind::FileTooLarge)?;
        }
        let length = usize::try_from(length).map_err(|_| io::ErrorKind::FileTooLarge)?;
        let mut content = Patched {
            access: read,
            source,
            seen,
            save_as: source != path,
            patches,
            offset: 0,
            part: io::Cursor::default(),
        };
        self.write_from_checked(path, &mut content, length, version, protected)
    }
}

/// 依次给出原文件中未改动的部分和各处新内容。
struct Patched<'a> {
    access: &'a FileAccess<'a>,
    source: &'a Path,
    seen: Metadata,
    save_as: bool,
    /// 尚未给出的改动。
    patches: &'a [Patch],
    /// 原文件中下一个要读取的位置。
    offset: u64,
    part: io::Cursor<std::borrow::Cow<'a, [u8]>>,
}

impl Read for Patched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // read_exact 会重试 Interrupted。明确取消后停止重试，释放保存所占用的文件和版本。
        if (self.access.cancelled)() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        loop {
            let count = self.part.read(buf)?;
            if count > 0 || buf.is_empty() {
                return Ok(count);
            }
            let end = self.patches.first().map_or(self.seen.len, |p| p.offset);
            if self.offset < end {
                let len = usize::try_from(end - self.offset).unwrap_or(usize::MAX);
                let (data, now) = self.access.read_range(self.source, self.offset, len)?;
                if now != self.seen || data.is_empty() {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                self.offset += data.len() as u64;
                self.part = io::Cursor::new(data.into());
            } else if let Some((patch, rest)) = self.patches.split_first() {
                self.offset += patch.length;
                self.patches = rest;
                self.part = io::Cursor::new(patch.data.as_slice().into());
            } else {
                // 本机和远端均在发布前核对流的末尾。全量替换时也须确认另存的原件仍是读取的版本。
                if self.save_as && self.access.inspect(self.source)?.1 != self.seen {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                return Ok(0);
            }
        }
    }
}
