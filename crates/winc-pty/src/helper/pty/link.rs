//! 保留的终端的连接：地址是一个只有本用户可以连接的 Unix 域套接字。

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 等待接回的地址，丢弃时删掉它的文件。
pub struct Listener {
    socket: UnixListener,
    path: PathBuf,
}

impl Listener {
    /// 在 `path` 上建立地址。
    ///
    /// # Errors
    ///
    /// 路径已存在、过长，或者无法建立套接字时返回对应的 `std::io::Error`。
    pub fn bind(path: PathBuf) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // SAFETY: `umask` 只改本进程的掩码。辅助进程是单线程的，期间没有其他文件建立。
        let mask = unsafe { libc::umask(0o177) };
        let socket = UnixListener::bind(&path);
        // SAFETY: 同上，恢复原来的掩码。
        unsafe { libc::umask(mask) };
        let listener = Self {
            socket: socket?,
            path,
        };
        listener.socket.set_nonblocking(true)?;
        Ok(listener)
    }

    /// 取出一个已经到达的连接。
    pub fn accept(&mut self) -> Option<Stream> {
        let (stream, _) = self.socket.accept().ok()?;
        stream.set_nonblocking(true).ok()?;
        Some(Stream(stream))
    }

    /// 地址的文件是否仍然存在。
    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    /// 有连接到达时可读的描述符。
    pub fn fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 一个连接，读写都不等待。
pub struct Stream(UnixStream);

impl Stream {
    /// 读取已经到达的字节，对方断开时返回 `Ok(0)`。
    ///
    /// # Errors
    ///
    /// 没有数据（`WouldBlock`）或读取失败时返回对应的 `std::io::Error`。
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        (&self.0).read(buf)
    }

    /// 写入 `buf` 开头写得进去的部分。
    ///
    /// # Errors
    ///
    /// 缓冲写满（`WouldBlock`）或写入失败时返回对应的 `std::io::Error`。
    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        (&self.0).write(buf)
    }

    /// [`Self::write`] 收下的字节是否都已写出，断开连接不会丢失它们。
    pub fn written(&self) -> bool {
        true
    }

    /// 最多等待 `timeout`，直到可读，`write` 为真时直到可写。
    pub fn wait(&self, write: bool, timeout: Duration) {
        let events = if write { libc::POLLOUT } else { libc::POLLIN };
        let mut fds = [libc::pollfd {
            fd: self.fd(),
            events,
            revents: 0,
        }];
        let _ = super::poll(&mut fds, timeout.as_millis() as i32 + 1);
    }

    /// 连接的描述符。
    pub fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

/// 连接地址 `path`。没有进程在等待时删掉留下的文件。
///
/// # Errors
///
/// 地址不存在或没有进程在等待时返回对应的 `std::io::Error`。
pub fn connect(path: &Path) -> io::Result<Stream> {
    let stream = UnixStream::connect(path).inspect_err(|error| {
        if error.kind() == io::ErrorKind::ConnectionRefused {
            let _ = std::fs::remove_file(path);
        }
    })?;
    stream.set_nonblocking(true)?;
    Ok(Stream(stream))
}

/// 脱离主程序：离开它的会话，标准输入输出改到 `/dev/null`，不再受启动它的终端关闭影响。
pub fn detach() {
    // SAFETY: `setsid` 只改变本进程所属的会话，已经是进程组组长时失败，没有其他影响。
    unsafe { libc::setsid() };
    let null = (std::fs::OpenOptions::new().read(true).write(true)).open("/dev/null");
    if let Ok(null) = null {
        for fd in 0..3 {
            // SAFETY: 两个描述符都有效。标准库不持有 0、1、2 的所有权，可以替换。
            unsafe { libc::dup2(null.as_raw_fd(), fd) };
        }
    }
    let _ = std::env::set_current_dir("/");
}
