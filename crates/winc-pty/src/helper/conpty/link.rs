//! 保留的终端的连接：一对命名管道，读写各用一条，阻塞的读不占用写的句柄。
//!
//! 管道的名字取自地址的文件名，文件本身只表示地址仍在使用。名字全机可见，两端都验证对方属于同一
//! 用户、完整性级别相同，并且两条管道连着同一个进程。

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER,
    TokenIntegrityLevel, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::{Buffer, Outgoing, read_in_background, take, wake, wide, write_in_background};

/// 一条管道缓冲区的大小（字节，64 KiB）。
const PIPE_BUFFER: u32 = 64 << 10;

/// 地址 `path` 的一条管道的名字，`side` 区分方向。两个辅助进程的版本可能不同，名字不随版本变化。
fn name(path: &Path, side: &str) -> String {
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    format!(r"\\.\pipe\winc-terminal-{file}-{side}")
}

/// 等待接回的地址，丢弃时删掉它的文件。
pub struct Listener {
    path: PathBuf,
    /// 等待连接的线程放入的最近一个连接。
    accepted: Arc<Mutex<Option<Stream>>>,
}

impl Listener {
    /// 在 `path` 上建立地址，并在后台等待连接。
    ///
    /// # Errors
    ///
    /// 管道已存在，或者无法建立管道、文件时返回对应的 `std::io::Error`。
    pub fn bind(path: PathBuf) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut pipes = create(&path, FILE_FLAG_FIRST_PIPE_INSTANCE)?;
        File::create(&path)?;
        let accepted = Arc::<Mutex<Option<Stream>>>::default();
        let (address, slot) = (path.clone(), Arc::clone(&accepted));
        std::thread::Builder::new().spawn(move || {
            loop {
                let connected = accept(&pipes);
                // 先建好下一对管道，期间到达的连接不会找不到地址。
                let Ok(next) = create(&address, 0) else {
                    return;
                };
                let (input, output) = std::mem::replace(&mut pipes, next);
                if connected && trusted(&input, &output, GetNamedPipeClientProcessId) {
                    let stream = Stream::new(input, output);
                    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(stream);
                    wake();
                }
            }
        })?;
        Ok(Self { path, accepted })
    }

    /// 取出最近一个已经到达的连接。
    pub fn accept(&mut self) -> Option<Stream> {
        (self.accepted.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// 地址的文件是否仍然存在。
    pub fn exists(&self) -> bool {
        self.path.exists()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 一个连接，读写都由后台线程进行，不等待。
pub struct Stream {
    input: Arc<Buffer>,
    output: Arc<Outgoing>,
}

impl Stream {
    fn new(input: File, output: File) -> Self {
        let buffer = Arc::<Buffer>::default();
        read_in_background(input, Arc::clone(&buffer));
        Self {
            input: buffer,
            output: write_in_background(output),
        }
    }

    /// 取走已经读到的字节，对方断开时返回 `Ok(0)`。
    ///
    /// # Errors
    ///
    /// 没有数据时返回 `io::ErrorKind::WouldBlock`。
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        take(&self.input, buf)
    }

    /// 把 `buf` 开头的一段交给写线程，返回交出的个数。
    ///
    /// # Errors
    ///
    /// 见 [`Outgoing::write`]。
    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        self.output.write(buf)
    }

    /// [`Self::write`] 收下的字节是否都已写出，断开连接不会丢失它们。
    pub fn written(&self) -> bool {
        self.output.lock().0.is_none()
    }

    /// 等待片刻，最多 `timeout`，期间后台线程继续读写。
    pub fn wait(&self, _write: bool, timeout: Duration) {
        std::thread::sleep(timeout.min(Duration::from_millis(5)));
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.output.close();
        self.input.abandon();
    }
}

/// 连接地址 `path`。没有进程在等待时删掉留下的文件。
///
/// # Errors
///
/// 地址不存在、正被占用，或者对方不属于同一用户时返回对应的 `std::io::Error`。
pub fn connect(path: &Path) -> io::Result<Stream> {
    // 对方只能识别本进程的用户，不能以它的身份访问其他资源。
    let mut options = OpenOptions::new();
    options.custom_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION);
    let output = (options.clone().write(true))
        .open(name(path, "in"))
        .inspect_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                let _ = std::fs::remove_file(path);
            }
        })?;
    let input = options.read(true).open(name(path, "out"))?;
    if !trusted(&input, &output, GetNamedPipeServerProcessId) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(Stream::new(input, output))
}

/// 脱离主程序：关闭通往它的标准输出，此后不再写标准错误。
pub fn detach() {
    // SAFETY: 标准输出的句柄归本进程所有。先换成空句柄再关闭，标准库按没有标准输出处理，之后没有
    // 其他使用者。
    unsafe {
        let output = GetStdHandle(STD_OUTPUT_HANDLE);
        SetStdHandle(STD_OUTPUT_HANDLE, std::ptr::null_mut());
        SetStdHandle(STD_ERROR_HANDLE, std::ptr::null_mut());
        if !output.is_null() && output != INVALID_HANDLE_VALUE {
            CloseHandle(output);
        }
    }
}

/// 建立地址 `path` 的一对管道，返回（读，写）。
fn create(path: &Path, flags: u32) -> io::Result<(File, File)> {
    let open = |side, access| {
        let name = wide(&name(path, side));
        // SAFETY: 名字以 NUL 结尾，在调用期间有效。安全属性为空，使用默认的访问控制。
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                access | flags,
                PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUFFER,
                PIPE_BUFFER,
                0,
                std::ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: 句柄刚刚建立，只交给这一个 `File` 持有。
        Ok(unsafe { File::from_raw_handle(handle) })
    };
    Ok((
        open("in", PIPE_ACCESS_INBOUND)?,
        open("out", PIPE_ACCESS_OUTBOUND)?,
    ))
}

/// 等到一对管道都有对方连接，返回是否成功。
fn accept((input, output): &(File, File)) -> bool {
    [input, output].into_iter().all(|pipe| {
        // SAFETY: 同步管道的句柄在调用期间有效，不需要 `OVERLAPPED`。
        unsafe {
            ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) != 0
                || GetLastError() == ERROR_PIPE_CONNECTED
        }
    })
}

/// 两条管道的对方是否为同一个进程，并且与本进程属于同一用户。`peer` 取得对方的进程号。
fn trusted(
    input: &File,
    output: &File,
    peer: unsafe extern "system" fn(HANDLE, *mut u32) -> i32,
) -> bool {
    let pid = |pipe: &File| {
        let mut pid = 0;
        // SAFETY: 句柄来自仍然存活的 `pipe`，`pid` 是可写的本地变量。
        let found = unsafe { peer(pipe.as_raw_handle(), &mut pid) };
        (found != 0).then_some(pid)
    };
    pid(input).is_some_and(|other| pid(output) == Some(other) && same_user(other))
}

/// 进程 `pid` 是否与本进程属于同一用户、完整性级别相同，查不到时返回假。
fn same_user(pid: u32) -> bool {
    // SAFETY: 只请求查询权限，失败时返回空句柄。
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return false;
    }
    // SAFETY: 句柄是刚打开的，只交给这一个 `OwnedHandle` 持有。
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    // SAFETY: 返回的伪句柄总是有效，不需要关闭。
    let current = unsafe { GetCurrentProcess() };
    [TokenUser, TokenIntegrityLevel].into_iter().all(|class| {
        let theirs = token_information(process.as_raw_handle(), class);
        let (Some(theirs), Some(ours)) = (theirs, token_information(current, class)) else {
            return false;
        };
        // SAFETY: 两块缓冲区由系统按 `class` 填好，开头都是 `SID_AND_ATTRIBUTES`，与 `TOKEN_USER`
        // 相同，对齐足够。其中的 SID 指向仍然存活的缓冲区。
        unsafe {
            let sid = |buffer: &[u64]| (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            EqualSid(sid(&theirs), sid(&ours)) != 0
        }
    })
}

/// 查询进程 `process` 的令牌信息 `class`（用户或完整性级别）。
fn token_information(process: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Option<[u64; 16]> {
    let mut token = std::ptr::null_mut();
    // SAFETY: `process` 是有效的进程句柄，`token` 是可写的本地变量。
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    // SAFETY: 句柄是刚打开的，只交给这一个 `OwnedHandle` 持有。
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // 结构加上最长的 SID（68 字节）不超过 128 字节，`u64` 满足结构的对齐。
    let mut buffer = [0u64; 16];
    let mut needed = 0;
    // SAFETY: 缓冲区可写，长度如实给出。
    let found = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut needed,
        )
    };
    (found != 0).then_some(buffer)
}
