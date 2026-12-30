//! 输出随到随读的远端命令：输出按需发送，标准错误累积或随到随交，标准输入可以保持打开。

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use super::wire::{self, Frame, Reader, Writer, kind};
use super::{Connection, Exec, connection, finish, schedule, session};
use crate::Target;

#[cfg(test)]
mod tests;

/// 在远端运行、输出随到随读的命令，由 [`spawn`] 启动。
///
/// 实现了 [`io::Read`]：读到的是标准输出，命令结束且输出读完时返回 0。标准错误另行累积，
/// 见 [`Running::stderr`]。丢弃时命令若仍在运行，通知对端强制结束它。
///
/// 输出按需发送：对端发出 256 KiB（`wire::WINDOW`）之后等这里读走再发，尚未读取的部分不会
/// 在本机的内存中越积越多。全部输出合计不超过 [`Exec::limit`] 设置的上限。
pub struct Running {
    connection: Arc<Connection>,
    id: u32,
    replies: mpsc::Receiver<Frame>,
    /// 已收到、尚未读走的标准输出，以及其中已读走的字节数。
    stdout: (Vec<u8>, usize),
    stderr: Vec<u8>,
    /// 随到随交的标准错误的接收方，见 [`Running::forward_stderr`]；为 `None` 时累积在 `stderr`。
    errors: Option<ErrorSink>,
    received: usize,
    limit: Option<usize>,
    /// 已读走、还没有告诉对端的输出字节数。
    taken: usize,
    /// 仅文件枚举需要按连接负载和收取速度调整预读。
    listing: Option<ListingCredit>,
    /// 命令已结束时为其退出码（被信号结束时是 `None`）。
    code: Option<Option<i32>>,
    /// 读取等待的最后期限，见 [`Running::read_until`]。
    deadline: Option<Instant>,
    submission: Option<Instant>,
}

/// 文件枚举的常规返还粒度。保留至少一次返还所需的空间，不阻断服务端的 16 KiB 分块。
const STEP: usize = schedule::SHORT as usize / 2;

struct ListingCredit {
    /// 从总窗口中暂扣的额度，初始只允许一页在途。
    held: usize,
    /// 从发出请求到空输出帧的往返时间。
    round_trip: Duration,
    since: Instant,
    first: usize,
    limit: usize,
}

impl ListingCredit {
    fn new() -> Self {
        Self {
            held: wire::WINDOW - schedule::SHORT as usize,
            round_trip: Duration::ZERO,
            since: Instant::now(),
            first: 0,
            limit: wire::WINDOW,
        }
    }

    fn begin(&mut self, len: usize) {
        if len == 0 {
            self.round_trip = self.since.elapsed();
        } else if len < STEP && !self.round_trip.is_zero() {
            // 从首帧到达开始测量，避免把启动子进程和扫描首个目录计入传输时间。
            self.since = Instant::now();
            self.first = len;
        }
    }

    fn threshold(&self) -> usize {
        STEP.min((wire::WINDOW - self.held) / 2)
    }

    fn grant(&mut self, taken: usize, shared: usize) -> usize {
        if self.first != 0 {
            let first = std::mem::take(&mut self.first);
            // 只在首段独占连接时估算。预读覆盖一个往返能读走的数据再加一次返还，
            // 避免只消费 32 KiB 就把余下 224 KiB 一起压入慢速 SSH 的发送队列。
            if shared == wire::WINDOW {
                let bytes = (taken - first) as u128 * self.round_trip.as_nanos()
                    / self.since.elapsed().as_nanos().max(1);
                let ahead = bytes.min(wire::WINDOW as u128) as usize;
                self.limit = (ahead + STEP)
                    .next_multiple_of(STEP)
                    .clamp(STEP * 2, wire::WINDOW);
            }
        }
        // 慢连接上有前台争用时再让出半页。下一次按实际剩余窗口的一半返还。
        let window = if shared == STEP * 2 && self.limit == STEP * 2 {
            STEP
        } else {
            shared.min(self.limit)
        };
        let available = self.held + taken;
        self.held = available.min(wire::WINDOW - window);
        available - self.held
    }
}

impl Running {
    pub(super) fn new(
        connection: Arc<Connection>,
        id: u32,
        replies: mpsc::Receiver<Frame>,
        exec: &Exec,
        submission: Option<Instant>,
    ) -> Self {
        Self {
            connection,
            id,
            replies,
            stdout: (Vec::new(), 0),
            stderr: Vec::new(),
            errors: None,
            received: 0,
            limit: exec.limit,
            taken: 0,
            listing: (exec.program == wire::SELF && exec.args == [wire::FILES.as_bytes()])
                .then(ListingCredit::new),
            code: None,
            deadline: submission,
            submission,
        }
    }

    /// 设置此后读取的最后期限：到时仍没有输出时读取返回 [`io::ErrorKind::TimedOut`]。
    pub fn read_until(&mut self, deadline: Option<Instant>) {
        self.deadline = deadline;
    }

    /// 命令已结束时返回其退出码（被信号结束时是 `None`）；仍在运行时返回外层的 `None`。
    pub fn code(&self) -> Option<Option<i32>> {
        self.code
    }

    /// 返回到目前为止收到的标准错误。
    pub fn stderr(&self) -> &[u8] {
        &self.stderr
    }

    /// 此后收到的标准错误不再累积，随到随交给 `sink`（在读取标准输出的线程上调用）。
    pub fn forward_stderr(&mut self, sink: impl FnMut(&[u8]) + Send + 'static) {
        self.errors = Some(Box::new(sink));
    }

    /// 返回写入命令标准输入的句柄；命令须以 [`Exec::keep_stdin`] 启动。句柄丢弃时关闭输入。
    pub fn input(&self) -> Feed {
        Feed {
            connection: Arc::clone(&self.connection),
            id: self.id,
            closed: false,
        }
    }

    /// 返回可以在其他线程上结束这条命令的句柄：读取的线程正等待输出时，由它来结束。
    pub fn stopper(&self) -> Stopper {
        Stopper {
            connection: Arc::clone(&self.connection),
            id: self.id,
        }
    }

    /// 普通命令攒够半个窗口归还。枚举在归还时重新检查并发的前台读取与其他目录。
    fn release(&mut self, count: usize, cancelled: Option<&dyn Fn() -> bool>) -> io::Result<()> {
        self.taken += count;
        if self.code.is_some() {
            return Ok(());
        }
        let link = &self.connection.link;
        let grant = match &mut self.listing {
            Some(credit) if self.taken >= credit.threshold() => {
                let window = link.reads.get_or_init(Default::default).listing_window();
                credit.grant(self.taken, window)
            }
            None if self.taken >= wire::WINDOW / 2 => self.taken,
            _ => return Ok(()),
        };
        self.taken = 0;
        if grant == 0 {
            return Ok(());
        }
        let credit = Writer::default().u32(grant as u32).finish();
        if self.submission.is_some() || cancelled.is_some() {
            link.enqueue(
                kind::CREDIT,
                self.id,
                credit,
                self.submission,
                cancelled.unwrap_or(&|| false),
            )?;
        } else {
            link.write(kind::CREDIT, self.id, &credit)?;
        }
        Ok(())
    }

    /// 收下一帧：输出累积起来，最后一帧记下退出码。
    fn accept(&mut self, frame: Frame, cancelled: Option<&dyn Fn() -> bool>) -> io::Result<()> {
        if frame.kind != kind::CHUNK {
            let reply = match finish(frame) {
                Ok(reply) => reply,
                // 命令被结束（见 `Stopper`）：没有退出码，输出到此为止，不是读取的错误。
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    self.code = Some(None);
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            let mut reply = Reader::new(&reply);
            let has_code = reply.u8()? != 0;
            let code = reply.u32()?.cast_signed();
            reply.finish()?;
            self.code = Some(has_code.then_some(code));
            return Ok(());
        }
        let mut chunk = Reader::new(&frame.payload);
        let stream = chunk.u8()?;
        let data = chunk.bytes()?;
        chunk.finish()?;
        self.received += data.len();
        if self.limit.is_some_and(|limit| self.received > limit) {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        match stream {
            kind::STDOUT => {
                if self.received == data.len()
                    && let Some(credit) = &mut self.listing
                {
                    credit.begin(data.len());
                }
                self.stdout.0.extend_from_slice(data);
            }
            kind::STDERR => {
                self.release(data.len(), cancelled)?;
                match &mut self.errors {
                    Some(sink) => sink(data),
                    None => self.stderr.extend_from_slice(data),
                }
            }
            _ => return Err(wire::invalid("unknown output stream")),
        }
        Ok(())
    }
}

/// 随到随交的标准错误的接收方，见 [`Running::forward_stderr`]。
type ErrorSink = Box<dyn FnMut(&[u8]) + Send>;

/// 写入由 [`spawn`] 启动、保持输入打开的命令的标准输入，见 [`Running::input`]。
pub struct Feed {
    connection: Arc<Connection>,
    id: u32,
    /// 是否已关闭输入。
    closed: bool,
}

impl Feed {
    /// 关闭命令的标准输入；已经关闭或连接已断开时没有效果。
    pub fn close(&mut self) {
        if !std::mem::replace(&mut self.closed, true) {
            let _ = self.connection.link.write(kind::INPUT_END, self.id, &[]);
        }
    }
}

impl io::Write for Feed {
    /// 按不超过一次读取的长度分帧发出：服务进程按到达的顺序写入。
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.closed {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let count = buf.len().min(wire::MAX_READ as usize);
        self.connection
            .link
            .write(kind::INPUT, self.id, &buf[..count])?;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.close();
    }
}

/// 结束一条由 [`spawn`] 启动的命令，见 [`Running::stopper`]。
pub struct Stopper {
    connection: Arc<Connection>,
    id: u32,
}

impl Stopper {
    /// 通知对端强制结束命令（连同它启动的子进程）；命令已经结束或连接已断开时没有效果。
    /// 读取的一方随后读到输出结束。
    ///
    /// 不等待写出：连接的写入一端可能正被停滞的网络占着。
    pub fn stop(&self) {
        self.connection.link.cancel(self.id);
    }
}

impl io::Read for Running {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_inner(buf, None)
    }
}

impl Running {
    /// 从可取消的流中解码记录，等待下一帧时也能取消。取消后结束读取，避免 `read_exact` 重试。
    pub fn cancellable(self, cancel: &AtomicBool) -> impl io::Read + '_ {
        Cancellable {
            running: self,
            cancel,
        }
    }

    /// 在每帧之间检查取消状态。
    ///
    /// # Errors
    ///
    /// 取消时返回中断，超过时限或连接失败时返回相应错误。
    pub fn read_cancellable(
        &mut self,
        buf: &mut [u8],
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<usize> {
        self.read_inner(buf, Some(cancelled))
    }

    fn read_inner(
        &mut self,
        buf: &mut [u8],
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> io::Result<usize> {
        loop {
            if cancelled.is_some_and(|stop| stop()) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.deadline.is_some_and(|at| Instant::now() >= at) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let (data, taken) = &mut self.stdout;
            if *taken < data.len() {
                let count = buf.len().min(data.len() - *taken);
                buf[..count].copy_from_slice(&data[*taken..*taken + count]);
                *taken += count;
                if *taken == data.len() {
                    data.clear();
                    *taken = 0;
                }
                self.release(count, cancelled)?;
                return Ok(count);
            }
            if self.code.is_some() || buf.is_empty() {
                return Ok(0);
            }
            let frame = session::wait_reply(&self.replies, self.deadline, cancelled)?;
            self.accept(frame, cancelled)?;
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.code.is_none() && self.connection.link.forget(self.id) {
            self.connection.link.cancel(self.id);
        }
    }
}

/// 在目录 `dir` 所在的主机上以 `dir` 为工作目录启动 `exec`，返回按需读取其输出的 [`Running`]。
///
/// # Errors
///
/// 同 [`exec`](super::exec)；命令启动之后的错误在读取时返回。
pub fn spawn(dir: &Path, exec: &Exec) -> io::Result<Running> {
    let Some(at) = crate::locate(dir) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let mut exec = exec.clone();
    exec.cwd = at.path;
    start(&at.target, exec)
}

/// 在 `target` 上启动 `exec`，见 [`spawn`]。
pub(super) fn start(target: &Target, exec: Exec) -> io::Result<Running> {
    dispatch(connection(target)?, exec, None)
}

pub(super) fn dispatch(
    connection: Arc<Connection>,
    mut exec: Exec,
    cancelled: Option<&dyn Fn() -> bool>,
) -> io::Result<Running> {
    let cwd = std::mem::take(&mut exec.cwd);
    exec.set_directory(connection.host(), cwd);
    // 输出随到随读的命令没有答复输入请求的一方。
    exec.ask = false;
    exec.paced = true;
    let (id, replies) = connection
        .link
        .submit(kind::EXEC, exec.encode(), None, cancelled)?;
    Ok(Running::new(connection, id, replies, &exec, None))
}

/// 以工作区枚举的共享额度执行 `files`。完整遍历持有名额直到消费完毕，增量探测可独立启动。
/// 等待首条结果或分段期间也会检查 `cancel`，离开读取回调时统一结束未完成的命令。
///
/// # Errors
///
/// 连接不可用、排队时取消或提交失败时返回错误。提交后的错误由 `read` 处理。
pub fn with_listing<T>(
    dir: &Path,
    input: Vec<u8>,
    full: bool,
    cancel: &AtomicBool,
    read: impl FnOnce(&mut dyn io::Read) -> T,
) -> io::Result<T> {
    let at = crate::locate(dir).ok_or(io::ErrorKind::InvalidInput)?;
    let connection = connection(&at.target)?;
    let cancelled = || cancel.load(Ordering::Relaxed);
    let _slot = connection.link.admit_listing(full, &cancelled)?;
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut exec = Exec::this_server().arg(wire::FILES).stdin(input);
    exec.cwd = at.path;
    let running = dispatch(Arc::clone(&connection), exec, Some(&cancelled))?;
    Ok(read(&mut running.cancellable(cancel)))
}

struct Cancellable<'a> {
    running: Running,
    cancel: &'a AtomicBool,
}

impl io::Read for Cancellable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let cancelled = || self.cancel.load(Ordering::Relaxed);
        match self.running.read_cancellable(buf, &cancelled) {
            // read_exact 遇到 Interrupted 会重试，主动取消必须结束本条结果的解码。
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                Err(io::ErrorKind::ConnectionAborted.into())
            }
            result => result,
        }
    }
}
