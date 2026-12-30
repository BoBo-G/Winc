//! 查询打开文件所在卷对当前用户可用的字节数。

use std::fs::File;
use std::io;
use std::path::Path;

/// 返回本机临时文件所在卷的标识和当前用户可用的字节数。标识仅用于进程内合并用量。
/// Windows 需要同时传入创建文件的目录。返回值只是采样，不能取代写入和刷新错误检查。
///
/// # Errors
///
/// 系统无法查询该文件或目录时返回 I/O 错误。
pub fn volume_space(file: &File, dir: &Path) -> io::Result<(u64, u64)> {
    query(file, dir)
}

#[cfg(unix)]
#[allow(unsafe_code, reason = "只在此处通过 fstatvfs 查询已打开文件的卷")]
fn query(file: &File, _dir: &Path) -> io::Result<(u64, u64)> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: 文件在调用期间保持打开，info 指向可写的 statvfs。
    if unsafe { libc::fstatvfs(file.as_raw_fd(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功返回后系统已初始化结构体。
    let info = unsafe { info.assume_init() };
    #[allow(clippy::unnecessary_cast, reason = "系统字段宽度随平台变化")]
    let available = (info.f_bavail as u64).saturating_mul(info.f_frsize as u64);
    Ok((file.metadata()?.dev(), available))
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "只在此处调用 Win32 查询卷号和用户可用空间")]
fn query(file: &File, dir: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetFileInformationByHandle,
    };

    let mut info = std::mem::MaybeUninit::uninit();
    let dir: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    // SAFETY: 文件在调用期间保持打开，info 和 available 是有效的输出位置，
    // 目录为以零结尾的宽字符串，不需要的两个输出参数允许为空。
    unsafe {
        if GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) == 0
            || GetDiskFreeSpaceExW(dir.as_ptr(), &raw mut available, null_mut(), null_mut()) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((
            u64::from(info.assume_init().dwVolumeSerialNumber),
            available,
        ))
    }
}
