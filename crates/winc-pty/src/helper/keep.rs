//! 主程序退出后保留的终端：辅助进程脱离主程序继续运行它们，下一个辅助进程经本机的连接接回。
//!
//! 保留终端的一方持有伪终端，接回的一方像远端终端（`remote.rs`）一样只有终端仿真。连接上传送
//! [`RemoteRequest`] 和 [`RemoteEvent`]：接回时先发送还原屏幕的字节，此后转发程序的输出。

use super::*;
use winc_pty::protocol::Message;

/// 已发给接回的一方、它还没有处理的输出的字节上限（1 MiB）：达到后不再读伪终端。
const OUTPUT_WINDOW: usize = 1 << 20;
/// 对方没有任何回应时放弃连接的时长：地址上的终端可能正由另一个窗口使用。
const REPLY_WAIT: Duration = Duration::from_secs(2);
/// 没有接回的终端检查自己的地址是否仍然存在的间隔。
const CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// 一个终端的保留状态。
pub(super) struct Keep {
    /// 主程序退出后是否保留。
    on: bool,
    /// 等待接回的地址。只有持有伪终端的一方有。
    listener: Option<pty::Listener>,
    /// 与对方的连接。
    link: Option<Link>,
    /// 接回的终端改完尺寸后伪终端是否自己重画整个视口。
    repaints: bool,
    /// 已转发、对方还没有处理的输出字节数。
    unread: usize,
    /// 对方发来、还没有确认写进伪终端的输入字节数。
    unwritten: usize,
    /// 程序结束后为它的退出码，伪终端断开时为 `Some(None)`。
    end: Option<Option<i32>>,
    /// 上次检查地址的时刻。
    checked: Instant,
}

impl Keep {
    fn new(listener: Option<pty::Listener>, link: Option<Link>, repaints: bool) -> Self {
        Self {
            on: true,
            listener,
            link,
            repaints,
            unread: 0,
            unwritten: 0,
            end: None,
            checked: Instant::now(),
        }
    }
}

/// 与另一个辅助进程的连接。
struct Link {
    stream: pty::Stream,
    decoder: Decoder,
    /// 还没有写出去的字节。
    out: PendingInput,
}

impl Link {
    fn new(stream: pty::Stream) -> Self {
        Self {
            stream,
            decoder: Decoder::default(),
            out: PendingInput::default(),
        }
    }

    fn send(&mut self, message: &impl Message) {
        let mut bytes = Vec::new();
        message.encode(&mut bytes);
        self.out.extend(&bytes);
    }

    /// 写出现在写得进去的部分，连接已断开时返回假。
    fn flush(&mut self) -> bool {
        while !self.out.is_empty() {
            match self.stream.write(self.out.bytes()) {
                Ok(0) => return false,
                Ok(n) => self.out.advance(n),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return error.kind() == io::ErrorKind::WouldBlock,
            }
        }
        true
    }

    /// 取出已经到达的消息，并返回读到的字节数。连接已断开或数据不对时字节数为 `None`。
    fn receive<M: Message>(&mut self, buf: &mut [u8]) -> (Vec<M>, Option<usize>) {
        let mut read = 0;
        let mut open = loop {
            match self.stream.read(buf) {
                Ok(0) => break false,
                Ok(n) => {
                    self.decoder.push(&buf[..n]);
                    read += n;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => break error.kind() == io::ErrorKind::WouldBlock,
            }
        };
        let mut messages = Vec::new();
        loop {
            match self.decoder.next_message() {
                Ok(Some(message)) => messages.push(message),
                Ok(None) => break,
                Err(error) => {
                    eprintln!("winc-pty: {error}");
                    open = false;
                    break;
                }
            }
        }
        (messages, open.then_some(read))
    }

    /// 请对方关闭终端，等这条请求写完再断开。
    fn close(mut self) {
        self.send(&FromHelper::Remote {
            tab: 0,
            request: RemoteRequest::Close,
        });
        let deadline = Instant::now() + REPLY_WAIT;
        while self.flush()
            && !(self.out.is_empty() && self.stream.written())
            && Instant::now() < deadline
        {
            self.stream.wait(true, JOB_POLL);
        }
    }
}

fn event(event: RemoteEvent) -> ToHelper {
    ToHelper::Remote { tab: 0, event }
}

impl Tab {
    /// 本终端是否由另一个辅助进程接回，查询由它回答。
    pub(super) fn watched(&self) -> bool {
        (self.keep.as_ref()).is_some_and(|keep| keep.listener.is_some() && keep.link.is_some())
    }

    /// 接回的一方来不及处理输出，暂时不读伪终端。
    pub(super) fn paused(&self) -> bool {
        self.pty.is_some() && (self.keep.as_ref()).is_some_and(|keep| keep.unread >= OUTPUT_WINDOW)
    }

    /// 改完尺寸后伪终端是否自己重画整个视口，包括接回的终端的伪终端。
    pub(super) fn repaints(&self) -> bool {
        #[cfg(windows)]
        if self.pty.as_ref().is_some_and(Pty::repaints_on_resize) {
            return true;
        }
        self.keep.as_ref().is_some_and(|keep| keep.repaints)
    }

    /// 下次检查地址的时刻，不需要检查时为 `None`。
    pub(super) fn next_check(&self) -> Option<Instant> {
        let keep = self.keep.as_ref()?;
        (keep.listener.is_some() && keep.link.is_none()).then_some(keep.checked + CHECK_INTERVAL)
    }

    /// 向 `fds` 加入连接和等待接回的地址，只用来唤醒循环。
    #[cfg(unix)]
    pub(super) fn poll_link(&self, detached: bool, fds: &mut Vec<libc::pollfd>) {
        let Some(keep) = &self.keep else { return };
        if let Some(link) = &keep.link {
            let write = if link.out.is_empty() {
                0
            } else {
                libc::POLLOUT
            };
            fds.push(pollfd(link.stream.fd(), libc::POLLIN | write));
        } else if detached && let Some(listener) = &keep.listener {
            fds.push(pollfd(listener.fd(), libc::POLLIN));
        }
    }

    /// 转发终端仿真刚处理的输出。
    pub(super) fn forward(&mut self, bytes: &[u8]) {
        if !self.watched() {
            return;
        }
        if let Some(keep) = &mut self.keep
            && let Some(link) = &mut keep.link
        {
            keep.unread += bytes.len();
            link.send(&event(RemoteEvent::Output(bytes.to_vec())));
            self.process_due = true;
            self.process_recheck = true;
        }
    }

    /// 接受连接，先发送还原屏幕的字节。
    fn welcome(&mut self, stream: pty::Stream) {
        let repaints = self.repaints();
        let Some(keep) = &mut self.keep else { return };
        let mut link = Link::new(stream);
        link.send(&event(RemoteEvent::Attached {
            size: self.term.size(),
            nonces: self.term.nonces(),
            repaints,
            program: self.program.clone(),
            screen: self.term.snapshot(),
        }));
        if let Some(code) = keep.end {
            link.send(&event(RemoteEvent::End(code)));
        }
        (keep.unread, keep.unwritten) = (0, 0);
        keep.link = Some(link);
        self.process = None;
        self.process_checked = None;
        self.process_due = true;
    }
}

impl Helper {
    /// 设置是否保留终端 `id`，见 [`ToHelper::Keep`]。
    pub(super) fn keep(&mut self, id: u16, endpoint: Option<PathBuf>) {
        let Some(tab) = self.tabs.get_mut(&id) else {
            return;
        };
        if let Some(keep) = &mut tab.keep {
            keep.on = endpoint.is_some();
        } else if let Some(path) = endpoint
            && tab.pty.is_some()
        {
            match pty::Listener::bind(path) {
                Ok(listener) => tab.keep = Some(Keep::new(Some(listener), None, false)),
                Err(error) => eprintln!("winc-pty: {error}"),
            }
        }
        let on = tab.keep.as_ref().is_some_and(|keep| keep.on);
        self.send(&FromHelper::Kept { tab: id, on });
    }

    /// 接回地址 `path` 上保留的终端，作为标签 `id`。没有地址或没有可以接回的终端时返回假。
    pub(super) fn attach(
        &mut self,
        id: u16,
        path: Option<&PathBuf>,
        scrollback: u32,
        size: Size,
        record: Option<PathBuf>,
    ) -> bool {
        if self.tabs.contains_key(&id) {
            return false;
        }
        let Some(Ok(stream)) = path.map(|path| pty::connect(path)) else {
            return false;
        };
        let mut link = Link::new(stream);
        let mut deadline = Instant::now() + REPLY_WAIT;
        let (first, rest) = loop {
            let (messages, read) = link.receive::<ToHelper>(&mut self.buf);
            let mut messages = messages.into_iter();
            if let Some(ToHelper::Remote { event, .. }) = messages.next() {
                break (event, messages);
            }
            let now = Instant::now();
            match read {
                Some(0) if now >= deadline => return false,
                Some(0) => link.stream.wait(false, deadline - now),
                Some(_) => deadline = now + REPLY_WAIT,
                None => return false,
            }
        };
        let RemoteEvent::Attached {
            size: kept,
            nonces: [nonce, browser, editor],
            repaints,
            program,
            screen,
        } = first
        else {
            return false;
        };
        let nonces = nonce.map(|nonce| integration::Nonces {
            nonce,
            browser,
            editor,
        });
        let mut term = self.terminal(kept, scrollback, &[], (&[], false), nonces);
        #[cfg(windows)]
        term.set_msys(Msys::locate(&program));
        term.restore(&screen);
        let mut tab = Tab::new(term, None, false, record);
        tab.program = program;
        tab.remote = Some(Remote::default());
        tab.keep = Some(Keep::new(None, Some(link), repaints));
        resize(&mut tab, size, &mut self.buf);
        self.tabs.insert(id, tab);
        self.spawned = true;
        self.send(&FromHelper::Kept { tab: id, on: true });
        for message in rest {
            if let ToHelper::Remote { event, .. } = message {
                self.remote_event(id, event);
            }
        }
        true
    }

    /// 主程序已退出或连接已断开：保存各终端最近的输出，关闭不保留的终端，脱离主程序继续运行其余
    /// 的。没有要保留的终端、或者已经脱离时返回假。
    pub(super) fn detach(&mut self) -> bool {
        let kept = |tab: &Tab| {
            let keep = tab.keep.as_ref();
            tab.pty.is_some() && keep.is_some_and(|keep| keep.on && keep.listener.is_some())
        };
        if self.detached || !self.tabs.values().any(kept) {
            return false;
        }
        for (id, mut tab) in std::mem::take(&mut self.tabs) {
            record(&tab);
            if !kept(&tab) {
                self.release(id, tab, false);
                continue;
            }
            tab.record = None;
            tab.credit = false;
            tab.process_due = false;
            tab.process_until = None;
            self.tabs.insert(id, tab);
        }
        self.detached = true;
        self.out = Vec::new();
        pty::detach();
        true
    }

    /// 释放已经移除的终端 `tab`。`close` 为真时用户关闭了它，否则主程序正在退出，保留的终端不关闭。
    pub(super) fn release(&mut self, id: u16, tab: Tab, close: bool) {
        if let Some(pty) = tab.pty {
            self.close(pty);
        }
        match tab.keep {
            Some(Keep {
                on,
                listener: None,
                link: Some(link),
                ..
            }) if close || !on => link.close(),
            None if close && tab.remote.is_some() => self.send(&FromHelper::Remote {
                tab: id,
                request: RemoteRequest::Close,
            }),
            _ => {}
        }
    }

    /// 接受连接，处理连接上到达的消息，关闭地址已经删掉的终端。
    pub(super) fn serve_links(&mut self) {
        let kept = self.tabs.iter().filter(|(_, tab)| tab.keep.is_some());
        let ids: Vec<u16> = kept.map(|(&id, _)| id).collect();
        for id in ids {
            let Some(tab) = self.tabs.get_mut(&id) else {
                continue;
            };
            let Some(keep) = &mut tab.keep else { continue };
            match (&mut keep.listener, &mut keep.link) {
                (Some(_), Some(link)) => {
                    let (requests, open) = link.receive::<FromHelper>(&mut self.buf);
                    if open.is_none() {
                        keep.link = None;
                        keep.unread = 0;
                        keep.checked = Instant::now();
                        tab.process_due = false;
                        tab.process_until = None;
                    }
                    for request in requests {
                        if let FromHelper::Remote { request, .. } = request {
                            self.request(id, request);
                        }
                    }
                }
                (Some(listener), None) if self.detached => {
                    if let Some(stream) = listener.accept() {
                        tab.welcome(stream);
                    } else if keep.checked.elapsed() >= CHECK_INTERVAL {
                        keep.checked = Instant::now();
                        if !listener.exists()
                            && let Some(tab) = self.tabs.remove(&id)
                        {
                            self.release(id, tab, true);
                        }
                    }
                }
                (None, Some(link)) => {
                    let (events, open) = link.receive::<ToHelper>(&mut self.buf);
                    if open.is_none() {
                        keep.link = None;
                    }
                    for event in events {
                        if let ToHelper::Remote { event, .. } = event {
                            self.remote_event(id, event);
                        }
                    }
                    if open.is_none() {
                        self.remote_event(id, RemoteEvent::End(None));
                    }
                }
                _ => {}
            }
        }
    }

    /// 处理接回终端 `id` 的一方的请求。
    fn request(&mut self, id: u16, request: RemoteRequest) {
        let Some(tab) = self.tabs.get_mut(&id) else {
            return;
        };
        let Some(keep) = &mut tab.keep else { return };
        match request {
            RemoteRequest::Input(bytes) => {
                keep.unwritten += bytes.len();
                if tab.pty.is_some() && !tab.eof {
                    tab.input.extend(&bytes);
                    tab.process_until = Some(Instant::now() + PROCESS_GRACE);
                    tab.process_due = true;
                    write_input(tab);
                }
            }
            RemoteRequest::Resize(size) => resize(tab, size, &mut self.buf),
            RemoteRequest::Read(count) => {
                keep.unread = keep.unread.saturating_sub(count as usize);
            }
            RemoteRequest::Clear => tab.term.clear(),
            RemoteRequest::Close => {
                if let Some(tab) = self.tabs.remove(&id) {
                    self.release(id, tab, true);
                }
            }
            RemoteRequest::Start { .. } => {}
        }
    }

    /// 把消息 `message` 交给连接：脱离主程序后转告接回的一方，否则是对保留终端的一方的请求。返回
    /// 是否不再发给主程序。
    pub(super) fn relay(&mut self, message: &FromHelper) -> bool {
        let (id, event) = match message {
            FromHelper::Remote { tab, .. } if !self.detached => {
                let keep = self.tabs.get_mut(tab).and_then(|tab| tab.keep.as_mut());
                if let Some(Keep {
                    link: Some(link), ..
                }) = keep
                {
                    link.send(message);
                    return true;
                }
                return false;
            }
            _ if !self.detached => return false,
            FromHelper::Process { tab, name } => (tab, RemoteEvent::Process(name.clone())),
            FromHelper::Exited { tab, code, .. } => (tab, RemoteEvent::End(Some(*code))),
            FromHelper::Disconnected { tab } => (tab, RemoteEvent::End(None)),
            _ => return true,
        };
        if let Some(keep) = self.tabs.get_mut(id).and_then(|tab| tab.keep.as_mut()) {
            if let RemoteEvent::End(code) = event {
                keep.end = Some(code);
            }
            if let Some(link) = &mut keep.link {
                link.send(&self::event(event));
            }
        }
        true
    }

    /// 清空对方的屏幕和回滚缓冲。
    pub(super) fn clear_kept(tab: &mut Tab) {
        if let Some(Keep {
            listener: None,
            link: Some(link),
            ..
        }) = &mut tab.keep
        {
            link.send(&FromHelper::Remote {
                tab: 0,
                request: RemoteRequest::Clear,
            });
        }
    }

    /// 确认写进伪终端的输入，写出各连接上待发的字节。
    pub(super) fn flush_links(&mut self) {
        for tab in self.tabs.values_mut() {
            let Some(keep) = &mut tab.keep else { continue };
            let Some(link) = &mut keep.link else { continue };
            let written = keep.unwritten.saturating_sub(tab.input.len());
            if written > 0 {
                keep.unwritten -= written;
                link.send(&event(RemoteEvent::Written(written as u32)));
            }
            link.flush();
        }
    }
}
