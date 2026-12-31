//! 将请求固定在受理时的连接上，同名主机重连后不复用旧会话。

use std::path::PathBuf;

use super::*;

/// 同一目标重新连接时，即使主机名不变也不复用先前的会话。
#[derive(Clone, Debug)]
pub struct Session {
    target: Target,
    connection: Arc<Connection>,
}

impl Session {
    /// 取得目标当前的连接，断开或停滞时返回空。
    pub fn capture(target: &Target) -> Option<Self> {
        let all = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
        let connection = all.as_ref()?.get(target)?;
        if connection.link.closed() || connection.link.stalled.load(Ordering::Relaxed) {
            return None;
        }
        Some(Self {
            target: target.clone(),
            connection: Arc::clone(connection),
        })
    }

    /// 在排队前固定远端路径使用的连接。
    ///
    /// # Errors
    ///
    /// 路径无效或连接不可用时返回错误。
    pub fn for_path(path: &Path) -> io::Result<Self> {
        let at = crate::locate(path).ok_or(io::ErrorKind::InvalidInput)?;
        Self::capture(&at.target).ok_or_else(|| io::ErrorKind::NotConnected.into())
    }

    /// 应答是否仍属于当前连接。
    pub fn current(&self) -> bool {
        let all = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
        all.as_ref()
            .and_then(|all| all.get(&self.target))
            .is_some_and(|now| Arc::ptr_eq(now, &self.connection) && !now.link.closed())
    }

    /// 会话所在的主机系统。
    pub fn host(&self) -> Host {
        self.connection.host()
    }

    /// 首次查询成功后，在本连接内复用登录 shell 环境变量。
    pub fn login_env(
        &self,
        query: impl FnOnce() -> Option<Vec<(String, String)>>,
    ) -> Option<&[(String, String)]> {
        let env = &self.connection.link.login_env;
        if env.get().is_none() {
            let _ = env.set(query()?);
        }
        env.get().map(Vec::as_slice)
    }

    fn check_current(&self) -> io::Result<()> {
        if !may_block() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if !self.current() || self.connection.link.stalled.load(Ordering::Relaxed) {
            return Err(unavailable(Unavailable::Lost));
        }
        Ok(())
    }

    fn location(&self, path: &Path) -> io::Result<crate::Location> {
        crate::locate(path)
            .filter(|at| at.target == self.target)
            .ok_or_else(|| io::ErrorKind::PermissionDenied.into())
    }

    /// 在发起保存的会话上查询目标，只有路径不存在时才返回空。
    ///
    /// # Errors
    ///
    /// 会话失效、目标属于另一主机或读取元数据失败时返回错误。
    pub fn metadata_if_exists(&self, path: &Path) -> io::Result<Option<Metadata>> {
        self.check_current()?;
        crate::fs::optional_metadata(self.connection.metadata(&self.location(path)?.path, true))
    }

    /// 文件树另存为。一次操作中的父目录、新文件和版本查询必须使用同一连接。
    ///
    /// # Errors
    ///
    /// 连接失效、目标已存在或创建后已有其他内容写入时返回错误。
    pub fn create_empty_file(&self, path: &Path) -> io::Result<Metadata> {
        self.check_current()?;
        let at = self.location(path)?;
        if let Some(parent) = path.parent() {
            self.connection
                .create_dir(&self.location(parent)?.path, true)?;
        }
        self.connection.create_new(&at.path, &[])?;
        let created = self.connection.metadata(&at.path, true)?;
        if created.len != 0 {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        Ok(created)
    }

    /// 保存后在原会话上重新打开文件，用于重建正文索引。
    ///
    /// # Errors
    ///
    /// 会话失效、目标属于另一主机或文件无法打开时返回错误。
    pub fn reopen(&self, path: &Path) -> io::Result<crate::fs::Opened> {
        self.check_current()?;
        crate::fs::Opened::remote(&self.connection, self.location(path)?, Some(0), None)
    }

    /// 在发起保存的会话上写入，返回文件信息及解析后的远端路径。
    ///
    /// # Errors
    ///
    /// 会话失效、目标属于另一主机或保存失败时返回错误。
    pub fn save_resolved(
        &self,
        path: &Path,
        options: &crate::fs::SaveOptions<'_>,
        write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> Result<(Metadata, Option<PathBuf>), SaveError> {
        self.check_current()?;
        self.connection
            .save_resolved(&self.location(path)?, options, write)
    }

    fn submit(
        &self,
        kind: u8,
        payload: Vec<u8>,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<(u32, mpsc::Receiver<Frame>)> {
        self.check_current()?;
        self.connection
            .link
            .submit(kind, payload, Some(deadline), Some(cancelled))
    }

    /// 在原连接的根目录启动长时间读取的命令，排队期间仍可取消。
    ///
    /// # Errors
    ///
    /// 连接失效、取消或提交失败时返回错误。
    pub fn spawn_at_root(
        &self,
        mut exec: Exec,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Running> {
        self.check_current()?;
        exec.cwd = b"/".to_vec();
        running::dispatch(Arc::clone(&self.connection), exec, Some(cancelled))
    }

    /// 在此连接上提交命令，写入管道与读取输出共用截止时间。
    ///
    /// # Errors
    ///
    /// 目录不属于此连接、连接失效或超过时限时返回错误。
    pub fn spawn(
        &self,
        dir: &Path,
        mut exec: Exec,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Running> {
        let at = crate::locate(dir)
            .filter(|at| at.target == self.target)
            .ok_or(io::ErrorKind::InvalidInput)?;
        exec.set_directory(self.host(), at.path);
        exec.ask = false;
        exec.paced = true;
        let until = self.server_deadline(deadline, cancelled)?;
        let mut payload = exec.encode();
        payload.extend_from_slice(&until.to_le_bytes());
        let (id, replies) = self.submit(kind::EXEC_UNTIL, payload, deadline, cancelled)?;
        Ok(Running::new(
            Arc::clone(&self.connection),
            id,
            replies,
            &exec,
            Some(deadline),
        ))
    }

    /// 应答传输只会缩短有效期，请求在途中停留不会推迟截止时刻。
    fn server_deadline(&self, deadline: Instant, cancelled: &dyn Fn() -> bool) -> io::Result<u64> {
        let (probe, clock) = self.submit(kind::CLOCK, Vec::new(), deadline, cancelled)?;
        let sample = receive(&clock, deadline, cancelled).and_then(finish);
        if sample.is_err() {
            self.connection.link.forget(probe);
        }
        let bytes = sample?
            .try_into()
            .map_err(|_| wire::invalid("invalid clock"))?;
        let left = deadline.saturating_duration_since(Instant::now());
        Ok(
            u64::from_le_bytes(bytes)
                .saturating_add(left.as_nanos().try_into().unwrap_or(u64::MAX)),
        )
    }

    fn query_path(
        &self,
        request: u8,
        path: &Path,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Vec<u8>> {
        let at = self.location(path)?;
        let (id, replies) = self.submit(
            request,
            Writer::default().bytes(&at.path).finish(),
            deadline,
            cancelled,
        )?;
        let result = receive(&replies, deadline, cancelled).and_then(finish);
        if result.is_err() && self.connection.link.forget(id) {
            self.connection.link.cancel(id);
        }
        result
    }

    /// 在指定连接上读取远端路径的文件信息，响应时限与取消。
    ///
    /// # Errors
    ///
    /// 路径不属于本连接、传输失败、超时或请求已取消时返回错误。
    pub fn metadata(
        &self,
        path: &Path,
        follow: bool,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Metadata> {
        let request = if follow {
            kind::METADATA
        } else {
            kind::SYMLINK_METADATA
        };
        let reply = self.query_path(request, path, deadline, cancelled)?;
        wire::metadata_reply(&reply)
    }

    /// 在指定连接上读取远端符号链接的目标，响应时限与取消。
    ///
    /// # Errors
    ///
    /// 路径不属于本连接、传输失败、超时或请求已取消时返回错误。
    pub fn read_link(
        &self,
        path: &Path,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<PathBuf> {
        let reply = self.query_path(kind::READ_LINK, path, deadline, cancelled)?;
        let mut reply = Reader::new(&reply);
        let target = reply.bytes()?.to_vec();
        reply.finish()?;
        #[cfg(unix)]
        let target: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(target);
        #[cfg(not(unix))]
        let target = String::from_utf8_lossy(&target).into_owned();
        Ok(PathBuf::from(target))
    }

    fn query_file_meta(
        &self,
        path: &Path,
        access: &crate::fs::FileAccess<'_>,
        mode: u8,
    ) -> io::Result<Vec<u8>> {
        let payload = self
            .file_payload(path, access)?
            .flag(false)
            .flag(false)
            .u8(mode);
        let (id, replies) = self.submit(
            kind::FILE,
            payload.finish(),
            access.deadline,
            access.cancelled,
        )?;
        let result = receive(&replies, access.deadline, access.cancelled).and_then(finish);
        if result.is_err() && self.connection.link.forget(id) {
            self.connection.link.cancel(id);
        }
        result
    }

    fn checked_virtual_path(&self, raw: &[u8]) -> io::Result<PathBuf> {
        Ok(crate::virtual_path(&self.target, wire::absolute_path(raw)?))
    }

    pub(crate) fn inspect(
        &self,
        path: &Path,
        access: &crate::fs::FileAccess<'_>,
    ) -> io::Result<(PathBuf, Metadata)> {
        let data = self.query_file_meta(path, access, 3)?;
        let mut input = Reader::new(&data);
        let metadata = wire::read_metadata(&mut input)?;
        let real = input.bytes()?;
        input.finish()?;
        Ok((self.checked_virtual_path(real)?, metadata))
    }

    /// 在这条连接上按偏移读满 `buf`，逐块比对读取前后的文件信息与打开时的 `expected`。
    /// 供编辑器按需浏览已打开的文件。文件信息相同的改写无法识别，这不是文件系统快照。
    ///
    /// # Errors
    ///
    /// 连接已更换、读不满、文件信息变化或读取失败时返回错误，调用方须丢弃整个缓冲区。
    pub fn read_exact_at_checked(
        &self,
        path: &Path,
        mut offset: u64,
        buf: &mut [u8],
        expected: &Metadata,
    ) -> io::Result<()> {
        if !may_block() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let at = self.location(path)?;
        if offset > expected.len || buf.len() as u64 > expected.len - offset {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let stat = Writer::default().bytes(&at.path).finish();
        // 三个操作由服务端依次执行，合成一次往返。给两次文件信息和各字段留出 4 KiB。
        for part in buf.chunks_mut(wire::MAX_READ as usize - (4 << 10)) {
            let _slot = self
                .connection
                .link
                .admit_read(part.len() as u32, false, None, None)?;
            if !self.current() || self.connection.link.stalled.load(Ordering::Relaxed) {
                return Err(unavailable(Unavailable::Lost));
            }
            let read = Writer::default()
                .bytes(&at.path)
                .u64(offset)
                .u32(part.len() as u32)
                .finish();
            let replies = self.connection.batch(&[
                (kind::METADATA, stat.clone()),
                (kind::READ, read),
                (kind::METADATA, stat.clone()),
            ])?;
            if !self.current() {
                return Err(unavailable(Unavailable::Lost));
            }
            let [before, data, after] = replies
                .try_into()
                .map_err(|_| wire::invalid("invalid batch"))?;
            if wire::metadata_reply(&before?)? != *expected
                || wire::metadata_reply(&after?)? != *expected
            {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            let data = data?;
            let (bytes, end) = files::read_tail(&data)?;
            offset += part.len() as u64;
            if bytes.len() != part.len() || end != (offset == expected.len) {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            part.copy_from_slice(bytes);
        }
        Ok(())
    }

    /// 读取范围内的文件从 `offset` 起至多 `len` 字节，返回数据和文件信息。
    ///
    /// # Errors
    ///
    /// 读取期间文件有变化、传输失败、超出限制或请求已取消时返回错误。
    pub(crate) fn read_range(
        &self,
        path: &Path,
        access: &crate::fs::FileAccess<'_>,
        offset: u64,
        len: u32,
    ) -> io::Result<(Vec<u8>, Metadata)> {
        let before = self.inspect(path, access)?;
        let at = crate::locate(&before.0).ok_or(io::ErrorKind::PermissionDenied)?;
        let request = Writer::default().bytes(&at.path).u64(offset).u32(len);
        let slot = self.connection.link.admit_read(
            len,
            false,
            Some(access.deadline),
            Some(access.cancelled),
        )?;
        let (id, replies) = self.submit(
            kind::READ,
            request.finish(),
            access.deadline,
            access.cancelled,
        )?;
        let (data, _) =
            files::read_response(len, || receive(&replies, access.deadline, access.cancelled))
                .inspect_err(|_| {
                    self.connection.link.forget(id);
                })?;
        drop(slot);
        if self.inspect(path, access)? != before {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        Ok((data, before.1))
    }

    /// 在指定连接上解析文件位置。
    ///
    /// # Errors
    ///
    /// 路径不属于本连接、传输失败、超出限制或请求已取消时返回错误。
    pub(crate) fn resolve_file(
        &self,
        path: &Path,
        access: &crate::fs::FileAccess<'_>,
    ) -> io::Result<PathBuf> {
        let real = self.query_file_meta(path, access, 1)?;
        self.checked_virtual_path(&real)
    }

    fn remote_paths(&self, path: &Path, root: Option<&Path>) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let native = |path: &Path| self.location(path).map(|at| at.path);
        let root = root.map(native).transpose()?.unwrap_or_default();
        Ok((native(path)?, root))
    }

    fn file_payload(&self, path: &Path, access: &crate::fs::FileAccess<'_>) -> io::Result<Writer> {
        let (target, root) = self.remote_paths(path, access.root)?;
        Ok(Writer::default()
            .bytes(&target)
            .bytes(&root)
            .u64(access.limit as u64))
    }

    fn policy(
        &self,
        payload: Writer,
        writing: bool,
        version: Option<&Option<Metadata>>,
        protected: &[PathBuf],
    ) -> io::Result<Writer> {
        let mut payload = wire::write_expected(payload, version);
        if writing && (version.is_some() || !protected.is_empty()) {
            // 保留空版本的位置，附加写入约束。
            if version.is_none() {
                payload = payload.flag(false);
            }
            let count = u32::try_from(protected.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
            payload = payload.u8(2).flag(version.is_some()).u32(count);
            for other in protected {
                let at = self.location(other)?;
                payload = payload.bytes(&at.path);
            }
        }
        Ok(payload)
    }

    fn file_reply(bytes: &[u8], written: Option<usize>) -> io::Result<Metadata> {
        let Some(length) = written else {
            return wire::metadata_reply(bytes);
        };
        let mut input = Reader::new(bytes);
        let metadata = wire::read_written(&mut input, length as u64)?;
        input.finish()?;
        Ok(metadata)
    }

    /// 分段发送已打开的文件，读到末尾并核实长度后才提交替换请求。
    ///
    /// # Errors
    ///
    /// 连接失效、内容变化、请求失效或目标冲突时返回错误。
    pub(crate) fn upload(
        &self,
        path: &Path,
        access: &crate::fs::FileAccess<'_>,
        source: &mut dyn io::Read,
        length: usize,
        version: &mut Option<Metadata>,
        protected: &[PathBuf],
    ) -> io::Result<()> {
        let (deadline, cancelled) = (access.deadline, access.cancelled);
        let (target, root) = self.remote_paths(path, access.root)?;
        let header = Writer::default()
            .bytes(&target)
            .bytes(&root)
            .u64(access.limit as u64)
            .flag(true)
            .bytes(&[]);
        let policy = self.policy(header, true, Some(version), protected)?;
        let end = policy
            .u64(self.server_deadline(deadline, cancelled)?)
            .finish();
        let begin = Writer::default()
            .bytes(&target)
            .flag(false)
            .flag(false)
            .u64(length as u64)
            .bytes(&root)
            .finish();
        let (id, replies) = self.submit(kind::SAVE_BEGIN, begin, deadline, cancelled)?;
        let link = &self.connection.link;
        let ack = || files::upload_ack(receive(&replies, deadline, cancelled)?);
        let result = (|| {
            // 限制在途数据量，同时允许其他请求在各段之间发送。
            let mut pending = 0;
            let mut left = length;
            while left != 0 {
                if pending == UPLOAD_WINDOW {
                    ack()?;
                    pending -= 1;
                }
                let mut part = vec![0; left.min(UPLOAD_CHUNK)];
                source.read_exact(&mut part)?;
                left -= part.len();
                link.enqueue(kind::SAVE_DATA, id, part, Some(deadline), cancelled)?;
                pending += 1;
            }
            for _ in 0..pending {
                ack()?;
            }
            if source.read(&mut [0])? != 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            link.enqueue(kind::SAVE_END, id, end, Some(deadline), cancelled)?;
            let bytes = finish(receive(&replies, deadline, cancelled)?)?;
            *version = Some(Self::file_reply(&bytes, Some(length))?);
            Ok(())
        })();
        if result.is_err() {
            link.forget(id);
            link.cancel(id);
        }
        result
    }

    /// 经当前连接读写范围内的文件。
    ///
    /// # Errors
    ///
    /// 连接失效、超时或文件操作失败时返回错误。
    pub(crate) fn file(
        &self,
        path: &Path,
        access: &crate::fs::FileAccess<'_>,
        data: Option<&[u8]>,
        version: Option<&mut Option<Metadata>>,
        protected: &[PathBuf],
        mut out: Option<&mut dyn io::Write>,
    ) -> io::Result<Vec<u8>> {
        let (limit, deadline, cancelled) = (access.limit, access.deadline, access.cancelled);
        let mut payload = self.file_payload(path, access)?.flag(data.is_some());
        if let Some(data) = data {
            payload = payload.bytes(data);
        }
        payload = self.policy(payload, data.is_some(), version.as_deref(), protected)?;
        let kind = if data.is_some() {
            payload = payload.u64(self.server_deadline(deadline, cancelled)?);
            kind::FILE_UNTIL
        } else {
            kind::FILE
        };
        let (id, replies) = self.submit(kind, payload.finish(), deadline, cancelled)?;
        let result = (|| {
            let mut bytes = Vec::new();
            let mut count = 0;
            let mut consumed = 0;
            loop {
                let frame = receive(&replies, deadline, cancelled)?;
                if frame.kind != kind::CHUNK {
                    let result = finish(frame)?;
                    if let Some(version) = version {
                        *version = Some(Self::file_reply(&result, data.map(<[u8]>::len))?);
                    } else {
                        Reader::new(&result).finish()?;
                    }
                    return Ok(bytes);
                }
                if frame.payload.len() > limit - count || data.is_some() {
                    return Err(wire::invalid("invalid file data"));
                }
                consumed += frame.payload.len();
                count += frame.payload.len();
                if let Some(dest) = &mut out {
                    dest.write_all(&frame.payload)?
                } else {
                    bytes.extend(frame.payload);
                }
                if consumed >= wire::WINDOW / 2 {
                    self.connection.link.enqueue(
                        kind::CREDIT,
                        id,
                        (consumed as u32).to_le_bytes().to_vec(),
                        Some(deadline),
                        cancelled,
                    )?;
                    consumed = 0;
                }
            }
        })();
        if result.is_err() && self.connection.link.forget(id) {
            self.connection.link.cancel(id);
        }
        result
    }
}

/// 每一帧都检查时限，连续输出时也能中止。
fn receive(
    replies: &mpsc::Receiver<Frame>,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Frame> {
    wait_reply(replies, Some(deadline), Some(cancelled))
}

/// 不设时限也可中止分块读取和目录枚举。普通阻塞读取不轮询。
pub(super) fn wait_reply(
    replies: &mpsc::Receiver<Frame>,
    deadline: Option<Instant>,
    cancelled: Option<&dyn Fn() -> bool>,
) -> io::Result<Frame> {
    if deadline.is_none() && cancelled.is_none() {
        return replies.recv().map_err(|_| unavailable(Unavailable::Lost));
    }
    loop {
        if cancelled.is_some_and(|stop| stop()) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let left = deadline.map_or(Duration::MAX, |at| {
            at.saturating_duration_since(Instant::now())
        });
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match replies.recv_timeout(left.min(Duration::from_millis(25))) {
            Ok(frame) => return Ok(frame),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(unavailable(Unavailable::Lost));
            }
        }
    }
}

/// 每个连接只在首次提交可取消或有时限的请求时启动一个写入线程。
pub(super) struct Pending {
    frame: Frame,
    deadline: Option<Instant>,
    /// 仅唤醒探测需要，整帧写入管道并刷新成功才记录。
    sent: Option<Arc<std::sync::OnceLock<Instant>>>,
}

impl Link {
    /// 不等待写入队列。队列满时放弃本轮探测，不能据此判断对端无响应。
    pub(super) fn ping(self: &Arc<Self>, deadline: Instant) -> Option<(u32, Instant)> {
        self.ping_observed(deadline, None)
    }

    pub(super) fn ping_observed(
        self: &Arc<Self>,
        deadline: Instant,
        sent: Option<Arc<std::sync::OnceLock<Instant>>>,
    ) -> Option<(u32, Instant)> {
        let (id, _) = self.reserve().ok()?;
        // 首个请求会重置 `heard`，在登记后、发出前记下它，之后收到任何帧都说明连接可用。
        let heard = *self.lock_heard();
        let frame = Frame {
            kind: kind::PING,
            id,
            payload: Vec::new(),
        };
        let pending = Pending {
            frame,
            deadline: Some(deadline),
            sent,
        };
        if self.queue_pending(pending, &|| false).is_ok() {
            Some((id, heard))
        } else {
            self.forget(id);
            None
        }
    }

    /// 可取消的请求不能在调用线程等待另一窗口持有的管道写锁。
    pub(super) fn submit(
        self: &Arc<Self>,
        kind: u8,
        payload: Vec<u8>,
        deadline: Option<Instant>,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> io::Result<(u32, mpsc::Receiver<Frame>)> {
        if deadline.is_none() && cancelled.is_none() {
            return self.send(kind, &payload);
        }
        let (id, replies) = self.reserve()?;
        self.enqueue(kind, id, payload, deadline, cancelled.unwrap_or(&|| false))
            .inspect_err(|_| {
                self.forget(id);
            })?;
        Ok((id, replies))
    }

    pub(super) fn enqueue(
        self: &Arc<Self>,
        kind: u8,
        id: u32,
        payload: Vec<u8>,
        deadline: Option<Instant>,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        let frame = Frame { kind, id, payload };
        self.queue_pending(
            Pending {
                frame,
                deadline,
                sent: None,
            },
            cancelled,
        )
    }

    fn queue_pending(
        self: &Arc<Self>,
        mut pending: Pending,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        let (kind, id, deadline) = (pending.frame.kind, pending.frame.id, pending.deadline);
        let queue = self.queued.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<Pending>(16);
            let link = Arc::downgrade(self);
            let _ = thread::Builder::new().spawn(move || {
                for pending in rx {
                    let Some(link) = link.upgrade() else { break };
                    // 探测请求由定时检查清理。写入失败时提前移除会被误认为已收到应答。
                    if link.write_pending(&pending).is_err() && pending.frame.kind != kind::PING {
                        link.forget(pending.frame.id);
                    }
                }
            });
            tx
        });
        loop {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if deadline.is_some_and(|at| Instant::now() >= at) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match queue.try_send(pending) {
                Ok(()) => return Ok(()),
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                Err(mpsc::TrySendError::Full(p)) if kind != kind::PING => pending = p,
                Err(_) => return Err(io::ErrorKind::WouldBlock.into()),
            }
            if !self
                .waiting
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .replies
                .contains_key(&id)
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// 取得写锁后再次检查请求。取消时已发出的分段由取消帧清除。
    fn write_pending(&self, pending: &Pending) -> io::Result<()> {
        let Frame { kind, id, payload } = &pending.frame;
        let active = || {
            let waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            waiting.replies.contains_key(id)
                && pending.deadline.is_none_or(|at| Instant::now() < at)
        };
        let compress = self.compression.load(Ordering::Acquire)
            && (*kind == kind::SAVE_DATA || wire::file_write(*kind));
        let mut rest = payload.as_slice();
        loop {
            if compress && rest.len() >= wire::MIN_BYTES && !active() {
                return Ok(());
            }
            let (part, later) = rest.split_at(rest.len().min(wire::MAX_READ as usize));
            let code = if later.is_empty() { *kind } else { kind::PART };
            let (code, part) = wire::encode(compress, code, part);
            let _turn = self.writes.acquire(schedule::bulk_frame(*kind, rest.len()));
            let mut output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
            let output = output.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
            if !active() {
                return Ok(());
            }
            if code == kind::FILE
                && let Some(deadline) = pending.deadline
            {
                let left = deadline.saturating_duration_since(Instant::now());
                let mut timed = part.to_vec();
                timed.push(code);
                timed.extend_from_slice(
                    &(left.as_nanos().min(u128::from(u64::MAX)) as u64).to_le_bytes(),
                );
                self.write_locked(output, kind::TIMED, *id, &timed)?;
            } else {
                self.write_locked(output, code, *id, &part)?;
            }
            if later.is_empty() {
                if let Some(sent) = &pending.sent {
                    let _ = sent.set(Instant::now());
                }
                return Ok(());
            }
            rest = later;
        }
    }
}
