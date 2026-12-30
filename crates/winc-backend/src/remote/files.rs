//! 连接上的文件操作：元数据、读取、目录、写入、重命名、复制、删除和保存。

use std::path::PathBuf;

use super::*;

/// 发布请求可能已经到达，未收到可信结果。区分上传中断与发布回执丢失，
/// 同时保留原有 I/O 错误种类。
#[derive(Debug)]
struct Unconfirmed(io::Error);

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for Unconfirmed {}

fn unconfirmed(error: io::Error) -> SaveError {
    io::Error::new(error.kind(), Unconfirmed(error)).into()
}

/// 远端保存是否已请求发布但无法确认结果。此时不能自动再次写入。
pub fn save_unconfirmed(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|e| e.is::<Unconfirmed>())
}

/// 一次往返最多查询文件信息的路径数（个）。
///
/// 一项文件信息的应答不足 128 字节（错误时是一句英文的原因），4096 项合计不超过 512 KiB，
/// 在一帧的上限（`wire::MAX_FRAME`，约 1 MiB）以内。
const METADATA_BATCH: usize = 4096;

/// 单独 READ 及 BATCH 内嵌 READ 的末帧格式相同。
pub(super) fn read_tail(payload: &[u8]) -> io::Result<(&[u8], bool)> {
    let mut reply = Reader::new(payload);
    let bytes = reply.bytes()?;
    let end = match reply.u8()? {
        0 => false,
        1 => true,
        _ => return Err(wire::invalid("invalid end of file flag")),
    };
    reply.finish()?;
    Ok((bytes, end))
}

/// READ 两种入口共用相同的分段长度与末帧校验。额度按本次实际请求长度计算。
pub(super) fn read_response(
    len: u32,
    mut receive: impl FnMut() -> io::Result<Frame>,
) -> io::Result<(Vec<u8>, bool)> {
    let mut data = Vec::new();
    loop {
        let frame = receive()?;
        let last = frame.kind != kind::CHUNK;
        let payload = if last { finish(frame)? } else { frame.payload };
        let (part, end) = if last {
            read_tail(&payload)?
        } else {
            (payload.as_slice(), false)
        };
        if part.len() > len as usize - data.len() {
            return Err(wire::invalid("read returned more than requested"));
        }
        if !last && part.is_empty() {
            return Err(wire::invalid("empty read chunk"));
        }
        if !last && data.is_empty() {
            data.reserve_exact(len as usize);
        }
        data.extend_from_slice(part);
        if last {
            if data.is_empty() && !end && len != 0 {
                return Err(wire::invalid("empty read before the end"));
            }
            return Ok((data, end));
        }
    }
}

impl Connection {
    /// 取若干远端路径的文件信息，结果与 `paths` 的顺序对应，`follow` 为是否跟随符号链接。
    ///
    /// 每 [`METADATA_BATCH`] 个路径一次往返：各应答合计不能超过一帧。
    pub(crate) fn metadata_many(
        &self,
        paths: &[&[u8]],
        follow: bool,
    ) -> io::Result<Vec<io::Result<Metadata>>> {
        let kind = if follow {
            kind::METADATA
        } else {
            kind::SYMLINK_METADATA
        };
        let mut found = Vec::with_capacity(paths.len());
        for paths in paths.chunks(METADATA_BATCH) {
            let requests: Vec<(u8, Vec<u8>)> = (paths.iter())
                .map(|path| (kind, Writer::default().bytes(path).finish()))
                .collect();
            let replies = self.batch(&requests)?;
            found.extend(
                replies
                    .into_iter()
                    .map(|reply| reply.and_then(|bytes| wire::metadata_reply(&bytes))),
            );
        }
        Ok(found)
    }

    /// 在同一文件句柄上取得文件信息与首段内容，后续读取沿用解析后的路径。
    pub(crate) fn open(&self, path: &[u8], len: u32) -> io::Result<(Metadata, Vec<u8>, Vec<u8>)> {
        self.open_with_cancel(path, len, None)
    }

    pub(crate) fn open_with_cancel(
        &self,
        path: &[u8],
        len: u32,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> io::Result<(Metadata, Vec<u8>, Vec<u8>)> {
        let payload = Writer::default().bytes(path).u32(len).finish();
        let _slot = self.link.admit_read(len, true, None, cancelled)?;
        let (id, replies) = self.link.submit(kind::OPEN, payload, None, cancelled)?;
        let reply = session::wait_reply(&replies, None, cancelled)
            .and_then(finish)
            .inspect_err(|_| {
                self.link.forget(id);
            })?;
        Self::opened(&reply, len)
    }

    fn opened(reply: &[u8], len: u32) -> io::Result<(Metadata, Vec<u8>, Vec<u8>)> {
        let mut input = Reader::new(reply);
        let metadata = wire::read_metadata(&mut input)?;
        let real = wire::absolute_path(input.bytes()?)?.to_vec();
        let data = input.bytes()?.to_vec();
        input.finish()?;
        if data.len() > len as usize {
            return Err(wire::invalid("invalid open reply"));
        }
        Ok((metadata, real, data))
    }

    /// 取远端路径 `path` 的文件信息；`follow` 为真时跟随符号链接。
    pub(crate) fn metadata(&self, path: &[u8], follow: bool) -> io::Result<Metadata> {
        let request = if follow {
            kind::METADATA
        } else {
            kind::SYMLINK_METADATA
        };
        let reply = self.request(request, &Writer::default().bytes(path).finish())?;
        wire::metadata_reply(&reply)
    }

    /// 列出远端目录 `path`，返回各项的名字（远端的原始字节）和种类。
    pub(crate) fn read_dir(&self, path: &[u8]) -> io::Result<Vec<(Vec<u8>, Kind)>> {
        let request = Writer::default().bytes(path).finish();
        let (_, replies) = self.link.send(kind::READ_DIR, &request)?;
        let mut entries = Vec::new();
        // 目录项分批到达，最后一帧是空的应答或错误。
        loop {
            let Ok(frame) = replies.recv() else {
                return Err(unavailable(Unavailable::Lost));
            };
            if frame.kind != kind::CHUNK {
                Reader::new(&finish(frame)?).finish()?;
                return Ok(entries);
            }
            let mut batch = Reader::new(&frame.payload);
            for _ in 0..batch.u32()? {
                let kind = wire::read_kind(batch.u8()?)?;
                let name = batch.bytes()?;
                // 名字来自对端：含 `/`、为空或是 `.`、`..` 的名字拼进路径后会指向别处，不接受。
                if name.is_empty() || name.contains(&b'/') || name == b"." || name == b".." {
                    return Err(wire::invalid("invalid entry name"));
                }
                entries.push((name.to_vec(), kind));
            }
            batch.finish()?;
        }
    }

    /// 读取远端文件 `path` 从 `offset` 起至多 `len` 字节（不超过 [`wire::MAX_READ`]），返回数据和
    /// 是否已到文件末尾。
    pub(crate) fn read_range(
        &self,
        path: &[u8],
        offset: u64,
        len: u32,
    ) -> io::Result<(Vec<u8>, bool)> {
        self.read_range_with_cancel(path, offset, len, None)
    }

    pub(crate) fn read_range_with_cancel(
        &self,
        path: &[u8],
        offset: u64,
        len: u32,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> io::Result<(Vec<u8>, bool)> {
        let len = len.min(wire::MAX_READ);
        let request = Writer::default().bytes(path).u64(offset).u32(len).finish();
        let _slot = self.link.admit_read(len, false, None, cancelled)?;
        let (id, replies) = self.link.submit(kind::READ, request, None, cancelled)?;
        read_response(len, || session::wait_reply(&replies, None, cancelled)).inspect_err(|_| {
            // 出错的分段后面不一定还有末帧，不能让本次请求留在等待表里。
            self.link.forget(id);
        })
    }

    /// 读取远端文件 `path` 的全部内容，按 [`wire::MAX_READ`] 分块请求。
    pub(crate) fn read(&self, path: &[u8]) -> io::Result<Vec<u8>> {
        let mut content = Vec::new();
        loop {
            let (data, end) = self.read_range(path, content.len() as u64, wire::MAX_READ)?;
            content.extend_from_slice(&data);
            if end {
                return Ok(content);
            }
        }
    }

    /// 读取远端符号链接 `path` 的目标，返回其原始字节。
    pub(crate) fn read_link(&self, path: &[u8]) -> io::Result<Vec<u8>> {
        let reply = self.request(kind::READ_LINK, &Writer::default().bytes(path).finish())?;
        let mut reply = Reader::new(&reply);
        let target = reply.bytes()?.to_vec();
        reply.finish()?;
        Ok(target)
    }

    /// 创建远端目录 `path`；`all` 为真时连同各级上级目录。
    pub(crate) fn create_dir(&self, path: &[u8], all: bool) -> io::Result<()> {
        let payload = Writer::default().bytes(path).flag(all).finish();
        self.command(kind::CREATE_DIR, payload)
    }

    /// 新建远端文件 `path` 并写入 `contents`，已有条目时不覆盖。
    pub(crate) fn create_new(&self, path: &[u8], contents: &[u8]) -> io::Result<()> {
        let payload = Writer::default().bytes(path).bytes(contents).finish();
        self.command(kind::CREATE_NEW, payload)
    }

    /// 把 `contents` 覆盖写入远端文件 `path`。
    pub(crate) fn write(&self, path: &[u8], contents: &[u8]) -> io::Result<()> {
        let payload = Writer::default().bytes(path).bytes(contents).finish();
        self.command(kind::WRITE, payload)
    }

    /// 把远端的 `from` 改名为 `to`。
    pub(crate) fn rename(&self, from: &[u8], to: &[u8]) -> io::Result<()> {
        self.command(
            kind::RENAME,
            Writer::default().bytes(from).bytes(to).finish(),
        )
    }

    /// 文件树改名。把改名前的版本、改名和新路径的核实放进同一请求，不额外往返。
    /// 元数据不可用时保留改名结果，不更新打开的文档所信任的版本。
    pub(crate) fn rename_entry(
        &self,
        from: &[u8],
        to: &[u8],
        moved: &mut crate::fs::Destination,
        resolve: bool,
    ) -> io::Result<()> {
        let replies = self.batch(&[
            (
                kind::SYMLINK_METADATA,
                Writer::default().bytes(from).finish(),
            ),
            (
                kind::RENAME,
                Writer::default().bytes(from).bytes(to).finish(),
            ),
            (kind::OPEN, Writer::default().bytes(to).u32(0).finish()),
        ])?;
        let [before, renamed, after] = replies
            .try_into()
            .map_err(|_| wire::invalid("invalid batch"))?;
        Reader::new(&renamed?).finish()?;
        if let Ok((metadata, real, _)) = after.and_then(|reply| Self::opened(&reply, 0))
            && (resolve || metadata.is_file())
            && let Some(at) = crate::locate(&moved.path)
        {
            let before = before.and_then(|reply| wire::metadata_reply(&reply)).ok();
            moved.record(before, crate::virtual_path(&at.target, &real), metadata);
        }
        Ok(())
    }

    /// 把远端文件 `from` 复制到 `to`，返回复制的字节数。
    pub(crate) fn copy(&self, from: &[u8], to: &[u8]) -> io::Result<u64> {
        let payload = Writer::default().bytes(from).bytes(to).finish();
        let reply = self.request(kind::COPY, &payload)?;
        let mut reply = Reader::new(&reply);
        let copied = reply.u64()?;
        reply.finish()?;
        Ok(copied)
    }

    /// 把远端的符号链接 `from` 复制为指向同一目标的链接 `to`。
    pub(crate) fn copy_symlink(&self, from: &[u8], to: &[u8]) -> io::Result<()> {
        let payload = Writer::default().bytes(from).bytes(to).finish();
        self.command(kind::COPY_SYMLINK, payload)
    }

    /// 把远端文件 `path` 的权限位设为 `mode`。
    pub(crate) fn set_mode(&self, path: &[u8], mode: u32) -> io::Result<()> {
        if self.host.is_windows() {
            return Ok(());
        }
        let payload = Writer::default().bytes(path).u32(mode).finish();
        self.command(kind::SET_MODE, payload)
    }

    /// 在远端创建指向 `target` 的符号链接 `link`。
    pub(crate) fn symlink(&self, target: &[u8], link: &[u8]) -> io::Result<()> {
        let payload = Writer::default().bytes(target).bytes(link).finish();
        self.command(kind::SYMLINK, payload)
    }

    /// 删除远端文件 `path`。
    pub(crate) fn remove_file(&self, path: &[u8]) -> io::Result<()> {
        self.command(kind::REMOVE_FILE, Writer::default().bytes(path).finish())
    }

    /// 删除远端的 `path`：目录连同其中的全部内容。
    pub(crate) fn remove_all(&self, path: &[u8]) -> io::Result<()> {
        self.command(kind::REMOVE_ALL, Writer::default().bytes(path).finish())
    }

    /// 使用已经选定的连接发布，不能在保存过程中按别名重新选择主机。
    pub(crate) fn save_resolved(
        &self,
        at: &crate::Location,
        options: &crate::fs::SaveOptions<'_>,
        write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> Result<(Metadata, Option<PathBuf>), SaveError> {
        if cfg!(unix) && options.private {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "private save requires a local file",
            )
            .into());
        }
        let (metadata, real) = self.save(&at.path, options, write)?;
        Ok((metadata, Some(crate::virtual_path(&at.target, &real))))
    }

    /// 把 `write` 写出的内容保存到远端文件 `path`，返回写入后的文件信息。
    ///
    /// 内容边写边分段发出，对端收齐后按 [`fs::save`](crate::fs::save) 的流程写入。`write` 失败时
    /// 通知对端丢弃已收到的内容，目标文件不变。
    pub(crate) fn save(
        &self,
        path: &[u8],
        options: &crate::fs::SaveOptions<'_>,
        write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> Result<(Metadata, Vec<u8>), SaveError> {
        let begin = Writer::default()
            .bytes(path)
            .flag(options.bom)
            .flag(options.in_memory)
            .finish();
        let (id, replies) = self.link.send(kind::SAVE_BEGIN, &begin)?;
        let mut upload = Upload {
            link: &self.link,
            id,
            pending: Vec::new(),
            replies: &replies,
            bytes: 0,
            outstanding: 0,
        };
        if let Err(error) = write(&mut upload).and_then(|()| upload.flush()) {
            self.link.forget(id);
            self.link.cancel(id);
            return Err(error.into());
        }
        let end = wire::write_expected(Writer::default().u8(kind::SAVE_RESOLVED), options.expected);
        self.link
            .write(kind::SAVE_END, id, &end.finish())
            .map_err(|e| {
                self.link.forget(id);
                unconfirmed(e)
            })?;
        let reply = match replies.recv_timeout(STALL) {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let waiting = || (self.link.waiting.lock()).unwrap_or_else(PoisonError::into_inner);
                waiting().overdue += 1;
                let reply = replies.recv();
                waiting().overdue -= 1;
                reply.ok()
            }
            reply => reply.ok(),
        };
        let frame = reply.ok_or_else(|| unconfirmed(unavailable(Unavailable::Lost)))?;
        // 服务端明确拒绝写入时保留原错误。协议损坏、发布后目标无法核对时结果未知。
        let reply = finish(frame).map_err(|e| {
            self.link.forget(id);
            if e.kind() == io::ErrorKind::InvalidData {
                unconfirmed(e)
            } else {
                SaveError::Io(e)
            }
        })?;
        let expected_len = upload.bytes + if options.bom { 3 } else { 0 };
        Self::saved(&reply, expected_len).map_err(|e| match e {
            SaveError::Io(e) => unconfirmed(e),
            other => other,
        })
    }

    fn saved(reply: &[u8], expected_len: u64) -> Result<(Metadata, Vec<u8>), SaveError> {
        let mut reply = Reader::new(reply);
        match reply.u8()? {
            kind::SAVED => {
                let metadata = wire::read_written(&mut reply, expected_len)?;
                let path = wire::absolute_path(reply.bytes()?)?;
                reply.finish()?;
                Ok((metadata, path.to_vec()))
            }
            reason => {
                reply.finish()?;
                Err(match reason {
                    kind::SAVE_READ_ONLY => SaveError::ReadOnly,
                    kind::SAVE_IDENTITY => SaveError::IdentityWouldChange,
                    kind::SAVE_TEMPORARY => SaveError::TemporaryFile,
                    _ => wire::invalid("unknown save result").into(),
                })
            }
        }
    }
}

pub(super) fn upload_ack(frame: Frame) -> io::Result<()> {
    if frame.kind == kind::CHUNK && frame.payload.is_empty() {
        return Ok(());
    }
    finish(frame)?;
    Err(wire::invalid("missing upload acknowledgement"))
}

/// 保存的内容的写入端：攒够 [`UPLOAD_CHUNK`] 就作为一帧发出。
struct Upload<'a> {
    link: &'a Link,
    id: u32,
    pending: Vec<u8>,
    replies: &'a mpsc::Receiver<Frame>,
    bytes: u64,
    outstanding: usize,
}

impl Upload<'_> {
    fn acknowledge(&mut self) -> io::Result<()> {
        let frame = self
            .replies
            .recv()
            .map_err(|_| unavailable(Unavailable::Lost))?;
        upload_ack(frame)?;
        self.outstanding -= 1;
        Ok(())
    }
    fn send_part(&mut self) -> io::Result<()> {
        if self.outstanding == UPLOAD_WINDOW {
            self.acknowledge()?;
        }
        self.link.write(kind::SAVE_DATA, self.id, &self.pending)?;
        self.bytes += self.pending.len() as u64;
        if self.bytes > wire::UPLOAD_MAX as u64 {
            self.outstanding += 1;
        }
        Ok(())
    }
}

impl Write for Upload<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = data.len().min(UPLOAD_CHUNK - self.pending.len());
        self.pending.extend_from_slice(&data[..n]);
        if self.pending.len() == UPLOAD_CHUNK {
            self.send_part()?;
            self.pending.clear();
        }
        Ok(n)
    }

    /// 发出尚未攒够一段的内容。
    fn flush(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            self.send_part()?;
            self.pending.clear();
        }
        while self.outstanding != 0 {
            self.acknowledge()?;
        }
        Ok(())
    }
}
