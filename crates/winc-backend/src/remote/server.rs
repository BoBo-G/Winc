//! 服务进程一侧：从输入读取请求，在本机执行，把结果写到输出。
//!
//! 运行在远端主机上，由 `winc-server` 程序调用。只使用标准输入输出，不监听端口，不写任何文件；
//! 输入结束（连接断开）时结束仍在运行的命令并返回，进程随之退出。请求中的路径是该主机上的
//! 绝对路径，按 [`host_path`](crate::host_path) 换算。
//!
//! 修改文件的操作在读取请求的线程上逐个执行，其中用时没有上限的保存、复制和整个删除各用一个线程。
//! 列目录、取文件信息、读取内容等只读的请求交给几个读取线程，运行命令各用一个线程，其间取消、
//! 心跳和其他请求仍然应答。

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use super::schedule;
use super::wire::{self, Frame, Reader, Writer, kind};
use crate::host_path::{self, Wire};

mod relay;
mod transfer;
pub(super) mod tree;
mod tunnel;
mod upload;

use relay::Relay;
pub use relay::answer_from_server;
use tree::Tree;
use tunnel::start_tunnel;
use upload::{Upload, finish_upload};

/// 连接断开后查询运行中的命令是否都已结束的间隔（毫秒）：只在 [`DRAIN`] 之内使用。
const DRAIN_POLL: Duration = Duration::from_millis(5);
/// 一段输出的最大长度（字节，64 KiB）：与管道缓冲区的常见大小相同，一次读取即可取完。
const CHUNK: usize = 64 << 10;
/// 连接断开后等待运行中的命令结束的最长时间（秒）。命令已被强制结束，正常情况下立即退出；
/// 超过该时间仍未退出时不再等待，进程仍然结束。
const DRAIN: Duration = Duration::from_secs(2);
/// 命令退出后等待其输出读完的时间（毫秒），与本机运行命令时相同。
///
/// 输出的管道可能仍被命令遗留在后台的子进程占用：超过这段时间仍未关闭就结束进程组，再等同样
/// 长的时间，之后不再等待读取输出的线程。
const GRACE: Duration = Duration::from_millis(200);

/// 写应答的一端，由读取请求的线程和各个运行命令的线程共用。
pub(super) type Output = Arc<Replies>;

/// 执行只读请求的线程数（个）。
///
/// 列目录、取文件信息和文件内容都要读磁盘，在慢的磁盘或没有应答的网络目录上会占住读取请求的
/// 线程，取消和心跳也得等着。几个线程足以让展开目录、打开文件同时进行，又不会让一个连接占用
/// 过多线程。
const READERS: usize = 4;

/// 执行只读请求的几个线程：从队列取请求，各自写出应答。
struct Readers {
    queue: mpsc::Sender<Frame>,
}

impl Readers {
    /// 启动 [`READERS`] 个线程；丢弃时队列关闭，线程做完手上的请求后退出。
    fn start(output: &Output) -> Self {
        let (queue, frames) = mpsc::channel::<Frame>();
        let frames = Arc::new(Mutex::new(frames));
        for _ in 0..READERS {
            let (frames, output) = (Arc::clone(&frames), Arc::clone(output));
            thread::spawn(move || {
                loop {
                    let next = frames.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok(frame) = next else {
                        return;
                    };
                    // 写不出去说明连接已断开，读取请求的线程会随之结束。
                    let _ = answer_read(&frame, &output);
                }
            });
        }
        Self { queue }
    }

    /// 把只读请求 `frame` 放进队列。
    fn push(&self, frame: Frame) {
        // 线程都已退出时没有人应答；只会发生在连接结束之后。
        let _ = self.queue.send(frame);
    }
}

/// 是否是只读的请求：列目录、取文件信息、读取内容，或只含读取的 [`kind::BATCH`]。成批请求的载荷
/// 不合格式时为假，由读取请求的线程应答错误。
fn reads_only(frame: &Frame) -> bool {
    match frame.kind {
        kind::READ_DIR
        | kind::OPEN
        | kind::METADATA
        | kind::SYMLINK_METADATA
        | kind::READ
        | kind::READ_LINK => true,
        kind::BATCH => (|| {
            let mut input = Reader::new(&frame.payload);
            for _ in 0..input.u32()? {
                let kind = input.u8()?;
                input.bytes()?;
                if !matches!(
                    kind,
                    kind::METADATA | kind::SYMLINK_METADATA | kind::READ | kind::READ_LINK
                ) {
                    return Ok(false);
                }
            }
            input.finish().map(|()| true)
        })()
        .unwrap_or(false),
        _ => false,
    }
}

/// 执行只读请求 `frame` 并写出应答。
///
/// # Errors
///
/// 应答写不出去时返回对应的 `io::Error`。
fn answer_read(frame: &Frame, output: &Output) -> io::Result<()> {
    match frame.kind {
        // 目录项分批写出，目录再大也不受一帧的限制。
        kind::READ_DIR => match list(frame, output) {
            Ok(()) => reply(output, frame.id, Ok(Vec::new())),
            Err(Failure::Request(error)) => reply(output, frame.id, Err(error)),
            Err(Failure::Output(error)) => Err(error),
        },
        kind::BATCH => reply(output, frame.id, batch(&frame.payload)),
        _ => reply(output, frame.id, handle(frame)),
    }
}

/// 每次只占用一个完整帧，允许控制应答在正文分块之间写出。
pub(super) struct Replies {
    writer: Mutex<Box<dyn Write + Send>>,
    turns: schedule::Turns,
    compression: bool,
}

impl Replies {
    fn write(&self, kind: u8, id: u32, payload: &[u8], bulk: bool) -> io::Result<()> {
        let bulk = bulk || schedule::bulk_frame(kind, payload.len());
        let (kind, payload) = wire::encode(self.compression, kind, payload);
        self.write_raw(kind, id, &payload, bulk)
    }

    fn write_raw(&self, kind: u8, id: u32, payload: &[u8], bulk: bool) -> io::Result<()> {
        let _turn = self.turns.acquire(bulk);
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        wire::write_frame(&mut *writer, kind, id, payload)?;
        writer.flush()
    }
}

/// 运行中的命令：请求号对应其状态。
type Running = Arc<Mutex<HashMap<u32, Arc<Job>>>>;

/// 写入标准输入或端口转发隧道的发送端。隧道使用有界通道避免慢连接耗尽服务端内存。
pub(super) enum InputSender {
    Unbounded(mpsc::Sender<Vec<u8>>),
    Bounded(mpsc::SyncSender<Vec<u8>>),
}

/// 命令尚未答复的提问；任务结束后置 `closed` 以防并发连接永久阻塞。
#[derive(Default)]
struct Asks {
    closed: bool,
    waiting: HashMap<u32, mpsc::Sender<Option<Vec<u8>>>>,
}

/// 一条运行中的命令。
#[derive(Default)]
pub(super) struct Job {
    /// 服务端单调时钟上的截止时刻。
    deadline: Option<Instant>,
    /// 是否已要求强制结束。
    cancelled: AtomicBool,
    /// 命令连同它启动的进程；命令还没有启动时为 `None`。
    tree: Mutex<Option<Tree>>,
    /// 输出按需发送时还可以发送的输出字节数，对端读走后追加（[`kind::CREDIT`]）。
    credit: Mutex<usize>,
    /// 可以发送的字节数增加，或命令被要求结束时通知。
    granted: Condvar,
    /// 已从命令管道读到数据、尚未写完应答的线程数，包含等额度和等写入次序的时间。
    sending: AtomicUsize,
    /// 命令提出、尚未得到答复的输入请求：编号对应等待答复的一方。
    asks: Mutex<Asks>,
    /// 写入标准输入或隧道的通道：随任务登记时建立，启动之前到达的输入在其中排队；关闭输入、
    /// 命令不保持输入打开或任务结束时取走。
    input: Mutex<Option<InputSender>>,
    /// 端口转发的远端 TCP 连接；非隧道任务或尚未连上时为 `None`。
    socket: Mutex<Option<std::net::TcpStream>>,
    /// `input` 的接收端，由保持输入打开的命令在启动时取走。
    queued: Mutex<Option<mpsc::Receiver<Vec<u8>>>>,
}

impl Job {
    fn expired(&self) -> bool {
        self.deadline.is_some_and(|until| Instant::now() >= until)
    }

    fn check(&self) -> io::Result<()> {
        if self.expired() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    /// 要求强制结束命令：连同它启动的进程一起结束，唤醒等着对端读走输出的线程。命令还没有
    /// 启动时只记下，启动后随即结束（见 [`exec`]）。
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        let tree = self.tree.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tree) = tree.as_ref() {
            tree.kill();
        }
        if let Some(socket) = self
            .socket
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
        drop(
            self.input
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
        // 取得锁再通知：等待的线程要么还没检查过标志，要么已经在等通知。
        let _credit = self.credit.lock().unwrap_or_else(PoisonError::into_inner);
        self.granted.notify_all();
    }
}

/// 逐个处理 `input` 中的请求并把应答写到 `output`，直到输入结束。
///
/// 单个请求失败时应答错误并继续；请求不合协议（帧长度越界、帧不完整）时返回错误，调用方应
/// 结束进程。返回之前强制结束仍在运行的命令，并等进行中的保存、复制和删除做完。
///
/// # Errors
///
/// 读取、写入失败，或收到不合协议的帧时返回对应的 `io::Error`。
pub fn serve(input: impl Read, output: impl Write + Send + 'static) -> io::Result<()> {
    serve_with_compression(input, output, false)
}

/// 在客户端通过启动参数请求逐帧压缩时，以握手应答确认。其余行为同 [`serve`]。
///
/// # Errors
///
/// 与 [`serve`] 相同。
pub fn serve_with_compression(
    mut input: impl Read,
    output: impl Write + Send + 'static,
    compression: bool,
) -> io::Result<()> {
    let Some(hello) = wire::read_frame(&mut input)? else {
        return Ok(());
    };
    if hello.kind != kind::HELLO || hello.payload.len() != 4 {
        return Err(wire::invalid("expected protocol handshake"));
    }
    let output: Output = Arc::new(Replies {
        writer: Mutex::new(Box::new(output)),
        turns: Default::default(),
        compression,
    });
    // 版本不符时只答复握手，不启动工作线程，也不处理已排队的请求。
    if hello.payload != wire::VERSION.to_le_bytes() {
        return reply(&output, hello.id, Err(wire::version_mismatch()));
    }
    let mut version = hello.payload;
    if compression {
        version.push(kind::ZLIB);
    }
    reply(&output, hello.id, Ok(version))?;
    let running = Running::default();
    let started = Instant::now();
    let readers = Readers::start(&output);
    let mut uploads = transfer::Uploads::default();
    let mut changes: Vec<thread::JoinHandle<()>> = Vec::new();
    // 载荷超过一帧的请求：先到的各段按请求号存放；超过上限的内容丢弃，请求到达时应答错误。
    let mut parts: HashMap<u32, Option<Vec<u8>>> = HashMap::new();
    let result = loop {
        let mut frame = match wire::read_frame(&mut input) {
            Ok(Some(frame)) => match frame.decode(compression) {
                Ok(frame) => frame,
                Err(error) => break Err(error),
            },
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        };
        if frame.kind == kind::PART {
            let body = parts.entry(frame.id).or_insert_with(|| Some(Vec::new()));
            match body {
                Some(sofar) if sofar.len() + frame.payload.len() <= UPLOAD_MAX => {
                    sofar.extend_from_slice(&frame.payload);
                }
                _ => *body = None,
            }
            continue;
        }
        let mut deadline = None;
        if frame.kind == kind::CLOCK {
            let nanos = started.elapsed().as_nanos() as u64;
            if let Err(error) = reply(&output, frame.id, Ok(nanos.to_le_bytes().to_vec())) {
                break Err(error);
            }
            continue;
        }
        if frame.kind == kind::TIMED {
            let Some(end) = frame.payload.len().checked_sub(9) else {
                break Err(wire::invalid("missing time limit"));
            };
            frame.kind = frame.payload[end];
            if frame.kind != kind::FILE {
                break Err(wire::invalid("invalid timed request"));
            }
            let mut bytes = [0; 8];
            bytes.copy_from_slice(&frame.payload[end + 1..]);
            let left = Duration::from_nanos(u64::from_le_bytes(bytes));
            deadline = Some(Instant::now() + left.min(Duration::from_secs(600)));
            frame.payload.truncate(end);
        }
        match parts.remove(&frame.id) {
            None => {}
            Some(Some(mut body)) if body.len() + frame.payload.len() <= UPLOAD_MAX => {
                body.extend_from_slice(&frame.payload);
                frame.payload = body;
            }
            Some(_) => {
                let too_large = Err(io::Error::other("request too large"));
                if let Err(error) = reply(&output, frame.id, too_large) {
                    break Err(error);
                }
                continue;
            }
        }
        if matches!(frame.kind, kind::EXEC_UNTIL | kind::FILE_UNTIL) {
            deadline = match request_deadline(&mut frame.payload, started) {
                Ok(at) => Some(at),
                Err(error) => break Err(error),
            };
            frame.kind = if frame.kind == kind::FILE_UNTIL {
                kind::FILE
            } else {
                kind::EXEC
            };
        }
        let sent = match frame.kind {
            kind::CANCEL => {
                uploads.cancel(frame.id);
                let running = running.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(job) = running.get(&frame.id) {
                    job.cancel();
                }
                Ok(())
            }
            kind::CREDIT => {
                let running = running.lock().unwrap_or_else(PoisonError::into_inner);
                // 命令已经结束，或载荷不合格式：丢弃。
                let more = Reader::new(&frame.payload).u32().ok();
                if let (Some(job), Some(more)) = (running.get(&frame.id), more) {
                    let mut credit = job.credit.lock().unwrap_or_else(PoisonError::into_inner);
                    *credit = credit.saturating_add(more as usize);
                    job.granted.notify_all();
                }
                Ok(())
            }
            kind::ANSWER => {
                let job = (running.lock().unwrap_or_else(PoisonError::into_inner))
                    .get(&frame.id)
                    .cloned();
                // 命令已经结束，或答复不合格式：没有等待它的一方，丢弃。
                if let (Some(job), Ok((ticket, reply))) = (job, read_answer(&frame.payload)) {
                    let waiting = (job.asks.lock())
                        .unwrap_or_else(PoisonError::into_inner)
                        .waiting
                        .remove(&ticket);
                    if let Some(waiting) = waiting {
                        let _ = waiting.send(reply);
                    }
                }
                Ok(())
            }
            kind::EXEC | kind::FILE => {
                start(frame, &output, &running, deadline, None);
                Ok(())
            }
            kind::CONNECT => {
                start_tunnel(frame, &output, &running);
                Ok(())
            }
            // 命令已经结束，或没有保持输入打开：丢弃。
            kind::INPUT | kind::INPUT_END => {
                let job = (running.lock().unwrap_or_else(PoisonError::into_inner))
                    .get(&frame.id)
                    .cloned();
                if let Some(job) = job {
                    let mut input = job.input.lock().unwrap_or_else(PoisonError::into_inner);
                    match frame.kind {
                        kind::INPUT => {
                            let overflow = match input.as_ref() {
                                Some(InputSender::Unbounded(tx)) => {
                                    let _ = tx.send(frame.payload);
                                    false
                                }
                                Some(InputSender::Bounded(tx)) => {
                                    tx.try_send(frame.payload).is_err()
                                }
                                None => false,
                            };
                            if overflow {
                                drop(input.take());
                                drop(input);
                                job.cancel();
                            }
                        }
                        _ => drop(input.take()),
                    }
                }
                Ok(())
            }
            kind::READ if reads_apart(&frame) => {
                read_apart(frame, &output);
                Ok(())
            }
            _ if reads_only(&frame) => {
                readers.push(frame);
                Ok(())
            }
            // 保存的内容分多帧到达，先按请求号存起来，收到结束的一帧才写入并应答。
            kind::SAVE_BEGIN => uploads.begin(frame.id, &frame.payload, &output),
            kind::SAVE_DATA => uploads.data(frame.id, frame.payload, &output),
            kind::SAVE_END => match uploads.end(frame.id) {
                transfer::EndUpload::AlreadyReplied => Ok(()),
                transfer::EndUpload::Failed(error) => reply(&output, frame.id, Err(error)),
                transfer::EndUpload::Ready(upload) if upload.remaining.is_some() => {
                    let until = match request_deadline(&mut frame.payload, started) {
                        Ok(until) => until,
                        Err(error) => break Err(error),
                    };
                    start(frame, &output, &running, Some(until), Some(upload));
                    Ok(())
                }
                transfer::EndUpload::Ready(upload) => {
                    background(&mut changes, &output, frame.id, move || {
                        finish_upload(upload, &frame.payload)
                    });
                    Ok(())
                }
            },
            // 含修改的成批请求按顺序在这里执行。
            kind::BATCH => reply(&output, frame.id, batch(&frame.payload)),
            // 大的文件和目录要用很久，不占住读取请求的线程。
            kind::COPY | kind::REMOVE_ALL => {
                background(&mut changes, &output, frame.id, move || handle(&frame));
                Ok(())
            }
            _ => reply(&output, frame.id, handle(&frame)),
        };
        if let Err(error) = sent {
            break Err(error);
        }
    };
    drain(&running);
    // 进程在本函数返回后退出：中途退出会留下残缺的副本。
    for change in changes {
        let _ = change.join();
    }
    result
}

/// 只有需要由服务端执行的限时请求才携带这个尾部。
fn request_deadline(payload: &mut Vec<u8>, started: Instant) -> io::Result<Instant> {
    let end = payload
        .len()
        .checked_sub(8)
        .ok_or_else(|| wire::invalid("missing request deadline"))?;
    let until = Duration::from_nanos(Reader::new(&payload[end..]).u64()?);
    payload.truncate(end);
    Ok(started + until.min(started.elapsed() + Duration::from_secs(600)))
}

/// 耗时的文件操作不占住收帧线程，断连时等这些写入完成。
fn background(
    changes: &mut Vec<thread::JoinHandle<()>>,
    output: &Output,
    id: u32,
    work: impl FnOnce() -> io::Result<Vec<u8>> + Send + 'static,
) {
    changes.retain(|change| !change.is_finished());
    let output = Arc::clone(output);
    changes.push(thread::spawn(move || {
        let _ = reply(&output, id, work());
    }));
}

/// 写出请求 `id` 的最终应答。
fn reply(output: &Output, id: u32, result: io::Result<Vec<u8>>) -> io::Result<()> {
    let (kind, payload) = match result {
        Ok(payload) if wire::fits_frame(&payload) => (kind::OK, payload),
        // 应答装不进一帧是这一个请求的错误：仍然应答，连接和其他请求不受影响。
        Ok(_) => {
            let error = io::Error::new(io::ErrorKind::InvalidInput, "reply too large");
            (kind::ERROR, wire::encode_error(&error))
        }
        Err(error) => (kind::ERROR, wire::encode_error(&error)),
    };
    output.write(kind, id, &payload, false)
}

/// 在新线程上运行 `frame` 请求的命令，结束时写出应答。
fn start(
    frame: Frame,
    output: &Output,
    running: &Running,
    deadline: Option<Instant>,
    upload: Option<Upload>,
) {
    let (sender, receiver) = mpsc::channel();
    let job = Arc::new(Job {
        deadline,
        input: Mutex::new(Some(InputSender::Unbounded(sender))),
        queued: Mutex::new(Some(receiver)),
        ..Job::default()
    });
    running
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(frame.id, Arc::clone(&job));
    let (output, running) = (Arc::clone(output), Arc::clone(running));
    thread::spawn(move || {
        let result = if let Err(error) = job.check() {
            Err(error)
        } else if frame.kind == kind::FILE || upload.is_some() {
            transfer::run(&frame, &job, &output, upload)
        } else {
            exec(&frame, &job, &output)
        };
        // 还在等答复的输入请求不会再有答复：置关闭并丢弃发送端，阻止后续并发插入永久阻塞。
        {
            let mut asks = job.asks.lock().unwrap_or_else(PoisonError::into_inner);
            asks.closed = true;
            asks.waiting.clear();
        }
        running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&frame.id);
        // 写不出去说明连接已断开，读取请求的线程会随之结束。
        let _ = reply(&output, frame.id, result);
    });
}

/// 强制结束所有运行中的命令，并等待它们的线程退出，最长 [`DRAIN`]。
fn drain(running: &Running) {
    let deadline = Instant::now() + DRAIN;
    loop {
        let left = {
            let running = running.lock().unwrap_or_else(PoisonError::into_inner);
            running.values().for_each(|job| job.cancel());
            running.len()
        };
        if left == 0 || Instant::now() >= deadline {
            return;
        }
        thread::sleep(DRAIN_POLL);
    }
}

/// 执行一个文件操作的请求，返回应答的载荷。
fn handle(frame: &Frame) -> io::Result<Vec<u8>> {
    let mut input = Reader::new(&frame.payload);
    match frame.kind {
        kind::PING => {
            input.finish()?;
            Ok(Vec::new())
        }
        kind::METADATA | kind::SYMLINK_METADATA => {
            let at = host_path::parse(input.bytes()?)?;
            input.finish()?;
            let metadata = match at {
                Wire::Root => root_metadata(),
                Wire::Path(path) if frame.kind == kind::METADATA => crate::fs::metadata(path)?,
                Wire::Path(path) => crate::fs::symlink_metadata(path)?,
            };
            Ok(wire::write_metadata(Writer::default(), &metadata).finish())
        }
        kind::OPEN => {
            let name = path(&mut input)?;
            let len = input.u32()?.min(wire::MAX_READ) as usize;
            input.finish()?;
            let real = real_path(&name)?;
            let mut metadata = crate::fs::metadata(&real)?;
            let mut data = Vec::new();
            if metadata.is_file() {
                let opened = crate::fs::open(&real, len)?;
                metadata = opened.metadata;
                data = opened.head;
            }
            Ok(wire::write_metadata(Writer::default(), &metadata)
                .bytes(&host_path::wire(&real))
                .bytes(&data)
                .finish())
        }
        kind::READ => {
            let (data, end) = read(&frame.payload)?;
            Ok(Writer::default().bytes(&data).u8(u8::from(end)).finish())
        }
        kind::READ_LINK => {
            let path = path(&mut input)?;
            input.finish()?;
            let target = crate::fs::read_link(path)?;
            Ok(Writer::default().bytes(&host_path::wire(&target)).finish())
        }
        kind::CREATE_DIR => {
            let path = path(&mut input)?;
            let all = input.u8()? != 0;
            input.finish()?;
            if all {
                crate::fs::create_dir_all(path)?;
            } else {
                crate::fs::create_dir(path)?;
            }
            Ok(Vec::new())
        }
        kind::CREATE_NEW | kind::WRITE => {
            let path = path(&mut input)?;
            let contents = input.bytes()?;
            input.finish()?;
            if frame.kind == kind::CREATE_NEW {
                crate::fs::create_new(path, contents)?;
            } else {
                crate::fs::write(path, contents)?;
            }
            Ok(Vec::new())
        }
        kind::RENAME | kind::COPY | kind::COPY_SYMLINK => {
            let (from, to) = (path(&mut input)?, path(&mut input)?);
            input.finish()?;
            match frame.kind {
                kind::RENAME => crate::fs::rename(from, to)?,
                kind::COPY_SYMLINK => crate::fs::copy_symlink(from, to)?,
                _ => return Ok(Writer::default().u64(crate::fs::copy(from, to)?).finish()),
            }
            Ok(Vec::new())
        }
        kind::SET_MODE => {
            let (path, mode) = (path(&mut input)?, input.u32()?);
            input.finish()?;
            crate::fs::set_mode(path, mode)?;
            Ok(Vec::new())
        }
        kind::SYMLINK => {
            let target = input.bytes()?.to_vec();
            let link = path(&mut input)?;
            input.finish()?;
            symlink(&target, &link)?;
            Ok(Vec::new())
        }
        kind::REMOVE_FILE => {
            let path = path(&mut input)?;
            input.finish()?;
            crate::fs::remove_file(path)?;
            Ok(Vec::new())
        }
        kind::REMOVE_ALL => {
            let path = path(&mut input)?;
            input.finish()?;
            crate::fs::remove_all(path)?;
            Ok(Vec::new())
        }
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unknown request",
        )),
    }
}

/// 执行读取请求 `payload`（路径、偏移、长度），返回读到的数据和是否已到文件末尾。
fn read(payload: &[u8]) -> io::Result<(Vec<u8>, bool)> {
    let mut input = Reader::new(payload);
    let path = path(&mut input)?;
    let (offset, len) = (input.u64()?, input.u32()?);
    input.finish()?;
    if len > wire::MAX_READ {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "read too large",
        ));
    }
    // `fs::open` 先拒绝命名管道、设备和目录，不占住执行请求的线程。
    let handle = crate::fs::open(path, 0)?.into_handle();
    let len = len as usize;
    let mut data = vec![0; len + 1];
    let read = handle.read_full(offset, &mut data)?;
    data.truncate(read.min(len));
    Ok((data, read <= len))
}

/// 读取请求的长度超过多少字节时分段应答（字节，256 KiB，与保存时一段的大小相同）。
///
/// 一帧在写完之前占着应答的一端：整段数据作为一帧时，带宽有限的连接上别的请求要等它写完。
/// 分成几段、在另一个线程上写出，别的应答可以排在两段之间。
const READ_PART: usize = 256 << 10;

/// 是否读取请求 `frame` 的长度超过 [`READ_PART`]；载荷不合格式时为假，由通常的流程应答错误。
fn reads_apart(frame: &Frame) -> bool {
    let mut input = Reader::new(&frame.payload);
    let len = (|| {
        input.bytes()?;
        input.u64()?;
        input.u32()
    })();
    len.is_ok_and(|len| len as usize > READ_PART)
}

/// 在新线程上执行读取请求 `frame`：数据分成不超过 [`READ_PART`] 的几段，前面各段作为
/// [`kind::CHUNK`] 写出，最后一段连同是否已到末尾作为应答。
fn read_apart(frame: Frame, output: &Output) {
    let output = Arc::clone(output);
    thread::spawn(move || {
        let result = read(&frame.payload).and_then(|(data, end)| {
            let mut rest = data.as_slice();
            while rest.len() > READ_PART {
                let (part, later) = rest.split_at(READ_PART);
                output.write(kind::CHUNK, frame.id, part, true)?;
                rest = later;
            }
            Ok(Writer::default().bytes(rest).u8(u8::from(end)).finish())
        });
        let (kind, payload) = match result {
            Ok(payload) => (kind::OK, payload),
            Err(error) => (kind::ERROR, wire::encode_error(&error)),
        };
        // 写不出去说明连接已断开，读取请求的线程会随之结束。
        let _ = output.write(kind, frame.id, &payload, true);
    });
}

/// 一次保存中留在内存里的内容上限（字节，64 MiB），超过后转存到磁盘上。
///
/// 全部在内存中的文档不超过 `LARGE_FILE`（16 MiB），按其他编码写出时可能更大（UTF-16 至多为
/// UTF-8 的两倍）；取其四倍，文档的保存都在内存中收齐。更大的内容（传到这台主机上的文件）
/// 写进目标目录里的临时文件，对方无法让本进程无限占用内存。
use wire::UPLOAD_MAX;

/// 读出请求中的路径，换算为主机上的路径（见 [`host_path::native`]）。
fn path(input: &mut Reader<'_>) -> io::Result<PathBuf> {
    host_path::native(input.bytes()?)
}

/// 返回 `path` 不经过符号链接的真实路径；Windows 上去掉 `\\?\` 前缀，与协议中的写法一致。
fn real_path(path: &Path) -> io::Result<PathBuf> {
    #[allow(
        clippy::disallowed_methods,
        reason = "服务进程访问所在主机本身的文件，Windows 上的前缀随后去掉"
    )]
    let real = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    let real = host_path::native(&host_path::wire(&real))?;
    Ok(real)
}

/// 创建指向 `target`（协议中的写法）的符号链接 `link`。
///
/// Windows 上链接分为指向目录的和指向文件的两种，按目标此刻是否为目录选择；创建符号链接需要
/// 相应的权限（管理员或开发人员模式）。
fn symlink(target: &[u8], link: &Path) -> io::Result<()> {
    let target = match target.first() {
        Some(b'/') => host_path::native(target)?,
        _ => PathBuf::from(host_path::os_string(target)?),
    };
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    {
        let target = PathBuf::from(target.to_string_lossy().replace('/', "\\"));
        let resolved = link
            .parent()
            .map_or(target.clone(), |dir| dir.join(&target));
        if std::fs::metadata(resolved).is_ok_and(|meta| meta.is_dir()) {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}

/// 返回 Windows 主机的根 `/` 之下的各个盘（名字如 `C:`）；Unix 主机上没有这一层，返回空。
fn drives() -> Vec<(std::ffi::OsString, crate::fs::Kind)> {
    #[cfg(windows)]
    return tree::drive_letters()
        .map(|letter| (format!("{letter}:").into(), crate::fs::Kind::Dir))
        .collect();
    #[cfg(unix)]
    return Vec::new();
}

/// Windows 主机的根 `/` 的属性：一个目录，其中是各个盘。
fn root_metadata() -> crate::fs::Metadata {
    crate::fs::Metadata {
        kind: crate::fs::Kind::Dir,
        len: 0,
        modified: None,
        changed: None,
        readonly: true,
        unix: None,
        identity: None,
    }
}

/// 依次执行 [`kind::BATCH`] 中的各个请求，把各自的结果编码进一个应答。
fn batch(payload: &[u8]) -> io::Result<Vec<u8>> {
    let mut input = Reader::new(payload);
    let mut out = Writer::default();
    let mut size = 0;
    for _ in 0..input.u32()? {
        let (kind, payload) = (input.u8()?, input.bytes()?.to_vec());
        let result = match kind {
            // 这些类型不由 `handle` 执行，或有多帧的应答。
            kind::EXEC
            | kind::CONNECT
            | kind::CANCEL
            | kind::READ_DIR
            | kind::BATCH
            | kind::PART
            | kind::SAVE_BEGIN
            | kind::SAVE_DATA
            | kind::SAVE_END => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "request cannot be batched",
            )),
            _ if size > wire::MAX_READ as usize => Err(io::Error::other("batch too large")),
            _ => handle(&Frame {
                kind,
                id: 0,
                payload,
            }),
        };
        let (ok, body) = match result {
            Ok(body) => (true, body),
            Err(error) => (false, wire::encode_error(&error)),
        };
        // 每项除内容外还有 1 字节的结果和 4 字节的长度。
        size += 1 + 4 + body.len();
        out = out.u8(u8::from(ok)).bytes(&body);
    }
    input.finish()?;
    Ok(out.finish())
}

/// 列目录失败的两种情况：请求本身失败（应答错误后继续），或应答写不出去（连接已断开）。
enum Failure {
    Request(io::Error),
    Output(io::Error),
}

/// 列出 `frame` 请求的目录，各项的种类与名字分批写成 [`kind::CHUNK`]，每批不超过 [`CHUNK`]
/// 字节；最终的应答由调用方写出。无法取得种类的项不列出。
fn list(frame: &Frame, output: &Output) -> Result<(), Failure> {
    let entries = (|| {
        let mut input = Reader::new(&frame.payload);
        let at = host_path::parse(input.bytes()?)?;
        input.finish()?;
        Ok(match at {
            Wire::Path(path) => (crate::fs::read_dir(path)?.flatten())
                .map(|entry| (entry.name, entry.kind))
                .collect(),
            Wire::Root => drives(),
        })
    })()
    .map_err(Failure::Request)?;
    let send = |count: u32, items: Writer| {
        let mut payload = Writer::default().u32(count).finish();
        payload.extend_from_slice(&items.finish());
        output
            .write(kind::CHUNK, frame.id, &payload, true)
            .map_err(Failure::Output)
    };
    let (mut count, mut size, mut items) = (0u32, 0usize, Writer::default());
    for (name, entry_kind) in entries {
        let name = host_path::bytes(&name);
        items = items.u8(wire::kind_byte(entry_kind)).bytes(&name);
        count += 1;
        size += name.len() + 5;
        if size >= CHUNK {
            send(count, std::mem::take(&mut items))?;
            (count, size) = (0, 0);
        }
    }
    if count > 0 {
        send(count, items)?;
    }
    Ok(())
}

/// 解析 [`kind::ANSWER`] 的载荷：请求的编号和答复（没有答复时为 `None`）。
fn read_answer(payload: &[u8]) -> io::Result<(u32, Option<Vec<u8>>)> {
    let mut input = Reader::new(payload);
    let (ticket, answered) = (input.u32()?, input.u8()? != 0);
    let reply = input.bytes()?.to_vec();
    input.finish()?;
    Ok((ticket, answered.then_some(reply)))
}

/// 返回服务进程自身的程序，用来再次启动它。
///
/// 另一个版本连接到这台主机时会删除本进程的程序文件。Linux 上此时返回 `/proc` 中的链接，文件
/// 删除之后经它仍然可以启动程序。
fn this_program() -> io::Result<PathBuf> {
    let program = std::env::current_exe()?;
    if cfg!(target_os = "linux") && !program.exists() {
        let link = PathBuf::from(format!("/proc/{}/exe", std::process::id()));
        if link.exists() {
            return Ok(link);
        }
    }
    Ok(program)
}

/// 使 `command` 启动的旧版 `ssh` 也运行 `SSH_ASKPASS` 指定的程序，只在 Windows 上生效。
///
/// OpenSSH 8.4 之前的版本不识别 `SSH_ASKPASS_REQUIRE`，没有 `DISPLAY` 时改从控制台读取，而命令的
/// 控制台没有窗口，用户无从输入。这里在没有 `DISPLAY` 时补上一个占位的值。
pub fn set_askpass_display(command: &mut Command) {
    if cfg!(windows) && std::env::var_os("DISPLAY").is_none() {
        command.env("DISPLAY", "winc");
    }
}

/// 运行 `frame` 请求的命令：输出分段写到 `output`，结束时返回退出码；`job` 被要求结束时
/// 强制结束命令并返回 [`io::ErrorKind::Interrupted`]。
fn exec(frame: &Frame, job: &Arc<Job>, output: &Output) -> io::Result<Vec<u8>> {
    let cancelled = &job.cancelled;
    let mut input = Reader::new(&frame.payload);
    let text = |bytes: &[u8]| -> io::Result<()> {
        if bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "NUL in command",
            ));
        }
        Ok(())
    };
    let program = input.bytes()?;
    text(program)?;
    let cwd = input.bytes()?;
    let cwd = if cwd.is_empty() {
        None
    } else {
        match host_path::parse(cwd)? {
            host_path::Wire::Path(path) => Some(path),
            host_path::Wire::Root => None,
        }
    };
    let mut args = Vec::new();
    for _ in 0..input.u32()? {
        let arg = input.bytes()?;
        text(arg)?;
        args.push(host_path::os_string(arg)?);
    }
    let mut env = Vec::new();
    for _ in 0..input.u32()? {
        let (name, value) = (input.bytes()?, input.bytes()?);
        text(name)?;
        text(value)?;
        if name.is_empty() || name.contains(&b'=') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid variable name",
            ));
        }
        env.push((host_path::os_string(name)?, host_path::os_string(value)?));
    }
    let mut command = if program == wire::SELF {
        Command::new(this_program()?)
    } else if program.first() == Some(&b'/') {
        Command::new(host_path::native(program)?)
    } else {
        let name = host_path::os_string(program)?;
        #[cfg(windows)]
        let name = program_path(name, &env)?;
        Command::new(name)
    };
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command.args(args).envs(env);
    let stdin = input.bytes()?.to_vec();
    let ask = input.u8()? != 0;
    let paced = input.u8()? != 0;
    let open = input.u8()? != 0;
    input.finish()?;
    if paced {
        // 枚举从一页开始，先发空帧供客户端估算往返时间，不等待子进程扫描目录。
        let initial = if program == wire::SELF && command.get_args().eq([wire::FILES]) {
            let ack = Writer::default().u8(kind::STDOUT).bytes(&[]).finish();
            output.write(kind::CHUNK, frame.id, &ack, true)?;
            schedule::SHORT as usize
        } else {
            wire::WINDOW
        };
        *job.credit.lock().unwrap_or_else(PoisonError::into_inner) = initial;
    }
    #[cfg(feature = "test-support")]
    if program == wire::SELF
        && let Some(run) =
            (command.get_args().next()).and_then(|name| builtin(&host_path::bytes(name)))
    {
        return run_builtin(run, stdin, (frame.id, output), job, paced);
    }
    // 命令需要用户输入时运行服务进程自身来提问（`git` 和它启动的 `ssh` 各认一个变量）；
    // `SSH_ASKPASS_REQUIRE` 使 `ssh` 不依赖控制终端。通道随命令结束而关闭。
    // 通道建不起来（临时目录不可写）时命令仍然运行，只是需要输入时会失败。
    let relay = ask
        .then(|| Relay::open(frame.id, job, output).ok())
        .flatten();
    if let Some(relay) = &relay {
        let this = this_program()?;
        command
            .env("GIT_ASKPASS", &this)
            .env("SSH_ASKPASS", &this)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(super::ASKPASS_SOCKET, relay.address());
        set_askpass_display(&mut command);
    }

    // 取消时连同命令启动的子进程一起结束，否则子进程继续占着输出的管道。
    Tree::prepare(&mut command);
    job.check()?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    *job.tree.lock().unwrap_or_else(PoisonError::into_inner) = Tree::of(&child);
    // 启动之前就被要求结束：那时还没有可以结束的进程。
    if cancelled.load(Ordering::Relaxed) {
        job.cancel();
    }
    // 输入在单独的线程上写入并关闭：命令在读完输入之前就写满输出时，两边不会互相等待。保持
    // 输入打开的命令此后接着写入随 `INPUT` 到达的内容，直到输入被关闭或命令结束。
    let more = (job.queued.lock().unwrap_or_else(PoisonError::into_inner)).take();
    let more = more.filter(|_| open);
    if !open {
        drop(
            job.input
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
    }
    let writer = child.stdin.take().map(|mut pipe| {
        thread::spawn(move || {
            if pipe.write_all(&stdin).is_err() {
                return;
            }
            for chunk in more.into_iter().flatten() {
                if pipe.write_all(&chunk).and_then(|()| pipe.flush()).is_err() {
                    return;
                }
            }
        })
    });
    let (done, pumped) = mpsc::channel();
    let pumps = [
        (child.stdout.take()).map(|pipe| {
            let to = (frame.id, output);
            pump(pipe, kind::STDOUT, to, job, paced, done.clone())
        }),
        (child.stderr.take()).map(|pipe| {
            let to = (frame.id, output);
            pump(pipe, kind::STDERR, to, job, paced, done.clone())
        }),
    ];
    drop(done);
    // 被要求结束时进程组由 `Job::cancel` 结束，这里随之返回。
    let observed = if let Some(until) = job.deadline {
        loop {
            match Tree::observe(&mut child, false) {
                Ok(true) => break Ok(()),
                Err(error) => break Err(error),
                Ok(false) => {}
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || cancelled.load(Ordering::Relaxed) {
                job.cancel();
                let _ = child.kill();
                break Tree::observe(&mut child, true).map(drop);
            }
            thread::sleep(left.min(Duration::from_millis(10)));
        }
    } else {
        Tree::observe(&mut child, true).map(drop)
    };
    if observed.is_err() {
        *job.tree.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
    drop(
        job.input
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(),
    );
    drain_output(job, &pumped, GRACE);
    // 已结束的线程立即返回；仍在读取的线程和写入输入的线程不再等待，随管道关闭自行结束。
    for thread in pumps.into_iter().flatten().chain(writer) {
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
    // 先撤掉供取消使用的进程组，再回收组长。此后的信号不能落到已被复用的进程号。
    *job.tree.lock().unwrap_or_else(PoisonError::into_inner) = None;
    let status = child.wait();
    observed?;
    let status = status?;
    job.check()?;
    Ok(Writer::default()
        .u8(u8::from(status.code().is_some()))
        .u32(status.code().unwrap_or(0).cast_unsigned())
        .finish())
}

/// 按命令实际使用的环境查找程序；跳过相对 PATH 项，带非数字扩展名时不再回退 PATHEXT（避免 .bat/.cmd）。
#[cfg(windows)]
fn program_path(
    program: std::ffi::OsString,
    env: &[(std::ffi::OsString, std::ffi::OsString)],
) -> io::Result<std::ffi::OsString> {
    let named = Path::new(&program);
    if named.components().count() != 1 || named.has_root() {
        return Ok(program);
    }
    let get = |key: &str| {
        env.iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case(std::ffi::OsStr::new(key)))
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var_os(key))
    };
    let extensions = get("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    let dirs = get("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&dirs) {
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join(named);
        if let Some(ext) = named.extension() {
            if candidate.is_file() {
                return Ok(candidate.into_os_string());
            }
            if ext.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
                let mut exe = candidate.into_os_string();
                exe.push(".exe");
                if Path::new(&exe).is_file() {
                    return Ok(exe);
                }
            }
            continue;
        }
        for extension in extensions
            .to_string_lossy()
            .split(';')
            .filter(|e| !e.is_empty())
        {
            let mut path = candidate.clone().into_os_string();
            path.push(extension);
            if Path::new(&path).is_file() {
                return Ok(path);
            }
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

/// 端口转发和控制消息直接传输，不压缩隧道内的流量。
pub(super) fn write_frame(output: &Output, kind: u8, id: u32, payload: &[u8]) -> io::Result<()> {
    output.write_raw(kind, id, payload, schedule::bulk_frame(kind, payload.len()))
}

/// 只给遗留的管道读设置宽限期。已有分块还在传输时，不能让最终应答越过它。
/// 每个输出线程仅在退出时通知一次，最后一个发送端丢弃后立即结束等待。
fn drain_output(job: &Job, pumped: &mpsc::Receiver<()>, grace: Duration) {
    let mut killed = false;
    loop {
        if job.check().is_err() {
            job.cancel();
            return;
        }
        let wait = job.deadline.map_or(grace, |at| {
            grace.min(at.saturating_duration_since(Instant::now()))
        });
        match pumped.recv_timeout(wait) {
            Ok(()) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if job.sending.load(Ordering::Acquire) != 0 || job.expired() {
            continue;
        }
        if killed {
            return;
        }
        killed = true;
        let tree = job.tree.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tree) = tree.as_ref() {
            tree.kill();
        }
    }
}

/// 后台按需发送的命令单次写出的分片上限（16 KiB）：比 [`CHUNK`]（64 KiB）更小，让前台交互
/// 请求（列目录、打开文件等）能在相邻分片之间更快插队，减少高延迟 SSH 连接上的队头阻塞。
const PACED_CHUNK: usize = 16 << 10;

/// 在新线程上把 `pipe` 的内容分段写成来源为 `stream` 的 [`kind::CHUNK`]，直到管道关闭；`to` 是
/// 请求号和写应答的一端。
///
/// `paced` 时输出按需发送：每段发出之前等对端允许（[`Job::credit`]），写帧时通过
/// [`Replies::write`] 让位给前台请求。
fn pump(
    mut pipe: impl Read + Send + 'static,
    stream: u8,
    (id, output): (u32, &Output),
    job: &Arc<Job>,
    paced: bool,
    done: mpsc::Sender<()>,
) -> thread::JoinHandle<()> {
    let (output, job) = (Arc::clone(output), Arc::clone(job));
    let chunk = if paced { PACED_CHUNK } else { CHUNK };
    thread::spawn(move || {
        let mut buffer = vec![0; chunk];
        loop {
            let read = match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            job.sending.fetch_add(1, Ordering::AcqRel);
            let sent = job.check().is_ok() && (!paced || allowed(&job, read)) && {
                let payload = Writer::default().u8(stream).bytes(&buffer[..read]).finish();
                output.write(kind::CHUNK, id, &payload, paced).is_ok()
            };
            job.sending.fetch_sub(1, Ordering::Release);
            if !sent {
                break;
            }
        }
        let _ = done.send(());
    })
}

/// 等待并扣除发送 `bytes` 字节所需的额度，命令被取消时返回假。
fn allowed(job: &Job, bytes: usize) -> bool {
    let cancelled = || job.cancelled.load(Ordering::Relaxed);
    let mut credit = job.credit.lock().unwrap_or_else(PoisonError::into_inner);
    while *credit < bytes && !cancelled() {
        credit = (job.granted.wait(credit)).unwrap_or_else(PoisonError::into_inner);
    }
    if cancelled() {
        return false;
    }
    *credit -= bytes;
    true
}

/// 测试中代替服务进程自身一条命令的函数：读入命令的标准输入，把输出写到第二个参数。
///
/// 测试里的服务进程运行在测试程序之内（见 `Connection::over`），没有可以再次运行的服务进程程序；
/// 登记过的命令（见 [`register_builtin`]）改在本进程的线程上运行，输出照常分段、按需发送。
#[cfg(feature = "test-support")]
pub type Builtin = fn(&[u8], &mut (dyn Write + Send)) -> io::Result<()>;

/// 登记过的命令：名字（`Exec::this_server` 之后的第一个参数）和代替它的函数。
#[cfg(feature = "test-support")]
static BUILTINS: Mutex<Vec<(&str, Builtin)>> = Mutex::new(Vec::new());

/// 登记服务进程自身的命令 `name` 在测试中的实现；同名的已登记过时不变。
#[cfg(feature = "test-support")]
pub fn register_builtin(name: &'static str, run: Builtin) {
    let mut builtins = BUILTINS.lock().unwrap_or_else(PoisonError::into_inner);
    if !builtins.iter().any(|(known, _)| *known == name) {
        builtins.push((name, run));
    }
}

/// 返回登记过的命令 `name` 的实现。
#[cfg(feature = "test-support")]
fn builtin(name: &[u8]) -> Option<Builtin> {
    let builtins = BUILTINS.lock().unwrap_or_else(PoisonError::into_inner);
    (builtins.iter())
        .find(|(known, _)| known.as_bytes() == name)
        .map(|&(_, run)| run)
}

/// 在新线程上运行登记过的命令 `run`，输出经管道交给读取输出的线程，与运行程序时一样分段、按需
/// 发送；结束时返回退出码（`run` 出错时为 1）。
#[cfg(feature = "test-support")]
fn run_builtin(
    run: Builtin,
    stdin: Vec<u8>,
    (id, output): (u32, &Output),
    job: &Arc<Job>,
    paced: bool,
) -> io::Result<Vec<u8>> {
    let (reader, mut writer) = io::pipe()?;
    let (done, _) = mpsc::channel();
    let reading = pump(reader, kind::STDOUT, (id, output), job, paced, done);
    let worker = thread::spawn(move || run(&stdin, &mut writer).is_ok());
    // 输出读完（命令结束），或被要求结束时读取的线程停下；此后命令再写输出就会失败。
    let _ = reading.join();
    if job.cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    let succeeded = worker.join().unwrap_or(false);
    Ok(Writer::default().u8(1).u32(u32::from(!succeeded)).finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_waits_for_a_chunk_blocked_behind_another_writer() {
        for paced in [false, true] {
            let (mut input, writer) = io::pipe().unwrap();
            let output = Arc::new(Replies {
                writer: Mutex::new(Box::new(writer)),
                turns: Default::default(),
                compression: false,
            });
            let held = output.turns.acquire(false);
            let job = Arc::new(Job::default());
            *job.credit.lock().unwrap() = wire::WINDOW;
            let (done, pumped) = mpsc::channel();
            let reader = pump(&b"tail"[..], kind::STDOUT, (7, &output), &job, paced, done);
            let limit = Instant::now() + Duration::from_secs(2);
            while job.sending.load(Ordering::Acquire) == 0 {
                assert!(Instant::now() < limit);
                thread::yield_now();
            }

            // 输出已经离开命令管道，等写入的时间超过两次宽限期也不能发出成功回执。
            let (sent, received) = mpsc::channel();
            let finished = thread::spawn(move || {
                drain_output(&job, &pumped, Duration::from_millis(2));
                sent.send(()).unwrap();
            });
            assert_eq!(
                received.recv_timeout(Duration::from_millis(20)),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
            drop(held);
            received.recv_timeout(Duration::from_secs(2)).unwrap();
            finished.join().unwrap();
            reader.join().unwrap();
            let frame = wire::read_frame(&mut input).unwrap().unwrap();
            assert_eq!(frame.kind, kind::CHUNK);
            assert!(frame.payload.ends_with(b"tail"));
        }
    }
}
