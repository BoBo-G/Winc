//! 大文件外部格式化：流式传输、校验 UTF-8 并统一换行符。

use super::*;

impl Formatter {
    /// 以流式 I/O 运行外部格式化工具处理大文件（> 16 MiB），不把全文载入内存，也不受 64 MiB
    /// `MAX_OUTPUT` 缓冲上限约束。
    ///
    /// 原文通过 [`LargeText::write_to`] 边读边写进子进程标准输入（或同目录临时文件），子进程
    /// 标准输出边校验 UTF-8、去 BOM、统一换行符，边落盘到缓存目录匿名临时文件，结束后并行
    /// 建索引为新的 [`LargeText`]。
    ///
    /// # Errors
    ///
    /// 远端大文件、ESLint 报告模式、找不到程序、工具出错/超时/取消或输出不是合法 UTF-8 时
    /// 返回 [`FormatError`]。
    pub fn run_large(
        &self,
        job: LargeJob,
        cancel: &Cancel,
    ) -> Result<Option<LargeFormatted>, FormatError> {
        use std::io::Write;

        if cancel.is_cancelled() {
            return Err(FormatError::Cancelled);
        }
        let plan = &self.resolve(&job.plan)?;
        let tool = plan.tool().into_owned();
        if winc_backend::is_remote(&plan.file) || plan.args.iter().any(|a| a == ESLINT_DRY_RUN) {
            return Err(FormatError::Unavailable(
                t!("format-file-too-large").to_owned(),
            ));
        }

        let program = self.locate_program(plan, &tool)?;

        let temp = if uses_temp_file(&plan.args) {
            Some(copy_of(plan, &job.text, cancel)?)
        } else {
            None
        };

        // 读磁盘文件的命令处理副本，见 `passed.rs`。
        let snapshot = if temp.is_none() && passes_file(&plan.args) {
            Some(copy_of(plan, &job.text, cancel)?)
        } else {
            None
        };
        let (mut command, args) = self.build_command(
            plan,
            &program,
            temp.as_ref().map(temp::TempFile::path),
            snapshot.as_ref().map(temp::TempFile::path),
            &[],
        )?;

        let stdin_writer: Option<process::StdinWriter> = if temp.is_some() {
            None
        } else {
            let input_text = job
                .text
                .try_clone()
                .map_err(|e| FormatError::Failed(e.to_string()))?;
            Some(Box::new(move |stdin| {
                let mut writer = std::io::BufWriter::with_capacity(128 << 10, stdin);
                input_text.write_to(&mut writer)?;
                writer.flush()
            }))
        };

        let max_output = job.text.total_bytes().saturating_mul(4).max(256 << 20);
        let scratch = budget::scratch(cancel)?;
        let use_temp = temp.is_some();
        let (output, written) = process::run_streaming(
            &mut command,
            stdin_writer,
            NormalizeWriter::new(scratch, job.line_ending, max_output),
            move |writer, chunk| {
                if use_temp {
                    writer.account_input(chunk)
                } else {
                    writer.push(chunk)
                }
            },
            job.timeout,
            cancel,
        )
        .map_err(|e| match e {
            RunError::TooLarge => output_too_large(&tool, max_output),
            RunError::Spawn(e) if e.kind() == std::io::ErrorKind::StorageFull => {
                FormatError::Failed(e.to_string())
            }
            other => map_run_error(other, &tool, job.timeout),
        })?;

        let status = output.status;
        let stderr = winc_backend::local::decode_console_output(&output.stderr);
        let name = display_name(&plan.file);
        let transcript = || build_transcript(&tool, &args, &name, status, &stderr);

        if !status.success() {
            return Err(tool_failed(&tool, &name, status, &stderr, transcript()));
        }

        // 读取文件副本的命令可以不读标准输入，副本在启动前已写入并刷新。
        if snapshot.is_none() {
            written.map_err(|e| input_failed(&tool, &e))?;
        }
        let mut writer = output.stdout;

        let mut rewritten = None;
        if let Some(snapshot) = &snapshot {
            let mut after = snapshot.open().map_err(|e| temp_file_failed(&e))?;
            let same = job.text.equals_file(&mut after);
            if same.map_err(|e| temp_file_failed(&e))? {
                if passed::writes_in_place(&plan.args) {
                    return Ok(None);
                }
            } else {
                rewritten = Some(snapshot);
                // 标准输出里是处理情况，结果从副本读。
                drop(writer);
                writer =
                    NormalizeWriter::new(budget::scratch(cancel)?, job.line_ending, max_output);
            }
        }
        if let Some(result) = temp.as_ref().or(rewritten) {
            // 标准输出和文件分别计量，工具的处理报告不占用结果额度。
            writer.input_bytes = 0;
            push_file(&mut writer, result, &tool, max_output, cancel)?;
        }

        let (out, bytes, lines, not_utf8) = writer.finish();

        // 副本没有被改写、输出又不到原文的一半：打印的是处理情况，内容没有变化。
        if snapshot.is_some() && rewritten.is_none() && bytes < job.text.total_bytes() / 2 {
            return Ok(None);
        }
        if not_utf8 {
            return Err(FormatError::Failed(t!(
                "format-output-not-utf8",
                tool = tool.as_str()
            )));
        }
        if bytes == 0 {
            let message = t!("format-no-output", tool = tool.as_str());
            return Err(if stderr.trim().is_empty() {
                FormatError::Failed(message)
            } else {
                FormatError::Tool {
                    message,
                    output: transcript(),
                }
            });
        }
        if job.text.original_changed() {
            return Err(FormatError::Failed(
                t!("editor-original-changed").to_owned(),
            ));
        }

        let mut file = budget::finish(out)?;
        if bytes == job.text.total_bytes()
            && job
                .text
                .equals_file(&mut file)
                .map_err(|e| FormatError::Failed(e.to_string()))?
        {
            return Ok(None);
        }
        if cancel.is_cancelled() {
            return Err(FormatError::Cancelled);
        }
        let formatted = job
            .text
            .finish_formatted_file(file)
            .map_err(|e| FormatError::Failed(e.to_string()))?;
        if cancel.is_cancelled() {
            return Err(FormatError::Cancelled);
        }
        Ok(Some(LargeFormatted {
            text: formatted,
            lines,
            tool,
        }))
    }
}

/// 在 `plan` 的文件旁创建内容为 `text` 的临时文件。
fn copy_of(plan: &Plan, text: &LargeText, cancel: &Cancel) -> Result<temp::TempFile, FormatError> {
    use std::io::Write;

    let created = temp::TempFile::create_with(plan, |f| {
        let mut writer = budget::copy(f, &plan.file, cancel);
        text.write_to(&mut writer)?;
        writer.flush()
    });
    if cancel.is_cancelled() {
        return Err(FormatError::Cancelled);
    }
    created.map_err(|e| temp_file_failed(&e))
}

/// 把工具写在 `file` 中的结果送进 `writer`。
fn push_file<W: std::io::Write>(
    writer: &mut NormalizeWriter<W>,
    file: &temp::TempFile,
    tool: &str,
    max_output: u64,
    cancel: &Cancel,
) -> Result<(), FormatError> {
    use std::io::Read;

    let mut reader = file.open().map_err(|e| temp_file_failed(&e))?;
    let mut buf = vec![0u8; 128 << 10];
    loop {
        if cancel.is_cancelled() {
            return Err(FormatError::Cancelled);
        }
        let n = reader.read(&mut buf).map_err(|e| temp_file_failed(&e))?;
        if n == 0 {
            return Ok(());
        }
        writer
            .push(&buf[..n])
            .map_err(|e| output_error(e, tool, max_output))?;
    }
}

/// 从文件读回的超限错误与管道输出使用同一提示。
fn output_error(error: std::io::Error, tool: &str, max_output: u64) -> FormatError {
    if error.kind() == std::io::ErrorKind::FileTooLarge {
        output_too_large(tool, max_output)
    } else {
        FormatError::Failed(error.to_string())
    }
}

/// 流式规范化外部工具输出：跳过开头可选 UTF-8 BOM、跨块校验 UTF-8、统一换行符并统计行数。
struct NormalizeWriter<W: std::io::Write> {
    out: W,
    target: &'static [u8],
    max_bytes: u64,
    input_bytes: u64,
    first: bool,
    utf8_tail: [u8; 4],
    utf8_tail_len: usize,
    pending_cr: bool,
    unterminated_line: bool,
    not_utf8: bool,
    bytes: u64,
    lines: u64,
}

impl<W: std::io::Write> NormalizeWriter<W> {
    fn new(out: W, ending: LineEnding, max_bytes: u64) -> Self {
        Self {
            out,
            target: ending.as_str().as_bytes(),
            max_bytes,
            input_bytes: 0,
            first: true,
            utf8_tail: [0; 4],
            utf8_tail_len: 0,
            pending_cr: false,
            unterminated_line: false,
            not_utf8: false,
            bytes: 0,
            lines: 0,
        }
    }

    // 无效 UTF-8、仅含进度的标准输出和会缩短的 CRLF 输入也必须有界。
    fn account_input(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        if chunk.len() as u64 > self.max_bytes - self.input_bytes {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.input_bytes += chunk.len() as u64;
        Ok(())
    }

    fn push(&mut self, mut chunk: &[u8]) -> std::io::Result<()> {
        self.account_input(chunk)?;
        if self.not_utf8 || chunk.is_empty() {
            return Ok(());
        }
        // 只补齐上块末尾的一个字符。完整块交给标准库一次校验，BOM 同样可以跨块。
        while self.utf8_tail_len > 0 {
            let Some((&byte, rest)) = chunk.split_first() else {
                return Ok(());
            };
            chunk = rest;
            let mut tail = self.utf8_tail;
            tail[self.utf8_tail_len] = byte;
            self.utf8_tail_len += 1;
            match std::str::from_utf8(&tail[..self.utf8_tail_len]) {
                Ok(text) => {
                    self.utf8_tail_len = 0;
                    self.write_text(text)?;
                }
                Err(e) if e.error_len().is_none() => self.utf8_tail = tail,
                Err(_) => {
                    self.not_utf8 = true;
                    return Ok(());
                }
            }
        }
        let (head, tail) = chunk.split_at(winc_search::complete_prefix(chunk));
        if let Ok(text) = std::str::from_utf8(head) {
            self.write_text(text)?;
            self.utf8_tail[..tail.len()].copy_from_slice(tail);
            self.utf8_tail_len = tail.len();
        } else {
            self.not_utf8 = true;
        }
        Ok(())
    }

    fn write_text(&mut self, text: &str) -> std::io::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let text = if std::mem::take(&mut self.first) {
            text.strip_prefix('\u{feff}').unwrap_or(text)
        } else {
            text
        };
        self.write_normalized(text.as_bytes())
    }

    fn write_normalized(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        // CR 当场输出，随后的 LF 即使位于下一块也只算同一次换行。
        let mut start = 0;
        for i in memchr::memchr2_iter(b'\r', b'\n', bytes) {
            if start < i {
                self.emit(&bytes[start..i], false)?;
            }
            let cr = bytes[i] == b'\r';
            if cr || start != i || !self.pending_cr {
                self.emit(self.target, true)?;
            }
            self.pending_cr = cr;
            start = i + 1;
        }
        if start < bytes.len() {
            self.emit(&bytes[start..], false)?;
            self.pending_cr = false;
        }
        Ok(())
    }

    fn emit(&mut self, bytes: &[u8], newline: bool) -> std::io::Result<()> {
        if bytes.len() as u64 > self.max_bytes - self.bytes {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.out.write_all(bytes)?;
        self.bytes += bytes.len() as u64;
        self.unterminated_line = !newline;
        self.lines += u64::from(newline);
        Ok(())
    }

    fn finish(self) -> (W, u64, u64, bool) {
        (
            self.out,
            self.bytes,
            self.lines + u64::from(self.unterminated_line),
            self.not_utf8 || self.utf8_tail_len != 0,
        )
    }
}

#[test]
fn streaming_limits_both_raw_and_normalized_bytes() {
    use std::io::ErrorKind;

    for input in [b"\r\n\r\n".as_slice(), b"\xffabc"] {
        let mut stream = NormalizeWriter::new(Vec::new(), LineEnding::Lf, 4);
        stream.push(&input[..1]).unwrap();
        stream.push(&input[1..]).unwrap();
        assert_eq!(
            stream.push(b"x").unwrap_err().kind(),
            ErrorKind::FileTooLarge
        );
    }
    let mut stream = NormalizeWriter::new(Vec::new(), LineEnding::CrLf, 4);
    assert_eq!(
        stream.push(b"abc\r").unwrap_err().kind(),
        ErrorKind::FileTooLarge
    );
}

#[test]
fn split_bom_utf8_and_crlf_never_drop_body_bytes() {
    let mut stream = NormalizeWriter::new(Vec::new(), LineEnding::CrLf, 128);
    for byte in "\u{feff}你好\r\n💡\r末\n\u{feff}".as_bytes() {
        stream.push(std::slice::from_ref(byte)).unwrap();
    }
    let (body, _, lines, invalid) = stream.finish();
    assert!(!invalid);
    assert_eq!(body, "你好\r\n💡\r\n末\r\n\u{feff}".as_bytes());
    assert_eq!(lines, 4);
    let mut stream = NormalizeWriter::new(Vec::new(), LineEnding::Lf, 128);
    stream.push(b"start\xf0\x9f").unwrap();
    assert!(stream.finish().3);
}
