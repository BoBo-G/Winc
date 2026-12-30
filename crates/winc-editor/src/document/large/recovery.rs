//! 大文件异常恢复。后台只写片段表及仍然可见的新增文字，不复制原文、撤销栈或已删除的输入。
//! 版本 2 的正文均用小端 u64：底稿标识、片段数、各片段，最后是覆盖头和正文的校验值。
//! 原文片段记（起始字符、字符数），新增片段记（字节数、0）后跟 UTF-8。字节和行号
//! 由重新打开的索引计算，不接受备份直接指定的原文件字节范围。

use std::path::{Path, PathBuf};

use super::*;
use crate::Document;
use crate::document::loaded;
use winc_core::hash::Fnv;

/// 预算约束内存中要保留的新增缓冲和片段表，取快照时只共享这两份数据。
const MAX_ADDED: usize = 16 << 20;
const MAX_PIECES: usize = 1 << 16;
pub(crate) const MAX_BODY: usize = MAX_ADDED + 16 * MAX_PIECES + 3 * 8;

pub(crate) struct Delta {
    path: PathBuf,
    version: Version,
    pieces: Arc<Vec<Piece>>,
    added: Arc<String>,
}

/// 只取索引里已有的少量信息。读取路径元数据推迟到后台。
struct Version {
    file: FileVersion,
    size: u64,
    stamp: Stamp,
    fingerprint: Fnv,
}

impl Version {
    fn indexed(original: &Original, source: &loaded::Source) -> Option<Self> {
        if original.version != Some(source.version) {
            return None;
        }
        let mut fingerprint = Fnv::new();
        for n in [
            original.size,
            original.base,
            original.chars,
            original.newlines,
        ] {
            fingerprint.write(&n.to_le_bytes());
        }
        fingerprint.write(&original.head);
        fingerprint.write(&original.tail);
        Some(Self {
            file: source.version,
            size: original.size,
            stamp: original.mtime?,
            fingerprint,
        })
    }

    /// 同时核对索引和路径的文件号、变更时间，防止替换或等长改写后把旧片段套在新文件上。
    fn current(&self, path: &Path) -> io::Result<u64> {
        let metadata = winc_backend::fs::metadata(path)?;
        if !metadata.is_file()
            || metadata.len != self.size
            || metadata.modified != Some(self.stamp)
            || FileVersion::from(&metadata) != self.file
        {
            return Err(io::Error::other(t!("editor-original-changed")));
        }
        let mut hash = self.fingerprint;
        hash.write(&self.stamp.secs.to_le_bytes());
        hash.write(&self.stamp.nanos.to_le_bytes());
        if let Some((device, file)) = metadata.identity {
            hash.write(&device.to_le_bytes());
            hash.write(&file.to_le_bytes());
        }
        if let Some(changed) = metadata.changed {
            hash.write(&changed.secs.to_le_bytes());
            // 既有 Unix 备份的纳秒字段为 i64。
            hash.write(&i64::from(changed.nanos).to_le_bytes());
        }
        Ok(hash.finish())
    }
}

impl Delta {
    pub(crate) fn write(&self, out: &mut impl Write, first: &[u8]) -> io::Result<()> {
        let mut hash = Fnv::new();
        hash.write(first);
        let mut put = |bytes: &[u8]| {
            hash.write(bytes);
            out.write_all(bytes)
        };
        put(&self.version.current(&self.path)?.to_le_bytes())?;
        put(&(self.pieces.len() as u64).to_le_bytes())?;
        for piece in self.pieces.iter() {
            match piece.source {
                Source::Original => {
                    put(&piece.orig_char.to_le_bytes())?;
                    put(&piece.chars.to_le_bytes())?;
                }
                Source::Added => {
                    put(&piece.bytes.to_le_bytes())?;
                    put(&0u64.to_le_bytes())?;
                    put(&self.added.as_bytes()
                        [piece.start as usize..(piece.start + piece.bytes) as usize])?;
                }
            }
        }
        out.write_all(&hash.finish().to_le_bytes())
    }
}

fn number(input: &mut &[u8]) -> Option<u64> {
    let (bytes, rest) = input.split_first_chunk::<8>()?;
    *input = rest;
    Some(u64::from_le_bytes(*bytes))
}

impl LargeText {
    /// 另存为、保存时继续输入或重建索引失败，文档仍引用旧文件。即使同长度同时间戳
    /// 且系统不提供文件标识，也不能让这份片段表覆盖最后的快照。
    pub(in crate::document) fn retire_recovery_base(&mut self) {
        self.original.version = None;
    }

    /// 改名只更新仍在使用这份底稿的片段，不能重新启用已经失效的底稿。
    pub(in crate::document) fn moved(&mut self, before: FileVersion, after: FileVersion) {
        if self.original.version == Some(before) {
            self.original.version = Some(after);
        }
    }

    pub(crate) fn supports_incremental(&self) -> bool {
        self.decoded_from.is_none()
            && self.original.mirror.is_none()
            && self.is_utf8()
            && !self.has_overlong_lines()
    }

    pub(crate) fn within_recovery_budget(&self, doc: &Document) -> bool {
        self.pieces.len() <= MAX_PIECES
            && self.added.len() <= MAX_ADDED
            && doc
                .source
                .as_ref()
                .is_some_and(|s| self.original.version == Some(s.version))
            && doc.disk_mtime().is_some_and(|stamp| stamp.secs >= 0)
            && self.indexed_stamp() == doc.disk_stamp()
    }

    pub(crate) fn delta(&self, doc: &Document) -> Option<Delta> {
        Some(Delta {
            path: doc.path.clone()?,
            version: Version::indexed(&self.original, doc.source.as_ref()?)?,
            pieces: self.pieces.clone(),
            added: self.added.clone(),
        })
    }

    /// 在新索引上校验并重建片段，不改写磁盘，也不在校验通过前更换任何文本。
    pub(in crate::document) fn restore_incremental(
        &mut self,
        path: &Path,
        source: &loaded::Source,
        mut body: &[u8],
        progress: &ReadProgress,
    ) -> Option<()> {
        if !self.supports_incremental() || winc_backend::is_remote(path) {
            return None;
        }
        let version = Version::indexed(&self.original, source)?;
        let expected = number(&mut body)?;
        if expected != version.current(path).ok()? {
            return None;
        }
        let count = usize::try_from(number(&mut body)?).ok()?;
        if count > MAX_PIECES {
            return None;
        }
        let added_len = body.len().checked_sub(count * 16)?;
        if added_len > MAX_ADDED {
            return None;
        }
        let mut pieces = Vec::with_capacity(count);
        let mut added = String::with_capacity(added_len);
        let mut previous = 0;
        let mut chars = 0u64;
        for _ in 0..count {
            if progress.is_cancelled() {
                return None;
            }
            let start = number(&mut body)?;
            let len = number(&mut body)?;
            let piece = if len == 0 {
                let bytes = usize::try_from(start).ok()?;
                // 单条损坏的长度不能吞掉后续片段头、导致新增缓冲扩容。
                if bytes == 0 || bytes > added_len - added.len() {
                    return None;
                }
                let (chunk, rest) = body.split_at_checked(bytes)?;
                let text = std::str::from_utf8(chunk).ok()?;
                body = rest;
                Piece::append_to(&mut added, text)
            } else {
                let end = start.checked_add(len)?;
                if start < previous || end > self.original.chars {
                    return None;
                }
                previous = end;
                let (from, line, found) = self.original.locate_checked(start);
                let (to, last, reached) = self.original.locate_checked(end);
                if !found
                    || !reached
                    || to > self.original.len
                    || to.checked_sub(from)? < len
                    || last > self.original.newlines
                    || last.checked_sub(line)? > len
                {
                    return None;
                }
                Piece {
                    source: Source::Original,
                    start: from,
                    bytes: to - from,
                    chars: len,
                    newlines: last - line,
                    orig_char: start,
                    orig_line: line,
                }
            };
            chars = chars.checked_add(piece.chars)?;
            pieces.push(piece);
        }
        if !body.is_empty()
            || chars >= usize::MAX as u64
            || progress.is_cancelled()
            || expected != version.current(path).ok()?
            || !self.snapshot_intact()
        {
            return None;
        }
        self.added = Arc::new(added);
        self.pieces = Arc::new(pieces);
        self.rebuild();
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::Backups;
    use crate::test_util::scratch;
    use crate::{Content, DocumentId};

    #[test]
    fn concurrent_save_requires_a_fresh_base_before_another_incremental_backup() {
        use crate::{Command, Editor};
        use winc_core::Selection;

        let dir = scratch("delta-save-rebase");
        let path = dir.join("shrunk.txt");
        let backups = Backups::new(&dir.join("backups"), None);
        // 模拟从大文件删去大段内容并已保存，此后文件很小，但仍使用片段表。
        std::fs::write(&path, "abc\n").unwrap();
        let mut doc = Document::open(DocumentId(1), path.clone()).unwrap();
        let large = LargeText::open(std::fs::File::open(&path).unwrap()).unwrap();
        doc.text = Content::Large(Box::new(large));
        doc.selection = Selection::new(0, 1);
        doc.execute(Command::Insert("x".into()), 10, 4);
        let before = backups.snapshot(&doc, "", 0).unwrap();
        before.write().unwrap();
        let old = std::fs::read(&before.file).unwrap();
        let job = doc.begin_save().unwrap().unwrap();
        doc.execute(Command::Insert("y".into()), 10, 4);
        doc.finish_save(job.run()).unwrap();
        assert!(doc.is_dirty());
        // 写出长度相同，模拟粗粒度的修改时间。底稿身份不同仍不能把旧片段套在新文件上。
        let written = doc.disk_mtime;
        if let Content::Large(text) = &doc.text {
            doc.disk_mtime = text.original.mtime;
        }
        assert!(!Backups::wanted(&doc));
        doc.disk_mtime = written;
        assert_eq!(std::fs::read(&before.file).unwrap(), old);
        let job = doc.begin_save().unwrap().unwrap();
        doc.finish_save(job.run()).unwrap();
        assert!(!doc.is_dirty());
        doc.execute(Command::Insert("z".into()), 10, 4);
        assert!(Backups::wanted(&doc));
        backups.snapshot(&doc, "", 0).unwrap().write().unwrap();
        let mut editor = Editor::default();
        let backup = backups.read_all().pop().unwrap();
        let (index, conflict) = editor.restore_backup(&backup).unwrap();
        assert!(!conflict);
        assert_eq!(editor.documents[index].text().substring(0, 6), "xyzbc\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "xybc\n");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
