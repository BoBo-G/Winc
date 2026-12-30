//! 从磁盘读取文件内容：按编码解码、大文件的行索引、远端大文件复制到本机，以及
//! `.properties` 文件的 Unicode 转义显示。

use super::*;

use super::super::progress::{Counted, ReadProgress};

fn open_for_load(
    path: &Path,
    sniff: usize,
    progress: Option<&ReadProgress>,
) -> Result<winc_backend::fs::Opened, OpenError> {
    let opened = match progress {
        Some(progress) => {
            winc_backend::fs::Opened::open_cancellable(path, sniff, &|| progress.is_cancelled())
        }
        None => winc_backend::fs::open(path, sniff),
    }?;
    if opened.metadata.len > OPEN_LIMIT
        && (!cfg!(target_pointer_width = "64") || winc_backend::is_remote(path))
    {
        return Err(OpenError::TooLarge(opened.metadata.len));
    }
    if let Some(progress) = progress {
        progress.begin(opened.metadata.len);
    }
    Ok(opened)
}

/// 探测后文件可能继续增长。UTF-8 流式构建、指定编码和识别失败后的重读共用同一上限，
/// 多读一个字节以区分恰好读完和被截断。重读时重新计数。
fn read_small<T>(
    opened: &mut winc_backend::fs::Opened,
    progress: Option<&ReadProgress>,
    read: impl FnOnce(&mut dyn Read) -> io::Result<T>,
) -> io::Result<T> {
    let mut input = Counted {
        inner: opened.reader()?,
        progress,
    }
    .take(LARGE_FILE + 1);
    let result = read(&mut input);
    if input.limit() == 0 {
        return Err(io::Error::other(t!("editor-original-changed")));
    }
    result
}

fn read_bytes(
    opened: &mut winc_backend::fs::Opened,
    progress: Option<&ReadProgress>,
) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(opened.metadata.len as usize);
    read_small(opened, progress, |reader| reader.read_to_end(&mut bytes))?;
    Ok(bytes)
}

/// 远端分块读取按路径重新打开文件，不能把替换前的首段同替换后的正文交给编辑器。
/// 本机和一次请求就已读完的远端文件没有这次往返，复核只取元数据和真实路径。
fn verify_remote_read(
    path: &Path,
    expected: Metadata,
    source: &loaded::Source,
    progress: Option<&ReadProgress>,
) -> io::Result<()> {
    let current = match progress {
        Some(p) => {
            winc_backend::fs::Opened::open_for_ranges_cancellable(path, &|| p.is_cancelled())
        }
        None => winc_backend::fs::open_for_ranges(path),
    }?;
    if current.metadata != expected || loaded::Source::opened(&current) != *source {
        return Err(io::Error::other(t!("editor-original-changed")));
    }
    Ok(())
}

fn verified_source(
    path: &Path,
    opened: &winc_backend::fs::Opened,
    progress: Option<&ReadProgress>,
) -> io::Result<loaded::Source> {
    let source = loaded::Source::opened(opened);
    if opened.needs_remote_ranges() {
        verify_remote_read(path, opened.metadata, &source, progress)?;
    }
    Ok(source)
}

/// 读入文件并按 `encoding` 解码（「通过编码重新打开」）。
///
/// 无法解码的字节替换为 U+FFFD，编码记为 `Lossy`；大文件使用支持按块读取的编码。修改时间
/// 和大小取自同一个已打开的文件、在读取内容之前获取：读取期间文件被其他程序修改时，记录的
/// 修改时间早于实际内容，之后的磁盘同步仍能发现这次修改。
pub(super) fn load_as(
    path: &Path,
    encoding: Encoding,
    progress: Option<&ReadProgress>,
    observe: impl FnOnce(&[u8]),
) -> Result<Loaded, OpenError> {
    // 开头两个字节用来判断有没有 UTF-16 的 BOM。
    let mut opened = open_for_load(path, 2, progress)?;
    let mtime = opened.metadata.modified;
    if opened.metadata.len > LARGE_FILE {
        if !charset::large_reopen_encoding(encoding) {
            return Err(io::Error::other(t!("editor-large-no-unicode-escapes")).into());
        }
        return load_large(path, opened, Some(encoding), false, progress);
    }
    let bytes = read_bytes(&mut opened, progress)?;
    let source = verified_source(path, &opened, progress)?;
    observe(&bytes);
    // 按 Unicode 转义读：先按文件的编码解码，再把转义换成字符并记录各行原来的写法。依据
    // `java.util.PropertyResourceBundle`，不是合法的 UTF-8 时按 ISO-8859-1 读。
    let escapes = matches!(encoding, Encoding::UnicodeEscapes { .. });
    let base = match encoding {
        Encoding::UnicodeEscapes { latin1, .. }
            if latin1 || std::str::from_utf8(&bytes).is_err() =>
        {
            Encoding::Legacy(encoding_rs::WINDOWS_1252)
        }
        Encoding::UnicodeEscapes { .. } => Encoding::Utf8,
        other => other,
    };
    let (text, damaged) = charset::decode_as(&bytes, base);
    let rope = Rope::from_str(&text);
    let loaded = Loaded {
        source: Some(source),
        line_ending: LineEnding::detect(&rope),
        text: Content::Rope(rope),
        encoding: if damaged { Encoding::Lossy } else { base },
        utf16_bom: matches!(encoding, Encoding::Utf16Le | Encoding::Utf16Be)
            && charset::utf16_bom(&bytes),
        mtime,
        len: bytes.len() as u64,
        origin: None,
    };
    Ok(if escapes && !damaged {
        unicode_escapes(loaded, path, encoding)
    } else {
        loaded
    })
}

/// 按用户选的编码 `chosen` 读文件；没有选时同 [`load_auto`]，沿用文档当前的编码 `encoding`。
/// 已读的字节计入 `progress`。
pub(super) fn load_chosen(
    path: &Path,
    chosen: Option<Encoding>,
    allow_binary: bool,
    encoding: Encoding,
    progress: Option<&ReadProgress>,
) -> Result<Loaded, OpenError> {
    match chosen {
        Some(chosen) => load_as(path, chosen, progress, |_| {}),
        None => load_auto(path, allow_binary, encoding, progress),
    }
}

/// 读入文件；开头 `BINARY_SNIFF` 字节内含 NUL 时视为二进制文件，`allow_binary` 为 `true` 时
/// 仍然读入，编码记为 `Binary`。
pub(in crate::document) fn load(path: &Path, allow_binary: bool) -> Result<Loaded, OpenError> {
    load_auto(path, allow_binary, Encoding::Utf8, None)
}

/// 读出磁盘上文件 `path` 的内容（按编码 `encoding` 解码，换行统一为 `\n`），用于和编辑器中的
/// 内容比较。耗时与文件大小成正比，应在后台线程调用。
///
/// # Errors
///
/// 读取失败、文件变成二进制、超过大小上限，或是按需读取的大文件时返回 [`OpenError`]。
pub fn saved_text(path: &Path, encoding: Encoding) -> Result<String, OpenError> {
    let too_large = || io::Error::other(t!("editor-large-cannot-compare")).into();
    // 大文件读入时要先把整个文件扫一遍建索引，无法逐行比较，因此先按大小排除。
    if winc_backend::fs::metadata(path)?.len > LARGE_FILE {
        return Err(too_large());
    }
    match load_auto(path, false, encoding, None)?.text {
        Content::Rope(rope) => Ok(rope.to_string()),
        Content::Large(_) => Err(too_large()),
    }
}

/// 与 [`load_with`] 相同，读好后再按 [`unicode_escapes`] 判断是否改按 Unicode 转义显示。
fn load_auto(
    path: &Path,
    allow_binary: bool,
    prefer: Encoding,
    progress: Option<&ReadProgress>,
) -> Result<Loaded, OpenError> {
    // 按 ISO-8859-1 存放的转义文件重读时直接按它解码，不再识别编码。
    let base = match prefer {
        Encoding::UnicodeEscapes { latin1: true, .. } => {
            Encoding::Legacy(encoding_rs::WINDOWS_1252)
        }
        other => other,
    };
    load_with(path, allow_binary, base, progress)
        .map(|loaded| unicode_escapes(loaded, path, prefer))
}

/// `.properties` 文件中有 `\uXXXX` 转义时，改按 [`Encoding::UnicodeEscapes`] 读入：编辑区中显示
/// 字符，保存时写回转义，见 [`charset::unicode_escapes_view`]。
///
/// 文档已按 Unicode 转义显示（`prefer`）时，重读后没有转义也转换。
pub(super) fn unicode_escapes(loaded: Loaded, path: &Path, prefer: Encoding) -> Loaded {
    let forced = matches!(prefer, Encoding::UnicodeEscapes { .. }).then_some(prefer);
    let properties = crate::file_language(path).id == "properties";
    let Content::Rope(rope) = &loaded.text else {
        return loaded;
    };
    if !properties && forced.is_none() {
        return loaded;
    }
    match charset::unicode_escapes_view(&rope.to_string(), loaded.encoding, forced) {
        Some((shown, encoding, origin)) => Loaded {
            text: Content::Rope(Rope::from_str(&shown)),
            encoding,
            origin: Some(std::sync::Arc::new(origin)),
            ..loaded
        },
        None => loaded,
    }
}

impl Document {
    /// 换了语言以后按新的语言决定是否按 Unicode 转义显示：换成 Properties 时转换（见
    /// [`charset::unicode_escapes_view`]），换成其他语言时恢复原文的转义。
    ///
    /// 有未保存的修改，或用户选过编码时不变，下次打开时再按语言决定。
    pub(in crate::document) fn follow_unicode_escapes(&mut self) {
        if self.is_dirty() || self.chosen.is_some() || self.path.is_none() {
            return;
        }
        let Content::Rope(rope) = &self.text else {
            return;
        };
        let properties = self.highlighter.language().id == "properties";
        let converted = match self.encoding {
            Encoding::UnicodeEscapes { .. } if !properties => {
                let origin = self.escape_origin.as_deref();
                let Ok(bytes) = charset::encode_with(&rope.to_string(), self.encoding, origin)
                else {
                    return;
                };
                let decoded = charset::decode(&bytes);
                (decoded.text.into_owned(), decoded.encoding, None)
            }
            Encoding::UnicodeEscapes { .. } => return,
            encoding if properties => {
                match charset::unicode_escapes_view(&rope.to_string(), encoding, None) {
                    Some((shown, encoding, origin)) => {
                        (shown, encoding, Some(std::sync::Arc::new(origin)))
                    }
                    None => return,
                }
            }
            _ => return,
        };
        self.replace_content(Loaded {
            text: Content::Rope(Rope::from_str(&converted.0)),
            encoding: converted.1,
            utf16_bom: self.utf16_bom,
            line_ending: self.line_ending,
            mtime: self.disk_mtime,
            len: self.disk_len,
            origin: converted.2,
            source: self.source.clone(),
        });
    }
}

/// 打开远端的大文件：先复制到本机（[`copy_remote`]），再在副本上按需读取（见
/// [`LargeText::open_mirror`]）。耗时与文件大小成正比，应在后台线程调用。
fn open_remote_large(
    opened: winc_backend::fs::Opened,
    progress: Option<&ReadProgress>,
) -> io::Result<LargeText> {
    let modified = opened.metadata.modified;
    // 每个字节先从远端复制一次，再从本机副本读取一次。复制完成时索引仍可取消。
    if let Some(progress) = progress {
        progress.begin(opened.metadata.len.saturating_mul(2));
    }
    let (remote, copy) = copy_remote(opened, progress)?;
    LargeText::open_mirror(remote, copy, modified, progress)
}

/// 把打开的远端文件 `opened` 复制到本机缓存目录中关闭即删除的临时文件，返回远端文件的句柄和
/// 该临时文件：界面线程不能等待远端的应答（`winc_backend::remote::forbid_blocking`），按需读取的
/// 内容要在本机。
///
/// 只复制打开时的大小，副本与 `opened.metadata` 对应。打开时已取回的开头部分直接写入，其余按
/// [`MAX_READ`](winc_backend::fs::MAX_READ) 分块、同时发出 [`IN_FLIGHT`] 个请求：顺序读取时
/// 每块都要等一次往返，速度受网络延迟而不是带宽限制。复制的字节计入 `progress`，`progress`
/// 取消时停止。耗时与文件大小成正比，应在后台线程调用。
///
/// # Errors
///
/// 无法确定缓存目录、读取远端文件、写入副本失败（例如磁盘已满）或复制期间文件变短时返回原因。
fn copy_remote(
    mut opened: winc_backend::fs::Opened,
    progress: Option<&ReadProgress>,
) -> io::Result<(winc_backend::fs::Handle, std::fs::File)> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let block = u64::from(winc_backend::fs::MAX_READ);
    let dir = winc_config::files::cache_dir()
        .ok_or_else(|| io::Error::other(t!("editor-remote-copy-no-cache")))?;
    let copy = winc_backend::local::scratch_file(&dir.join("remote"))?;
    let size = opened.metadata.len;
    // 第一次读取给出打开时已取回的开头部分，不发请求。
    let mut buf = vec![0; size.min(block) as usize];
    let head = opened.reader()?.read(&mut buf)?;
    winc_backend::local::write_at(&copy, 0, &buf[..head])?;
    if let Some(progress) = progress {
        let bytes = &buf[..head];
        progress.index_prefix(bytes.strip_prefix(&UTF8_BOM).unwrap_or(bytes));
        progress.add(head as u64);
    }
    drop(buf);
    let remote = opened.into_handle();
    let next = AtomicU64::new(head as u64);
    let failed = AtomicBool::new(false);
    let stopped =
        || failed.load(Ordering::Relaxed) || progress.is_some_and(ReadProgress::is_cancelled);
    let fetch = || -> io::Result<()> {
        let mut buf = vec![0; block as usize];
        let mut chunk = || -> io::Result<()> {
            loop {
                let at = next.fetch_add(block, Ordering::Relaxed);
                if at >= size {
                    return Ok(());
                }
                let want = (size - at).min(block) as usize;
                let read = remote.read_full_cancellable(at, &mut buf[..want], &stopped);
                if stopped() {
                    return Err(crate::document::progress::cancelled());
                }
                if read? < want {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                winc_backend::local::write_at(&copy, at, &buf[..want])?;
                if let Some(progress) = progress {
                    progress.add(want as u64);
                }
            }
        };
        // 首个错误同时中断其他线程的额度和回包等待。按工作序号收结果时不能让取消掩盖原错。
        let result = chunk();
        if result.is_err() && failed.swap(true, Ordering::Relaxed) {
            return Ok(());
        }
        result
    };
    // 与其他并发读取共用窗口归属，首段已包含全文的小文件无需分配分块缓冲和线程。
    let readers = (size - head as u64).div_ceil(block).min(IN_FLIGHT as u64) as usize;
    crate::background::together(readers, IN_FLIGHT, |_| fetch())
        .into_iter()
        .collect::<io::Result<()>>()?;
    Ok((remote, copy))
}

/// 复制远端文件时同时在途的读取请求数（个）。
///
/// 取值由两方面约束：每个请求至多 `MAX_READ`（1 MiB），4 个在途时每次往返取回 4 MiB，往返
/// 100 ms 的连接上约 40 MB/s；在途的应答在连接上排队，过多时同一连接上的其他请求（列目录、
/// 保存）等待变长。
const IN_FLIGHT: usize = 4;

/// 与 [`load`] 相同，但非 UTF-8 文件重读时优先沿用上次识别出的编码 `prefer`。
/// 已读的字节计入 `progress`。
fn load_with(
    path: &Path,
    allow_binary: bool,
    prefer: Encoding,
    progress: Option<&ReadProgress>,
) -> Result<Loaded, OpenError> {
    let mut opened = open_for_load(path, BINARY_SNIFF, progress)?;
    let size = opened.metadata.len;
    let mtime = opened.metadata.modified;
    let head = &opened.head;
    let utf16_bom = charset::utf16_bom(head);

    let large = size > LARGE_FILE;
    let binary = looks_binary(head);

    if binary && !allow_binary {
        return Err(OpenError::Binary(size));
    }

    // 与下面的普通文件相同：重读时沿用上次识别出的旧式编码，不再重新识别，合法的 UTF-8 除外。
    if large {
        let chosen = match prefer {
            _ if binary => Some(Encoding::Binary),
            Encoding::Legacy(_) => Some(prefer),
            _ => None,
        };
        return load_large(path, opened, chosen, !binary, progress);
    }

    // 合法的 UTF-8 边读边建 rope，内存中不会同时存在整个文件的另一份副本；BOM 的处理与
    // `decode` 相同。只有非 UTF-8（GBK、UTF-16 等）才把整个文件读入内存，交给 `decode` 识别编码。
    // 不带 BOM 的 UTF-16 也可能是合法的 UTF-8（夹着 NUL）：直接整个读入识别编码。
    let read = match utf16_unmarked(head) {
        Some(_) => Err(io::ErrorKind::InvalidData.into()),
        None => read_small(&mut opened, progress, |reader| {
            Rope::from_reader(BufReader::with_capacity(64 << 10, reader))
        }),
    };
    let (rope, encoding) = match read {
        Ok(mut rope) => {
            // 以实际读到的内容判定 BOM，避免探测以后文件被截短时删掉正文或越界。
            let encoding = if rope.get_char(0) == Some('\u{feff}') {
                rope.remove(..1);
                Encoding::Utf8Bom
            } else {
                Encoding::Utf8
            };
            (rope, encoding)
        }
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            if let Some(progress) = progress {
                progress.begin(size);
            }
            let bytes = read_bytes(&mut opened, progress)?;
            // 二进制文件以文本方式打开：不检测编码，非法字节显示为 U+FFFD。
            if binary {
                (
                    Rope::from_str(&String::from_utf8_lossy(&bytes)),
                    Encoding::Binary,
                )
            } else {
                let decoded = charset::decode_preferred(&bytes, prefer);
                (Rope::from_str(&decoded.text), decoded.encoding)
            }
        }
        Err(e) => return Err(e.into()),
    };
    let encoding = if binary { Encoding::Binary } else { encoding };

    let line_ending = LineEnding::detect(&rope);
    Ok(Loaded {
        source: Some(verified_source(path, &opened, progress)?),
        text: Content::Rope(rope),
        encoding,
        utf16_bom,
        line_ending,
        mtime,
        len: size,
        origin: None,
    })
}

/// 建立大文件的行索引，按所选或检测到的字符编码分块解码。`detected` 见 [`read_large`]。
fn load_large(
    path: &Path,
    opened: winc_backend::fs::Opened,
    chosen: Option<Encoding>,
    detected: bool,
    progress: Option<&ReadProgress>,
) -> Result<Loaded, OpenError> {
    let metadata = opened.metadata;
    let (len, mtime) = (metadata.len, metadata.modified);
    let source = loaded::Source::opened(&opened);
    let utf16_bom = charset::utf16_bom(&opened.head);
    let (large, encoding) = read_large(path, opened, chosen, detected, progress)?;
    if winc_backend::is_remote(path) {
        verify_remote_read(path, metadata, &source, progress).inspect_err(|_| {
            if let Some(progress) = progress {
                progress.invalidate_prefix();
            }
        })?;
    }
    Ok(Loaded {
        source: Some(source),
        line_ending: if large.is_crlf() {
            LineEnding::CrLf
        } else {
            LineEnding::Lf
        },
        text: Content::Large(Box::new(large)),
        encoding,
        utf16_bom,
        mtime,
        len,
        origin: None,
    })
}

/// 打开大文件并按 `chosen` 解码，没有时识别编码。`detected` 为真时 `chosen` 是上次识别出的编码，
/// 不是用户选的：内容是合法的 UTF-8 时不用它。
pub(super) fn read_large(
    path: &Path,
    opened: winc_backend::fs::Opened,
    chosen: Option<Encoding>,
    detected: bool,
    progress: Option<&ReadProgress>,
) -> io::Result<(LargeText, Encoding)> {
    let wide = utf16_text(&opened.head);
    let preview = progress.filter(|_| chosen.is_none() && !wide && !looks_binary(&opened.head));
    if let Some(progress) = preview {
        progress.enable_prefix(path);
    }
    let raw = if winc_backend::is_remote(path) {
        open_remote_large(opened, progress)?
    } else {
        LargeText::open_local(opened, progress, preview.is_some())?
    };
    let chosen = chosen.filter(|_| !detected || wide || !raw.is_utf8());
    match chosen {
        Some(Encoding::Binary) => Ok((raw, Encoding::Binary)),
        Some(Encoding::Utf8) if raw.has_bom() => raw.decode_file(chosen, detected, progress),
        Some(Encoding::Utf8 | Encoding::Utf8Bom) if !raw.is_utf8() => Ok((raw, Encoding::Lossy)),
        Some(e @ (Encoding::Utf8 | Encoding::Utf8Bom)) => Ok((raw, e)),
        None if !wide && raw.is_utf8() => {
            let e = if raw.has_bom() {
                Encoding::Utf8Bom
            } else {
                Encoding::Utf8
            };
            Ok((raw, e))
        }
        None if raw.has_bom() => Ok((raw, Encoding::Lossy)),
        _ => raw.decode_file(chosen, detected, progress),
    }
}

/// 首段已到达，随后四路都在等回包。关闭标签或一路短读都不应等到其他分块返回。
#[cfg(all(test, unix))]
#[test]
fn cancelling_a_mirror_stops_all_readers_before_the_server_resumes() {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};
    use winc_backend::remote;

    struct Paused {
        pipe: io::PipeWriter,
        gate: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
        start: bool,
    }
    impl Write for Paused {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if std::mem::take(&mut self.start)
                && let Some(gate) = self.gate.lock().unwrap().as_ref()
            {
                // 每份许可只放行一帧。发送端丢弃后放行余下应答。
                let _ = gate.recv();
            }
            self.pipe.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.start = true;
            Ok(())
        }
    }

    for cancel in [true, false] {
        let (requests, to_server) = io::pipe().unwrap();
        let (replies, from_server) = io::pipe().unwrap();
        let gate = Arc::new(Mutex::new(None));
        let output = Paused {
            pipe: from_server,
            gate: Arc::clone(&gate),
            start: true,
        };
        std::thread::spawn(move || {
            let _ = remote::serve(requests, output);
        });
        let name = if cancel {
            "mirror-close"
        } else {
            "mirror-short"
        };
        let target = winc_backend::Target::new(name).unwrap();
        remote::register(
            target.clone(),
            remote::Connection::over(replies, to_server).unwrap(),
        );
        let dir = crate::test_util::scratch(name);
        let local = dir.join("data");
        let size = u64::from(winc_backend::fs::MAX_READ) * (1 + IN_FLIGHT as u64);
        std::fs::File::create(&local)
            .unwrap()
            .set_len(size)
            .unwrap();
        let path = winc_backend::virtual_path(&target, local.as_os_str().as_bytes());
        let progress = ReadProgress::default();
        let opened = open_for_load(&path, 0, Some(&progress)).unwrap();
        if !cancel {
            std::fs::write(&local, []).unwrap();
        }
        let (resume, paused) = mpsc::channel();
        *gate.lock().unwrap() = Some(paused);
        let before = remote::requests(&target);
        let (done, result) = mpsc::channel();
        let worker = progress.clone();
        std::thread::spawn(move || {
            let error = copy_remote(opened, cancel.then_some(&worker)).unwrap_err();
            let _ = done.send(error.kind());
        });
        let limit = Instant::now() + Duration::from_secs(5);
        while remote::requests(&target) < before + IN_FLIGHT as u64 {
            assert!(Instant::now() < limit, "mirror did not start");
            std::thread::yield_now();
        }
        let expected = if cancel {
            progress.cancel();
            assert!(progress.fraction().is_some_and(|p| p > 0.0 && p < 1.0));
            crate::document::progress::cancelled().kind()
        } else {
            resume.send(()).unwrap();
            io::ErrorKind::UnexpectedEof
        };
        let stopped = result.recv_timeout(Duration::from_secs(5));
        drop(resume);
        remote::disconnect(&target);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(stopped, Ok(expected));
    }
}

/// 首段取自原文件，后续分块取自等长且时间戳相同的替代文件。不得交付混合镜像。
#[cfg(all(test, unix))]
#[test]
fn remote_open_rejects_a_replacement_between_the_prefix_and_remaining_ranges() {
    use std::os::unix::ffi::OsStrExt;
    use winc_backend::remote;

    let dir = crate::test_util::scratch("mirror-replaced");
    let target = crate::test_util::loopback("mirror-replaced");
    let local = dir.join("events.log");
    let path = winc_backend::virtual_path(&target, local.as_os_str().as_bytes());
    let lines = winc_backend::fs::MAX_READ as usize / 4;
    std::fs::write(&local, "old\n".repeat(lines)).unwrap();
    let stamp = std::fs::metadata(&local).unwrap().modified().unwrap();
    let progress = ReadProgress::default();
    let opened = open_for_load(&path, BINARY_SNIFF, Some(&progress)).unwrap();
    assert!(opened.needs_remote_ranges());
    std::fs::rename(&local, dir.join("old")).unwrap();
    std::fs::write(&local, "new\n".repeat(lines)).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&local)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let Err(OpenError::Io(error)) = load_large(&path, opened, None, true, Some(&progress)) else {
        panic!("accepted mixed remote mirror")
    };
    assert_eq!(error.to_string(), t!("editor-original-changed"));
    assert!(progress.first_lines(&path).is_none());
    remote::disconnect(&target);
    std::fs::remove_dir_all(dir).unwrap();
}
