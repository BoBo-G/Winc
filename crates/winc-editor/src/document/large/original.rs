//! 磁盘上的原文：分段并行扫描以建立检查点索引，按行号或字符位置定位并读取字节。
//!
//! 远端的原文先复制到本机（[`Mirror`]）：界面线程上按需读取的都是本机的副本。

use super::*;

/// 探测与扫描期间允许日志继续增长，截短或等长改写会使已读取的分段不再相互对应。
pub(super) fn verify_index_source(before: &Metadata, current: &Metadata) -> io::Result<()> {
    if current.len < before.len
        || current.len == before.len
            && (current.modified != before.modified || current.changed != before.changed)
    {
        return Err(io::Error::other(t!("editor-original-changed")));
    }
    Ok(())
}

impl LargeText {
    /// 快照依赖的底稿是否仍可按旧索引读取。只查实际承载文字的本机文件句柄。
    /// 远端镜像和转码副本由编辑器持有，不用访问原路径或远端。
    pub(in crate::document) fn snapshot_intact(&self) -> bool {
        let original = &self.original;
        original.mirror.is_some()
            || self.decoded_from.is_some()
            || original
                .file
                .metadata()
                .is_ok_and(|m| m.len == original.size && m.modified == original.mtime)
    }

    /// 首段输入只允许交给仍由原路径指向的本机文档。除同一文件的截短和改写外，
    /// 还要防止文件被另一个同名文件原子替换。只在实际操作过首段时检查一次。
    pub(in crate::document) fn accepts_prefix(&self, path: &std::path::Path) -> bool {
        let original = &self.original;
        !winc_backend::is_remote(path)
            && original.mirror.is_none()
            && self.decoded_from.is_none()
            && original.file.metadata().is_ok_and(|m| {
                m.len == original.size
                    && m.modified == original.mtime
                    && original.version == Some((&m).into())
                    && winc_backend::fs::metadata(path).is_ok_and(|current| current == m)
            })
    }

    /// 原文件在打开之后是否被其他程序原地修改过，且不只是在末尾追加内容。
    ///
    /// 片段引用原文件中的字节，原文件变化后再保存会写出错误的内容。只在末尾追加（例如日志）
    /// 时，片段引用的部分没有变化，仍然可以写出；追加的内容不在文档中，保存后被文档的内容覆盖。
    /// 远端的原文：片段引用的是本机的副本，只有本进程能写，总是返回 `false`；远端的文件被修改
    /// 由文档的磁盘同步发现。
    pub fn original_changed(&self) -> bool {
        if self.original.mirror.is_some() {
            return false;
        }
        let (file, size, mtime) = match self.decoded_from.as_deref() {
            Some(raw) => (&raw.file, raw.size, raw.mtime),
            None => (&self.original.file, self.original.size, self.original.mtime),
        };
        let Ok(metadata) = file.metadata() else {
            return true;
        };
        if metadata.len == size && metadata.modified == mtime {
            return false;
        }
        metadata.len <= size
            || match self.decoded_from.as_deref() {
                Some(raw) => !tail_intact(&raw.file, 0, raw.size, &raw.tail),
                None => !self.original.tail_intact() || !self.original.head_intact(),
            }
    }

    pub(in crate::document) fn indexed_stamp(&self) -> (Option<Stamp>, u64) {
        (self.original.mtime, self.original.size)
    }
}

/// 原文件中某一行行首的位置记录。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Checkpoint {
    /// 行号（从 0 起）。
    pub(super) line: u64,
    /// 行首的字节偏移，相对于内容起点（不含 BOM）。
    pub(super) byte: u64,
    /// 行首的字符偏移（从 0 起）。
    pub(super) char: u64,
}

/// 远端文件在本机的副本：[`Original::file`] 指向副本，内容都从副本读取；远端的文件只用来核对
/// 原有的末尾、取回末尾追加的内容（见 `LargeText::grow`）。
pub(super) struct Mirror {
    /// 远端的文件。
    remote: Handle,
    /// 本机的副本，可写：取回的追加内容写在副本的同一位置。
    copy: Arc<std::fs::File>,
}

impl Mirror {
    /// 创建副本 `copy`（内容已与 `remote` 相同）对应的记录。
    pub(super) fn new(remote: Handle, copy: std::fs::File) -> Self {
        Self {
            remote,
            copy: Arc::new(copy),
        }
    }

    /// 取回远端文件字节偏移 `from..to` 的内容，写到副本的同一位置；应在后台线程调用。
    pub(super) fn fetch(&self, from: u64, to: u64) -> io::Result<()> {
        let mut buf = vec![0; CHUNK];
        let mut at = from;
        while at < to {
            let want = usize::try_from(to - at).map_or(buf.len(), |n| n.min(buf.len()));
            let n = self.remote.read_full(at, &mut buf[..want])?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            winc_backend::local::write_at(&self.copy, at, &buf[..n])?;
            at += n as u64;
        }
        Ok(())
    }

    fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            remote: self.remote.try_clone()?,
            copy: Arc::clone(&self.copy),
        })
    }
}

/// 磁盘上的原文件及其行索引。
pub(super) struct Original {
    pub(super) file: Handle,
    /// 原文在远端时，本机副本与远端文件的对应；`file` 指向副本。
    pub(super) mirror: Option<Mirror>,
    /// 文件开头是否有 UTF-8 BOM。
    pub(super) bom: bool,
    /// 内容在文件中的起点（字节偏移）：有 BOM 时跳过它。
    pub(super) base: u64,
    /// 建索引时文件的大小（字节），与 `mtime` 一起用于发现外部修改。
    pub(super) size: u64,
    /// 建索引时文件的修改时间。
    pub(super) mtime: Option<Stamp>,
    /// 建索引时的本机文件版本。底稿被保存替换后清空，旧片段仍可读取，但不能用于恢复。
    pub(super) version: Option<FileVersion>,
    /// 扫描到的内容字节数（不含 BOM）。
    pub(super) len: u64,
    /// 扫描到的内容字符数。
    pub(super) chars: u64,
    /// 扫描到的内容中的换行数（`\n` 的个数）。
    pub(super) newlines: u64,
    /// 末行的起始字节。追尾时直接从已确认的 UTF-8 末端接续，避免重读整行。
    pub(super) last_line_start: u64,
    /// 检查点，行号和字符偏移均升序。
    pub(super) checkpoints: Arc<Vec<Checkpoint>>,
    /// 超长行内部的位置记录，字符偏移升序；`line` 是所在行的行号。
    ///
    /// 检查点只设在行首，按字符位置查找时最多要从行首读到目标。超长行可达数 MB，
    /// 因此在行内每隔一个读取块（[`CHUNK`]）另记一处，查找时最多读一个读取块。
    pub(super) marks: Arc<Vec<Checkpoint>>,
    /// 内容是否全部是合法的 UTF-8。
    pub(super) utf8: bool,
    /// 内容中第一个换行是否为 `\r\n`。
    pub(super) crlf: bool,
    /// 最长一行的字节数（不含 `\n`）。
    pub(super) longest_line: u64,
    /// 建索引时内容开头的最多 4 KiB。
    ///
    /// `tail` 只能发现末尾未变，当文件被整个重写且新内容的末尾恰好与旧内容相同时，`tail`
    /// 仍然匹配，但行索引已经失效。同时核对开头可排除这种情况：整个重写后开头通常也不同；
    /// 文件大于 8 KiB 时开头和末尾合计覆盖 8 KiB，更难以同时伪造。
    pub(super) head: Vec<u8>,
    /// 建索引时内容末尾的最多 4 KiB。
    ///
    /// 发现外部修改时文件已经改变，`Original` 里只剩当时的行索引。`grow` 用这份记录确认
    /// 原有的末尾没有变动；重新读取文件得到的已是修改后的内容，无法用于比较。
    pub(super) tail: Arc<Vec<u8>>,
    /// 原文字符位置和行首位置共用 [`MEMO_CAP`] 项，见 [`Self::LINE_KEY`]。
    ///
    /// 原文的内容不变，这些位置就一直有效：末尾追加的内容不改变已有字符的位置。
    memo: Mutex<std::collections::BTreeMap<u64, (u64, u64)>>,
}

/// 没有新记录时保留与前台文档共享的索引。需要分离时一次分配到最终大小。
pub(super) fn extend_index(index: &mut Arc<Vec<Checkpoint>>, extra: Vec<Checkpoint>) {
    if extra.is_empty() {
        return;
    }
    if let Some(owned) = Arc::get_mut(index) {
        owned.extend(extra);
    } else {
        let mut joined = Vec::with_capacity(index.len() + extra.len());
        joined.extend_from_slice(index);
        joined.extend(extra);
        *index = Arc::new(joined);
    }
}

/// 一段内容的扫描结果。
///
/// 初次分段时行号和字符偏移相对于段首，追加时沿用原文坐标。字节偏移均不含 BOM。
pub(super) struct Segment {
    /// 对齐到 UTF-8 字符后的实际起点，可能仍在某一行中间。
    start: u64,
    /// 最后一次换行之后的字节位置；段内没有换行时为段首。
    pub(super) line_start: u64,
    pub(super) checkpoints: Vec<Checkpoint>,
    /// 超长行内部的位置记录，坐标的含义同 `checkpoints`。
    pub(super) marks: Vec<Checkpoint>,
    /// 段内换行数（个，`\n` 的个数）。
    pub(super) newlines: u64,
    /// 段内字符数（个，非法字节按一个字符计）。
    pub(super) chars: u64,
    /// 已扫描到的位置（字节偏移）。未读到计划终点时不交付索引。
    pub(super) end: u64,
    /// 段内内容是否全部是合法 UTF-8。
    pub(super) utf8: bool,
    /// 段内第一个换行是否为 `\r\n`；段内没有换行时为 `None`。
    pub(super) first_crlf: Option<bool>,
    /// 段内最长一行的字节数（字节，不含 `\n`）。
    pub(super) longest_line: u64,
}

impl Original {
    /// 复制结构体：另建一个指向同一文件的文件句柄，其余字段原样复制。
    pub(super) fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            file: self.file.try_clone()?,
            mirror: self.mirror.as_ref().map(Mirror::try_clone).transpose()?,
            checkpoints: self.checkpoints.clone(),
            marks: self.marks.clone(),
            head: self.head.clone(),
            tail: self.tail.clone(),
            memo: Mutex::default(),
            ..*self
        })
    }

    /// 低半区按字符偏移记（字节偏移，所在行号），高半区按行号记（行首字节、字符偏移）。
    /// 两类键分开，字符的前驱查找不能取到行首记录。超出各自范围的坐标不缓存。
    const LINE_KEY: u64 = 1 << 63;

    fn remember(&self, key: u64, position: (u64, u64)) {
        let mut memo = self.memo.lock().unwrap_or_else(PoisonError::into_inner);
        if memo.len() >= MEMO_CAP {
            memo.clear();
        }
        memo.insert(key, position);
    }

    /// 原文实际所在的文件：远端的原文是远端的文件，否则是 `file`。
    pub(super) fn source(&self) -> &Handle {
        self.mirror
            .as_ref()
            .map_or(&self.file, |mirror| &mirror.remote)
    }

    /// 原有内容的开头（最多 4 KiB）是否与建索引时记录的 `head` 相同；远端的原文与远端的文件
    /// 比较。
    ///
    /// 与 [`tail_intact`] 配合使用：仅核对末尾时，整体重写但末尾恰好相同的文件无法发现；
    /// 同时核对开头，可排除这种情况，避免对失效的行索引继续使用。
    pub(super) fn head_intact(&self) -> bool {
        let check = self.head.len();
        let mut now = vec![0; check];
        self.source()
            .read_full(self.base, &mut now)
            .is_ok_and(|n| n == check && now == self.head)
    }

    /// 原有内容的末尾（最多 4 KiB）是否与建索引时记录的 `tail` 相同；远端的原文与远端的文件
    /// 比较。
    ///
    /// 相同时认定原有内容没有变化，文件变长只是因为在末尾追加了内容。
    pub(super) fn tail_intact(&self) -> bool {
        tail_intact(self.source(), self.base, self.len, &self.tail)
    }

    /// 打开 `file` 并按 `workers` 个线程分段扫描并建立索引（实际线程数见 [`LargeText::open`]）。
    pub(super) fn open(
        file: Handle,
        metadata: Metadata,
        workers: u64,
        progress: Option<&ReadProgress>,
        first: Option<Vec<u8>>,
    ) -> io::Result<Self> {
        let mut first = first.unwrap_or_default();
        let sniffed = first.clone();
        let bom = if first.len() >= UTF8_BOM.len() {
            let bom = first.starts_with(&UTF8_BOM);
            if bom {
                first.drain(..UTF8_BOM.len());
            }
            bom
        } else {
            first.clear();
            let mut head = [0u8; 3];
            file.read_full(0, &mut head)? == 3 && head == UTF8_BOM
        };
        let base = if bom { 3 } else { 0 };

        let mut original = Original {
            file,
            mirror: None,
            bom,
            base,
            size: metadata.len,
            mtime: metadata.modified,
            version: Some((&metadata).into()),
            len: metadata.len.saturating_sub(base),
            chars: 0,
            newlines: 0,
            last_line_start: 0,
            checkpoints: Arc::default(),
            marks: Arc::default(),
            utf8: true,
            crlf: false,
            longest_line: 0,
            head: sniffed,
            tail: Arc::default(),
            memo: Mutex::default(),
        };
        original
            .index(workers, progress, first)
            .and_then(|()| verify_index_source(&metadata, &original.file.metadata()?))
            .inspect_err(|_| {
                if let Some(progress) = progress {
                    progress.invalidate_prefix();
                }
            })?;
        Ok(original)
    }

    /// 已接入的末尾是完整字符边界，只读取新字节。
    pub(super) fn scan_tail(&self, end: u64) -> io::Result<Segment> {
        scan_segment(
            &self.file,
            self.base,
            self.len..end,
            end,
            CheckpointStride::for_len(end),
            ScanControl {
                resume: Some(self),
                ..Default::default()
            },
            &ScanBuffers::default(),
        )
    }

    /// 并行读盘前只补齐首屏，预览自行校验字符边界，正文扫描照常校验全文并计入进度。
    fn prepare_first(&self, first: &mut Vec<u8>, progress: &ReadProgress) -> io::Result<()> {
        let end = self
            .len
            .min(crate::document::progress::PREVIEW_BYTES as u64) as usize;
        let from = first.len().min(end);
        first.resize(end, 0);
        if self
            .file
            .read_full(self.base + from as u64, &mut first[from..])?
            != end - from
        {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        progress.index_prefix(first);
        Ok(())
    }

    /// 较大文件让每个线程按需领取多段，避免某个线程较慢时其他线程过早空闲。
    fn index(
        &mut self,
        workers: u64,
        progress: Option<&ReadProgress>,
        mut first: Vec<u8>,
    ) -> io::Result<()> {
        if let Some(progress) = progress {
            if progress.is_cancelled() {
                return Err(crate::document::progress::cancelled());
            }
            // 正文以 BOM 之后为起点，读取进度则包括已读到的 BOM。
            if self.base > 0 {
                progress.add(self.base);
            }
            if !first.is_empty() {
                self.prepare_first(&mut first, progress)?;
            }
        }
        // 正文按整块分派。仅末段可能有不足一块的尾数，避免大小略过整倍数时
        // 每一段都为了少量剩余字节额外读一次。分界处仍回看最多三个字节。
        let (base, len) = (self.base, self.len);
        let plan = ScanPlan::new(len, workers);
        let file = self.file.try_clone()?;
        let buffers = ScanBuffers {
            prepared: first,
            ..ScanBuffers::default()
        };
        let stride = CheckpointStride::for_len(len);
        let scanning = progress.cloned();
        let segments =
            crate::background::try_split_index(plan.parts, workers as usize, move |i, failed| {
                scan_segment(
                    &file,
                    base,
                    plan.range(i),
                    len,
                    stride,
                    ScanControl {
                        progress: scanning.as_ref(),
                        failed: Some(failed),
                        resume: None,
                    },
                    &buffers,
                )
            })?;

        if progress.is_some_and(ReadProgress::is_cancelled) {
            return Err(crate::document::progress::cancelled());
        }
        // 第一段的坐标已经是全文坐标。直接接管其缓冲，单段索引不再分配一份等大的副本。
        // 多段时只为剩余的实际记录预留空间，依次合入并释放分段缓冲。
        self.crlf = segments.iter().find_map(|s| s.first_crlf).unwrap_or(false);
        let mut segments = segments.into_iter();
        let first = segments.next().ok_or(io::ErrorKind::InvalidData)?;
        if first.start != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let (mut checkpoints, mut marks) = (first.checkpoints, first.marks);
        let rest = segments.as_slice();
        checkpoints.reserve_exact(rest.iter().map(|s| s.checkpoints.len()).sum());
        marks.reserve_exact(rest.iter().map(|s| s.marks.len()).sum());
        let (mut line, mut char) = (first.newlines, first.chars);
        let (mut end, mut line_start) = (first.end, first.line_start);
        self.utf8 = first.utf8;
        self.longest_line = first.longest_line;
        for segment in segments {
            if segment.start != end {
                return Err(io::ErrorKind::InvalidData.into());
            }
            // 非首段的首个检查点一定在第一个换行之后。没有换行的段继续沿用上段的行首。
            let first_end = segment
                .checkpoints
                .first()
                .map_or(segment.end, |c| c.byte - 1);
            self.longest_line = self.longest_line.max(first_end - line_start);
            if segment.newlines > 0 {
                line_start = segment.line_start;
            }
            end = segment.end;
            let shift = |c: &Checkpoint| Checkpoint {
                line: line + c.line,
                byte: c.byte,
                char: char + c.char,
            };
            checkpoints.extend(segment.checkpoints.iter().map(shift));
            marks.extend(segment.marks.iter().map(shift));
            line += segment.newlines;
            char += segment.chars;
            self.utf8 &= segment.utf8;
            self.longest_line = self.longest_line.max(segment.longest_line);
        }

        checkpoints.shrink_to_fit();
        marks.shrink_to_fit();
        self.checkpoints = Arc::new(checkpoints);
        self.marks = Arc::new(marks);
        if end != self.len {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        // 在原有首尾核对中一并复核探测时读出的字节（含 BOM），不另发一次小读。
        // 此后只留下正文首尾各至多 4 KiB，供 `grow` 与文件当前的内容比较。
        let check = self.len.min(4 << 10) as usize;
        let start = self.base as usize;
        let mut head = vec![0; (start + check).max(self.head.len())];
        let mut tail = vec![0; check];
        if self.file.read_full(0, &mut head)? != head.len()
            || self
                .file
                .read_full(self.base + self.len - check as u64, &mut tail)?
                != check
        {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if !head.starts_with(&self.head) {
            return Err(io::Error::other(t!("editor-original-changed")));
        }
        head.copy_within(start..start + check, 0);
        head.truncate(check);
        self.head = head;
        self.tail = Arc::new(tail);
        self.last_line_start = line_start;
        self.newlines = line;
        self.chars = char;
        Ok(())
    }

    /// 读取内容中从 `offset`（字节偏移）开始的字节，不超过建索引时的长度；返回读到的字节数。
    ///
    /// 读取出错时按已到达末尾处理，返回 0。
    pub(super) fn read(&self, offset: u64, buf: &mut [u8]) -> usize {
        let available = self.len.saturating_sub(offset).min(buf.len() as u64) as usize;
        self.file
            .read_full(self.base + offset, &mut buf[..available])
            .unwrap_or(0)
    }

    /// 从 `offset` 读取一块，末尾被截断的多字节字符不计入返回的切片；到达末尾时返回空切片。
    pub(super) fn read_aligned<'b>(&self, offset: u64, buf: &'b mut [u8]) -> &'b [u8] {
        let n = self.read(offset, buf);
        let take = if n < buf.len() {
            n
        } else {
            complete_prefix(&buf[..n]).max(1)
        };
        &buf[..take]
    }

    /// 返回满足 `before` 的最后一个检查点；没有满足条件的检查点时返回第一个检查点。
    fn checkpoint_by(&self, before: impl Fn(&Checkpoint) -> bool) -> Checkpoint {
        self.checkpoints[self.checkpoints.partition_point(before).saturating_sub(1)]
    }

    /// 返回第 `line` 行（从 0 起）行首的（字节偏移，字符偏移）；`line` 超出时取最后一行。
    pub(super) fn locate_line(&self, line: u64) -> (u64, u64) {
        let line = line.min(self.newlines);
        let mut at = self.checkpoint_by(|c| c.line <= line);
        // 超长行的下一行行首恰好有检查点，无需读取；逐行跳过超长行时每行都会执行此分支。
        if at.line == line {
            return (at.byte, at.char);
        }
        // 连续输入使片段和行内容变化，但定位这一行仍在查找原文中同一个换行符。
        // 只保存原文坐标，片段内与当前文档的偏移仍由调用方每次重新计算。
        let key = Self::LINE_KEY.checked_add(line);
        if let Some(key) = key
            && let Some(&position) = self
                .memo
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&key)
        {
            return position;
        }
        let mut buf = [0u8; PROBE];

        while at.line < line {
            let chunk = self.read_aligned(at.byte, &mut buf);

            // 文件被截短，读不到足够的行。
            if chunk.is_empty() {
                break;
            }

            let need = (line - at.line) as usize;

            match memchr::memchr_iter(b'\n', chunk).nth(need - 1) {
                Some(i) => {
                    at = Checkpoint {
                        line,
                        byte: at.byte + i as u64 + 1,
                        char: at.char + char_count(&chunk[..=i]),
                    };
                }
                None => {
                    at.line += memchr::memchr_iter(b'\n', chunk).count() as u64;
                    at.char += char_count(chunk);
                    at.byte += chunk.len() as u64;
                }
            }
        }

        // 未找到目标换行符时可能是文件被截短或发生了读错误，不得复用这次结果。
        if at.line == line
            && let Some(key) = key
        {
            self.remember(key, (at.byte, at.char));
        }
        (at.byte, at.char)
    }

    /// 返回第 `char` 个字符的（字节偏移，所在行号）；`char` 超出时取末尾。
    pub(super) fn locate_char(&self, char: u64) -> (u64, u64) {
        let (byte, line, _) = self.locate_checked(char);
        (byte, line)
    }

    /// 第三项表示确实到达目标。恢复增量备份时，禁止把短读当作有效的片段边界。
    pub(super) fn locate_checked(&self, char: u64) -> (u64, u64, bool) {
        let char = char.min(self.chars);
        let mut at = self.checkpoint_by(|c| c.char <= char);
        // 目标在超长行内部时，从行内最近的位置记录开始读。
        let i = self.marks.partition_point(|m| m.char <= char);
        if let Some(mark) = i.checked_sub(1).map(|i| self.marks[i])
            && mark.byte > at.byte
        {
            at = mark;
        }
        if at.char == char {
            return (at.byte, at.line, true);
        }
        // 记住的位置比检查点更近时从它开始；每帧换算同样的位置，往往正好命中。
        let near = (self.memo.lock().unwrap_or_else(PoisonError::into_inner))
            .range(..=char.min(Self::LINE_KEY - 1))
            .next_back()
            .map(|(&char, &(byte, line))| Checkpoint { line, byte, char });
        if let Some(near) = near.filter(|near| near.byte > at.byte) {
            if near.char == char {
                return (near.byte, near.line, true);
            }
            at = near;
        }
        let mut buf = [0u8; PROBE];

        while at.char < char {
            let need = usize::try_from(char - at.char).unwrap_or(usize::MAX);
            // 目标通常离检查点不远：只读装得下这些字符的字节，不必读满整块再校验。
            let want = need.saturating_mul(4).clamp(MIN_LOCATE_READ, PROBE);
            let chunk = self.read_aligned(at.byte, &mut buf[..want]);

            if chunk.is_empty() {
                break;
            }

            let (take, chars) = take_chars(chunk, need);

            at.line += memchr::memchr_iter(b'\n', &chunk[..take]).count() as u64;
            at.char += chars as u64;
            at.byte += take as u64;
        }

        // 文件被截短而没有到达目标时，位置不可靠，不记。
        if at.char == char && char < Self::LINE_KEY {
            self.remember(char, (at.byte, at.line));
        }
        (at.byte, at.line, at.char == char)
    }
}

/// 检查原文末尾是否与打开时相同。转码副本的字节位置不同，要核对原文的字节。
pub(super) fn tail_intact(file: &Handle, base: u64, len: u64, tail: &[u8]) -> bool {
    let check = len.min(4 << 10);
    let mut now = vec![0; check as usize];
    file.read_full(base + len - check, &mut now)
        .is_ok_and(|n| n == now.len() && now == tail)
}

/// 检查点步长：4 GiB 以内保持默认 4 KiB / 64 KiB，超大文件按大小自适应放大，
/// 把检查点内存控制在约 24 MiB 以内（1M 条 × 24 B）。
#[derive(Debug, Clone, Copy)]
struct CheckpointStride {
    min_bytes: u64,
    max_bytes: u64,
}

impl CheckpointStride {
    fn for_len(len: u64) -> Self {
        const MAX_CHECKPOINTS: u64 = 1 << 20;
        let min_bytes = (len / MAX_CHECKPOINTS).max(CHECKPOINT_MIN_BYTES);
        let max_bytes = min_bytes.saturating_mul(16).max(CHECKPOINT_BYTES);
        Self {
            min_bytes,
            max_bytes,
        }
    }
}

/// 按完整的读取块分派。先连续读较大的段，最后几轮把任务细分到单块，
/// 使空闲的线程仍可接手剩余工作。只有末段可能有不足一块的尾数。
pub(super) struct ScanPlan {
    len: u64,
    pub(super) parts: usize,
    /// 前 `wide` 段各占 `BATCH` 份，余段各占一份。
    wide: usize,
}

impl ScanPlan {
    // 1 MiB 一读，正常每 8 MiB 给小文件和其他窗口一次调度机会。
    const BATCH: usize = 8;

    pub(super) fn new(len: u64, workers: u64) -> Self {
        const MAX_PARTS: usize = 1024;
        let workers = workers.clamp(1, MAX_WORKERS as u64) as usize;
        let blocks = len.div_ceil(SCAN_CHUNK as u64);
        // 末尾最多保留每个执行者一批，按单块领取，避免最后一批拖住所有执行者。
        // 每批拆分多占 BATCH - 1 个名额，先从上限中预留，超大文件再按比例放大每份。
        let max_units = (MAX_PARTS - workers * (Self::BATCH - 1)) * Self::BATCH;
        let units = if workers == 1 {
            1
        } else {
            blocks.clamp(1, max_units as u64) as usize
        };
        let wide = units
            .saturating_sub(workers * Self::BATCH)
            .div_ceil(Self::BATCH);
        let parts = units - wide * (Self::BATCH - 1);
        Self { len, parts, wide }
    }

    pub(super) fn range(&self, part: usize) -> std::ops::Range<u64> {
        let units = |i: usize| (i + (Self::BATCH - 1) * i.min(self.wide)) as u64;
        let n = units(self.parts);
        let chunk = SCAN_CHUNK as u64;
        let blocks = self.len.div_ceil(chunk);
        let at = |part: usize| {
            let i = units(part);
            if i == n {
                self.len
            } else {
                // 先做除法防止超大文件乘法溢出。多出的整块均匀分配，尾数始终在最后。
                (blocks / n * i + ((blocks % n) * i).div_ceil(n)) * chunk
            }
        };
        at(part)..at(part + 1)
    }
}

/// 同一次索引的各段复用读缓冲。锁只保护空闲列表，读取和扫描都在锁外。
/// 一个执行者同时最多持有一个缓冲，索引结束即释放，不跨文件或常驻在线程池中。
#[derive(Default)]
struct ScanBuffers {
    prepared: Vec<u8>,
    spare: Mutex<Vec<Vec<u8>>>,
}

/// 同批其他段失败时，下一块不再读盘。独立追尾没有同批任务。
#[derive(Default)]
struct ScanControl<'a> {
    progress: Option<&'a ReadProgress>,
    failed: Option<&'a std::sync::atomic::AtomicBool>,
    resume: Option<&'a Original>,
}

impl ScanControl<'_> {
    fn check(&self) -> io::Result<()> {
        if self
            .failed
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
            || self.progress.is_some_and(ReadProgress::is_cancelled)
        {
            return Err(crate::document::progress::cancelled());
        }
        Ok(())
    }
}

/// 扫描截至 `end` 的一段 `part`。追尾时按之前的行号、字符位置和换行风格接续。
/// 相邻段各自根据分界前的三个字节对齐，横跨分界的字符由后一段计入。
fn scan_segment(
    file: &Handle,
    base: u64,
    part: std::ops::Range<u64>,
    end: u64,
    stride: CheckpointStride,
    control: ScanControl<'_>,
    buffers: &ScanBuffers,
) -> io::Result<Segment> {
    control.check()?;
    // 回看字节随第一块一起读，不另发小读请求。读缓冲末尾的不完整字符留给下一次读取。
    const OVERLAP: usize = 3;
    let resume = control.resume;
    let first = part.start == 0 || resume.is_some();
    let overlap = if first { 0 } else { OVERLAP };
    let prepared = &buffers.prepared;
    let spare = buffers
        .spare
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pop();
    let mut buf = spare.unwrap_or_else(|| {
        // 分段缓冲可由任意后续任务复用。只有独立追加时才按新增字节缩小。
        let len = if resume.is_some() {
            (end - part.start).min(SCAN_CHUNK as u64) as usize
        } else {
            SCAN_CHUNK
        };
        vec![0; len + OVERLAP]
    });
    let mut pos = part.start - overlap as u64;
    let mut carry = 0;
    let mut ends_cr = false;
    let mut last = Checkpoint {
        line: 0,
        byte: part.start,
        char: 0,
    };
    let mut segment = Segment {
        start: part.start,
        line_start: part.start,
        checkpoints: Vec::with_capacity(((part.end - part.start) / stride.min_bytes) as usize + 1),
        marks: Vec::new(),
        newlines: 0,
        chars: 0,
        end: part.start,
        utf8: true,
        first_crlf: None,
        longest_line: 0,
    };
    if let Some(old) = resume {
        ends_cr = old.tail.last() == Some(&b'\r');
        last = *old.checkpoints.last().unwrap();
        segment.line_start = old.last_line_start;
        segment.newlines = old.newlines;
        segment.chars = old.chars;
    } else if first {
        segment.checkpoints.push(last);
    }
    let prior_mark = resume
        .and_then(|old| old.marks.last())
        .map_or(0, |m| m.byte);
    while pos < part.end {
        control.check()?;
        let prefix = if pos < part.start { overlap } else { 0 };
        let want = (part.end - pos).min((SCAN_CHUNK + prefix) as u64) as usize;
        let n = carry + want;
        // 首段首块中已读出的部分只参加扫描，不再次请求磁盘。
        let cached = if pos == 0 {
            prepared.len().min(want)
        } else {
            0
        };
        if cached != 0 {
            buf[..cached].copy_from_slice(&prepared[..cached]);
        }
        if file.read_full(base + pos + cached as u64, &mut buf[carry + cached..n])? != want - cached
        {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut done = complete_prefix(&buf[..prefix]);
        if prefix != 0 {
            segment.start = pos + done as u64;
            segment.line_start = segment.start;
            segment.end = segment.start;
            last.byte = segment.start;
            ends_cr = buf[..done].last() == Some(&b'\r');
        }
        pos += want as u64;
        let before = segment.end;
        while done < n {
            let size = (n - done).min(CHUNK);
            // 只有全文末尾的不完整字符按非法 UTF-8 处理。
            let take = if pos == end && done + size == n {
                size
            } else {
                complete_prefix(&buf[done..done + size])
            };
            if take == 0 {
                break;
            }
            let chunk = &buf[done..done + take];
            done += take;
            // 全是 ASCII 的块字符数等于字节数，不必逐字节数。
            let ascii = chunk.is_ascii();
            // 复用编码库针对长片段的向量化校验。非法片段仍按有损解码统计字符。
            let valid = ascii || encoding_rs::Encoding::utf8_valid_up_to(chunk) == chunk.len();
            let count = |bytes: &[u8]| {
                if ascii {
                    bytes.len() as u64
                } else if valid {
                    count_valid(bytes)
                } else {
                    char_count(bytes)
                }
            };
            let mut counted = 0;
            segment.utf8 &= valid;

            for i in memchr::memchr_iter(b'\n', chunk) {
                let at = segment.end + i as u64;
                if segment.first_crlf.is_none() {
                    segment.first_crlf = Some(if i == 0 {
                        ends_cr
                    } else {
                        chunk[i - 1] == b'\r'
                    });
                }
                segment.longest_line = segment.longest_line.max(at - segment.line_start);
                segment.newlines += 1;
                segment.line_start = at + 1;

                let bytes = segment.line_start - last.byte;
                if (!first && segment.checkpoints.is_empty())
                    || (segment.newlines - last.line >= CHECKPOINT_LINES
                        && bytes >= stride.min_bytes)
                    || bytes >= stride.max_bytes
                {
                    segment.chars += count(&chunk[counted..=i]);
                    counted = i + 1;
                    last = Checkpoint {
                        line: segment.newlines,
                        byte: segment.line_start,
                        char: segment.chars,
                    };
                    segment.checkpoints.push(last);
                }
            }

            ends_cr = chunk.last() == Some(&b'\r');
            segment.chars += count(&chunk[counted..]);
            segment.end += take as u64;
            if !valid && let Some(progress) = control.progress {
                progress.invalidate_prefix();
            }

            // 块尾位于一行中间，且距这一行最近的记录已超过 `stride.max_bytes`：在块尾记录位置。
            let recorded = segment
                .marks
                .last()
                .map_or(prior_mark, |m| m.byte)
                .max(last.byte);
            if segment.end > segment.line_start && segment.end - recorded >= stride.max_bytes {
                segment.marks.push(Checkpoint {
                    line: segment.newlines,
                    byte: segment.end,
                    char: segment.chars,
                });
            }
        }
        // 只在处理完一次读取后更新共用进度，跨块字符仍计入实际扫描它的那一块。
        if let Some(progress) = control.progress {
            progress.add(segment.end - before);
        }
        carry = n - done;
        buf.copy_within(done..n, 0);
    }

    buffers
        .spare
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(buf);
    segment.longest_line = segment.longest_line.max(segment.end - segment.line_start);
    Ok(segment)
}
