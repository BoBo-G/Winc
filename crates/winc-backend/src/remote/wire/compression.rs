//! SSH 上按帧独立压缩。流控、调度和文件写入都使用原始长度，只有传输层看到封装。

use std::borrow::Cow;
use std::io;

use miniz_oxide::deflate::core::{
    CompressorOxide, TDEFLFlush, TDEFLStatus, compress_to_output, create_comp_flags_from_zip_params,
};
use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};

use super::{Frame, HEADER, MAX_FRAME, fits_frame, invalid, kind};

/// 原类型和解压字节数。
const PREFIX: usize = 1 + 4;
pub(in crate::remote) const MIN_BYTES: usize = 4 << 10;

/// PART 本身不携带原请求类型。只允许文件写入的前段参与压缩，跳过命令环境和口令。
pub(in crate::remote) fn file_write(kind: u8) -> bool {
    matches!(kind, kind::WRITE | kind::CREATE_NEW | kind::FILE_UNTIL)
}

fn data(kind: u8) -> bool {
    file_write(kind)
        || matches!(
            kind,
            kind::OK | kind::CHUNK | kind::INPUT | kind::SAVE_DATA | kind::PART
        )
}

pub(in crate::remote) fn encode(enabled: bool, kind: u8, bytes: &[u8]) -> (u8, Cow<'_, [u8]>) {
    if enabled
        && bytes.len() >= MIN_BYTES
        && data(kind)
        && fits_frame(bytes)
        && !binary_sample(bytes)
        && let Some(packed) = pack(kind, bytes)
    {
        return (kind::ZLIB, Cow::Owned(packed));
    }
    (kind, Cow::Borrowed(bytes))
}

/// 避开帧首的长度和路径字段。合法 UTF-8 不含 0xf5..=0xff，随机输入通常只检查几十字节。
/// 采样命中只会跳过本帧压缩，不影响原始数据。
fn binary_sample(bytes: &[u8]) -> bool {
    bytes[MIN_BYTES - 256..MIN_BYTES].iter().any(|&b| b >= 0xf5)
}

/// 编码器的工作区只在实际压缩时创建。连同前缀至少节省 1/16 才发压缩帧。
#[inline(never)]
fn pack(kind: u8, bytes: &[u8]) -> Option<Vec<u8>> {
    let limit = bytes.len() - bytes.len().div_ceil(16);
    let mut packed = Vec::with_capacity(limit.min(MIN_BYTES));
    packed.push(kind);
    packed.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    let mut encoder = CompressorOxide::new(create_comp_flags_from_zip_params(1, 15, 0));
    let (status, read) = compress_to_output(&mut encoder, bytes, TDEFLFlush::Finish, |part| {
        let end = packed.len() + part.len();
        if end > limit {
            return false;
        }
        // 约束 Vec 的倍增扩容，避免接近原大小的输出反而占用更大的缓冲区。
        if end > packed.capacity() {
            let capacity = (packed.capacity() * 2).clamp(end, limit);
            packed.reserve_exact(capacity - packed.len());
        }
        packed.extend_from_slice(part);
        true
    });
    (status == TDEFLStatus::Done && read == bytes.len()).then_some(packed)
}

impl Frame {
    /// 读完后再检查协商结果，读取线程可能在握手确认前就已开始等下一帧。
    pub(in crate::remote) fn decode(self, enabled: bool) -> io::Result<Self> {
        if self.kind != kind::ZLIB {
            return Ok(self);
        }
        if !enabled {
            return Err(invalid("compression not negotiated"));
        }
        self.unpack()
    }

    #[inline(never)]
    fn unpack(self) -> io::Result<Self> {
        let Some((&[kind, a, b, c, d], packed)) = self.payload.split_first_chunk::<PREFIX>() else {
            return Err(invalid("missing compressed frame header"));
        };
        let size = u32::from_le_bytes([a, b, c, d]) as usize;
        if !data(kind) || !(MIN_BYTES..=MAX_FRAME - HEADER).contains(&size) {
            return Err(invalid("invalid compressed frame"));
        }
        // 单个完整 zlib 流，校验和、压缩输入和输出长度都必须匹配。拒绝截断、拼接和嵌套。
        let mut payload = vec![0; size];
        let flags = inflate_flags::TINFL_FLAG_PARSE_ZLIB_HEADER
            | inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
        let (status, read, written) = decompress(
            &mut DecompressorOxide::new(),
            packed,
            &mut payload,
            0,
            flags,
        );
        if status != TINFLStatus::Done || read != packed.len() || written != size {
            return Err(invalid("corrupt compressed frame"));
        }
        Ok(Self {
            kind,
            id: self.id,
            payload,
        })
    }
}
