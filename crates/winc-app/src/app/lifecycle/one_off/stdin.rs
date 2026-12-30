//! 标准输入只绑定文档标识。远端管道由创建它的集成脚本清理，绝不按终端报告的路径删文件。

use super::*;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use winc_backend::remote;

// 每路只缓存少量输入，按窗口消费速度向远端返还流量额度。不占用编辑器的短任务线程池。
const CHUNK: usize = 64 << 10;
const QUEUE: usize = 4;

pub(super) struct Input {
    receive: mpsc::Receiver<Piece>,
    pending: Arc<AtomicBool>,
    remote: Option<Arc<Cancel>>,
}

impl Input {
    pub(super) fn new(receive: mpsc::Receiver<Piece>) -> Self {
        Self {
            receive,
            pending: Arc::default(),
            remote: None,
        }
    }
}

/// 关闭标签或提前另存时，远端可能还在等待下一行。读线程只保留弱引用，不能延长任务寿命。
#[derive(Default)]
struct Cancel(Mutex<Option<remote::Stopper>>);

impl Drop for Cancel {
    fn drop(&mut self) {
        if let Some(stop) = self
            .0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            stop.stop();
        }
    }
}

impl App {
    pub(in crate::app) fn open_remote_stdin(&mut self, session: remote::Session, path: &[u8]) {
        self.close_settings();
        self.start_stdin(Some((session, path)));
        self.set_focus(Focus::Editor);
        self.relayout();
        self.ensure_caret_visible();
    }

    pub(super) fn start_stdin(&mut self, source: Option<(remote::Session, &[u8])>) {
        let id = self.editor.show_output_at(None, stdin_title(), "");
        let (send, receive) = mpsc::sync_channel(QUEUE);
        let mut input = Input::new(receive);
        let source = source.map(|(session, path)| {
            let control = input.remote.insert(Arc::default());
            (session, path.to_owned(), Arc::downgrade(control))
        });
        let pending = Arc::clone(&input.pending);
        let wake = self.link.proxy.clone();
        let run = move || {
            let emit = |piece| {
                if send.send(piece).is_err() {
                    return false;
                }
                if !pending.swap(true, Ordering::AcqRel)
                    && let Some(proxy) = &wake
                {
                    return proxy.send_event(UserEvent::StdinRead(id)).is_ok();
                }
                true
            };
            let result = match source {
                None => stream(&mut io::stdin().lock(), STDIN_LIMIT, false, emit),
                Some((session, path, control)) => read_remote(&session, &path, control, &emit),
            };
            let problem = match result {
                Ok(false) => None,
                Ok(true) => {
                    let size = STDIN_LIMIT >> 20;
                    Some(winc_i18n::t!("workspace-stdin-truncated", size = size))
                }
                Err(error) => Some(read_error(error)),
            };
            emit(Piece::Done(problem));
        };
        match std::thread::Builder::new()
            .name("winc-stdin".into())
            .spawn(run)
        {
            Ok(_) => {
                self.one_off.stdin.insert(id, input);
            }
            Err(error) => {
                if let Some(doc) = self.editor.document_mut(id) {
                    doc.make_untitled();
                }
                self.notify(NoticeKind::Error, read_error(error));
            }
        }
    }

    /// 一次最多消费队列容量。先解除唤醒合并，后续到达的块会安排下一次处理。
    pub(in crate::app) fn poll_stdin(&mut self, id: DocumentId) {
        let Some(input) = self.one_off.stdin.get(&id) else {
            return;
        };
        let Some(doc) = self.editor.document_mut(id) else {
            self.stop_stdin(id);
            return;
        };
        input.pending.store(false, Ordering::Release);
        let mut text = String::new();
        let mut done = None;
        for piece in input.receive.try_iter().take(QUEUE) {
            match piece {
                Piece::Text(t) if text.is_empty() => text = t,
                Piece::Text(t) => text.push_str(&t),
                Piece::Done(problem) => done = Some(problem),
            }
        }
        let follow = !text.is_empty()
            && doc.selection.is_empty()
            && doc.text().line_of(doc.selection.head) + 1 == doc.text().line_count();
        if !text.is_empty() {
            doc.append_output(&text);
            if follow {
                doc.selection = Selection::point(doc.text().end_pos());
            }
        } else if done.is_none() {
            return;
        }
        if let Some(problem) = done {
            doc.make_untitled();
            self.stop_stdin(id);
            if let Some(problem) = problem {
                self.notify(NoticeKind::Error, problem);
            }
        }
        if follow && self.editor.active().is_some_and(|d| d.id == id) {
            self.relayout();
            self.ensure_caret_visible();
        }
        self.request_redraw();
    }

    pub(in crate::app) fn reading_stdin(&self, id: DocumentId) -> bool {
        self.one_off.stdin.contains_key(&id)
    }

    pub(in crate::app) fn stop_stdin(&mut self, id: DocumentId) {
        self.one_off.stdin.remove(&id);
    }
}

fn read_error(error: io::Error) -> String {
    let error = error.to_string();
    winc_i18n::t!("workspace-stdin-read-failed", error = error)
}

// 路径单独传参，禁止把普通文件或符号链接当作管道。打开后写端即可删除目录项。
// 先发一字节表示已接通，空输入和长时间无输出也能与无人接收的管道区分。
const READ_PIPE: &str = r#"
[ -p "$1" ] && [ ! -L "$1" ] && [ ! -L "${1%/*}" ] || exit 1
exec 3< "$1" || exit 1
if [ -d /dev/fd ]; then [ -p /dev/fd/3 ] || exit 1; fi
printf .
exec cat -u <&3
"#;

fn read_remote(
    session: &remote::Session,
    path: &[u8],
    control: Weak<Cancel>,
    emit: &impl Fn(Piece) -> bool,
) -> io::Result<bool> {
    let exec = remote::Exec::new("sh")
        .arg("-c")
        .arg(READ_PIPE)
        .arg("winc-stdin")
        .arg(path);
    let mut reader = session.spawn_at_root(exec, &|| control.strong_count() == 0)?;
    // Running 已按窗口限流。按实际消费量截断，避免最后一帧越界时整帧丢失。
    // 只用命令退出码报告失败，不累积标准错误。
    reader.forward_stderr(|_| {});
    {
        let Some(cancel) = control.upgrade() else {
            return Ok(false);
        };
        *cancel
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reader.stopper());
    }
    // 集成脚本最多等待 30 秒。接通后允许 tail -f 等持续输入，关闭标签由 Stopper 解除等待。
    reader.read_until(Some(Instant::now() + Duration::from_secs(35)));
    let mut ready = [0];
    reader.read_exact(&mut ready)?;
    if ready != *b"." {
        return Err(io::ErrorKind::InvalidData.into());
    }
    reader.read_until(None);
    let truncated = stream(&mut reader, STDIN_LIMIT, true, emit)?;
    if let Some(cancel) = control.upgrade() {
        cancel
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
    if !truncated && reader.code() != Some(Some(0)) {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(truncated)
}

/// 本机达到上限直接停止。远端多读一个字节探测截断，丢弃 Running 时停止管道读取。
fn stream(
    reader: &mut impl Read,
    limit: usize,
    probe: bool,
    mut emit: impl FnMut(Piece) -> bool,
) -> io::Result<bool> {
    // 最多保留上次未读完的三个 UTF-8 字节，其余内容直接从读取缓冲区解码。
    let mut buf = vec![0; CHUNK + 3];
    let mut pending = 0;
    let mut remaining = limit;
    let result = loop {
        let want = CHUNK.min(remaining + usize::from(probe));
        let n = match reader.read(&mut buf[pending..pending + want]) {
            Ok(0) => break Ok(false),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => break Err(e),
        };
        let end = pending + n.min(remaining);
        let complete = winc_search::complete_prefix(&buf[..end]);
        if complete > 0 {
            let text = String::from_utf8_lossy(&buf[..complete]).into_owned();
            if !emit(Piece::Text(text)) {
                return Ok(false);
            }
            buf.copy_within(complete..end, 0);
        }
        pending = end - complete;
        if n > remaining || (!probe && n == remaining) {
            break Ok(true);
        }
        remaining -= n;
    };
    if pending > 0 {
        emit(Piece::Text(
            String::from_utf8_lossy(&buf[..pending]).into_owned(),
        ));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8], limit: usize, probe: bool) -> (String, bool) {
        let mut text = String::new();
        let truncated = stream(&mut &bytes[..], limit, probe, |piece| {
            let Piece::Text(part) = piece else {
                unreachable!()
            };
            text.push_str(&part);
            true
        })
        .unwrap();
        (text, truncated)
    }

    #[test]
    fn remote_stdin_uses_the_extra_byte_only_to_detect_overflow() {
        assert_eq!(read(b"abc", 3, true), ("abc".into(), false));
        assert_eq!(read(b"abcZ", 3, true), ("abc".into(), true));
        assert_eq!(read(b"abc", 3, false), ("abc".into(), true));
        assert_eq!(read("甲".as_bytes(), 2, true), ("�".into(), true));
    }

    #[test]
    fn remote_stdin_preserves_split_characters_even_after_invalid_bytes() {
        let mut bytes = vec![b'x'; CHUNK - 2];
        bytes[0] = 0xff;
        bytes.extend_from_slice("🙂\0行\r\n".as_bytes());
        assert_eq!(
            read(&bytes, bytes.len(), true),
            (String::from_utf8_lossy(&bytes).into_owned(), false)
        );
    }
}
