//! 各平台安装包的 PNG、ICO 图标，均从应用内同一份 SVG 渲染。

use std::path::Path;

use crate::root;

/// 应用和文件关联图标共用的 Windows 图像尺寸。
pub(super) const ICO_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

/// 在 `out` 中生成 `winc.png`（256 像素）和含多种尺寸的 `winc.ico`。
///
/// 嵌入 Windows 可执行文件的 `crates/winc-app/assets/winc.ico` 是其中一次的结果，提交在仓库里
/// （构建 Windows 版本时不必渲染 SVG）；改了 SVG 以后要把新生成的文件复制过去，否则测试失败。
///
/// # Errors
///
/// 读取、解析 SVG 或写入图标失败时返回原因。
pub fn write(out: &Path) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let text =
        std::fs::read_to_string(root().join("crates/winc-app/assets/icon.svg")).map_err(io)?;
    let picture = winc_preview::svg::load(&text, None, None)?;
    std::fs::create_dir_all(out).map_err(io)?;
    let mut images = Vec::with_capacity(ICO_SIZES.len());
    for size in ICO_SIZES {
        let pixels = picture.render(size, size);
        let bytes = if size == 256 {
            let png = encode_png(size, size, &pixels.rgba)?;
            std::fs::write(out.join("winc.png"), &png).map_err(io)?;
            png
        } else {
            encode_dib(size, &pixels.rgba)
        };
        images.push((size, bytes));
    }
    std::fs::write(out.join("winc.ico"), encode_ico(&images)).map_err(io)
}

/// 部分 Windows 图标提取器只识别位图。小尺寸帧使用自下而上的 BGRA 和按 32 位对齐的透明掩码。
fn encode_dib(size: u32, rgba: &[u8]) -> Vec<u8> {
    let width = size as usize;
    let stride = width.div_ceil(32) * 4;
    let mut dib = Vec::with_capacity(40 + rgba.len() + stride * width);
    // BITMAPINFOHEADER 的高度包括颜色位图和 AND 掩码。
    dib.extend(40u32.to_le_bytes());
    dib.extend(size.to_le_bytes());
    dib.extend((size * 2).to_le_bytes());
    dib.extend(1u16.to_le_bytes());
    dib.extend(32u16.to_le_bytes());
    dib.resize(40, 0);
    let mask = dib.len() + rgba.len();
    dib.resize(mask + stride * width, 0);
    for (y, row) in rgba.rchunks_exact(width * 4).enumerate() {
        for (x, &[r, g, b, a]) in row.as_chunks::<4>().0.iter().enumerate() {
            let offset = 40 + (y * width + x) * 4;
            dib[offset..offset + 4].copy_from_slice(&[b, g, r, a]);
            if a == 0 {
                dib[mask + y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    dib
}

/// 将 RGBA 像素编码为 PNG 字节。
pub(super) fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    write_png(&mut bytes, width, height, rgba)?;
    Ok(bytes)
}

/// 应用图标、文件图标和安装映像共用的 RGBA 编码。
pub(super) fn write_png(
    out: impl std::io::Write,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<(), String> {
    let mut encoder = png::Encoder::new(out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(rgba))
        .map_err(|e| e.to_string())
}

/// 将若干图像帧打包成 `.ico` 文件字节。
pub(super) fn encode_ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let count = images.len() as u16;
    let mut ico = Vec::new();
    ico.extend([0, 0, 1, 0]);
    ico.extend(count.to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for (size, bytes) in images {
        let dim = if *size >= 256 { 0 } else { *size as u8 };
        ico.extend([dim, dim, 0, 0]);
        ico.extend(1u16.to_le_bytes());
        ico.extend(32u16.to_le_bytes());
        ico.extend((bytes.len() as u32).to_le_bytes());
        ico.extend((offset as u32).to_le_bytes());
        offset += bytes.len();
    }
    for (_, bytes) in images {
        ico.extend(bytes);
    }
    ico
}
