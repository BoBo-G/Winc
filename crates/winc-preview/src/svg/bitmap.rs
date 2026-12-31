//! 位图与内嵌 SVG：`<image>` 元素引用的内嵌图片（位图或 `data:image/svg+xml`），以及 SVG 文件
//! 所在目录里的位图。

use std::path::PathBuf;

use super::*;

/// `<image>` 解析后的缓存项：解码后的位图，或已通过安全检查的内嵌 SVG 文本。
#[derive(Clone)]
pub(super) enum LoadedImage {
    Bitmap(Arc<Pixels>),
    Svg(Arc<str>),
}

/// 按 `<image>` 属性和固有尺寸计算目标绘制矩形 `(x, y, w, h)`。
fn image_box(
    node: Node,
    viewport: (f32, f32),
    (iw, ih): (f32, f32),
) -> Option<(f32, f32, f32, f32)> {
    let (vw, vh) = viewport;
    let x = len_attr(node, "x", vw);
    let y = len_attr(node, "y", vh);
    let given = |name: &str, reference: f32| {
        node.attribute(name)
            .filter(|v| v.trim() != "auto")
            .and_then(|v| length(v, reference))
    };
    // 只写了一边时，另一边按图片的宽高比推算；两边都没写时取图片原始大小。
    let (w, h) = match (given("width", vw), given("height", vh)) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, w * ih / iw),
        (None, Some(h)) => (h * iw / ih, h),
        (None, None) => (iw, ih),
    };
    (w > 0.0 && h > 0.0).then_some((x, y, w, h))
}

impl<'a, 'input> Parser<'a, 'input> {
    /// 处理 `<image>`：内嵌（`data:` URL，含位图和受限深度的 `image/svg+xml`）或同目录的位图。
    ///
    /// 解码后的位图一直保留到绘图释放。一张 SVG 中各不相同的位图合计不超过单张图片解码的上限
    /// （按 RGBA 计），超出的不绘制并记入 `missing`。
    pub(super) fn image(
        &mut self,
        node: Node<'a, 'input>,
        props: &Props,
        ctm: Affine,
        out: &mut Vec<Item>,
    ) {
        if !props.visible {
            return;
        }
        let Some(link) = node
            .attribute((XLINK, "href"))
            .or_else(|| node.attribute("href"))
            .map(str::trim)
        else {
            return;
        };
        let loaded = if let Some(cached) = self.preloaded.and_then(|map| map.get(link)) {
            Some(LoadedImage::Bitmap(Arc::clone(cached)))
        } else {
            match self.images.get(link) {
                Some(cached) => cached.clone(),
                None => {
                    let item = self.load_image(link);
                    self.images.insert(link, item.clone());
                    item
                }
            }
        };
        let Some(loaded) = loaded else {
            return;
        };
        match loaded {
            LoadedImage::Svg(text) => self.render_nested_svg(&text, node, ctm, out),
            LoadedImage::Bitmap(pixels) => {
                let (iw, ih) = (pixels.width as f32, pixels.height as f32);
                let Some((x, y, w, h)) = image_box(node, self.viewport, (iw, ih)) else {
                    return;
                };
                let aspect = aspect(node.attribute("preserveAspectRatio"));
                let place = fit([0.0, 0.0, iw, ih], aspect, w, h).then(Affine::translate(x, y));
                self.shapes += 1;
                let item = Item::Image(ImageItem {
                    pixels,
                    transform: place.then(ctm),
                    pixelated: props.pixelated,
                });
                // `slice`（铺满）时超出的部分裁掉。
                let clip = aspect.slice.then(|| rect_clip(x, y, w, h, ctm));
                push_group(
                    out,
                    (1.0, filter::Blend::Normal),
                    clip,
                    None,
                    None,
                    vec![item],
                );
            }
        }
    }

    /// 解析并渲染 `<image>` 内嵌的 SVG 文本（禁止读取外部文件，受深度与预算限制）。
    fn render_nested_svg(
        &mut self,
        text: &str,
        node: Node<'a, 'input>,
        ctm: Affine,
        out: &mut Vec<Item>,
    ) {
        let Ok(expanded) = dtd::expand(text) else {
            self.miss(winc_i18n::t!("preview-svg-missing-nested-svg"));
            return;
        };
        if crate::xml::checked_nesting_exceeds(&expanded, crate::xml::MAX_NESTING) == Some(true) {
            self.miss(winc_i18n::t!("preview-svg-missing-nested-svg"));
            return;
        }
        let Ok(document) = roxmltree::Document::parse(&expanded) else {
            self.miss(winc_i18n::t!("preview-svg-missing-nested-svg"));
            return;
        };
        let root = document.root_element();
        if root.tag_name().name() != "svg" {
            self.miss(winc_i18n::t!("preview-svg-missing-nested-svg"));
            return;
        }
        let (iw, ih, nested_vb) = svg_dimensions(root);
        let Some((x, y, w, h)) = image_box(node, self.viewport, (iw, ih)) else {
            return;
        };
        let img_aspect = aspect(node.attribute("preserveAspectRatio"));
        let nested_ctm = fit(nested_vb, img_aspect, w, h)
            .then(Affine::translate(x, y))
            .then(ctm);
        let (ids, sheet, unknown_css) = collect_ids_and_styles(root);
        let mut nested = Parser {
            ids,
            sheet: &sheet,
            viewport: (nested_vb[2], nested_vb[3]),
            missing: Vec::new(),
            shapes: self.shapes,
            elements: self.elements,
            effect_work: self.effect_work,
            filter_work: self.filter_work,
            inside_effect: self.inside_effect,
            patterns: self.patterns,
            nested_depth: self.nested_depth + 1,
            base: None,
            image_limit: self.image_limit,
            images: HashMap::new(),
            preloaded: None,
            image_bytes: self.image_bytes,
            ramps: HashMap::new(),
            active: Vec::new(),
            glyphs: self.glyphs.clone(),
        };
        if unknown_css {
            nested.miss(winc_i18n::t!("preview-svg-missing-selectors"));
        }
        let inherited = Props {
            color: BLACK,
            ..Props::default()
        };
        let props = nested.props(root, &inherited);
        let own = nested.own(root);
        let mut items = Vec::new();
        nested.children(root, &props, nested_ctm, &mut items, 0);
        let mut root_items = Vec::new();
        nested.finish(&own, nested_ctm, items, &mut root_items);
        self.shapes = nested.shapes;
        self.elements = nested.elements;
        self.effect_work = nested.effect_work;
        self.filter_work = nested.filter_work;
        self.image_bytes = nested.image_bytes;
        for m in nested.missing {
            self.miss(m);
        }
        let clip = rect_clip(x, y, w, h, ctm);
        push_group(
            out,
            (1.0, filter::Blend::Normal),
            Some(clip),
            None,
            None,
            root_items,
        );
    }

    /// 读取 `<image>` 引用的资源：`data:` URL（位图或受限内嵌 SVG）、`file://` 路径，或相对
    /// `base` 的位图文件路径。
    ///
    /// 网络上的图片、超出限制的内嵌 SVG、找不到或无法解码的图片不绘制，并记入 `missing`。
    fn load_image(&mut self, link: &str) -> Option<LoadedImage> {
        if self.image_limit == Some(0) {
            self.miss(winc_i18n::t!("preview-svg-missing-image-undecodable"));
            return None;
        }
        let (is_svg_meta, bytes) = if let Some(data) = link.strip_prefix("data:") {
            let (meta, payload) = data.split_once(',')?;
            let is_svg_meta = meta
                .split(';')
                .next()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("image/svg+xml"));
            let is_base64 = meta
                .split(';')
                .any(|part| part.trim().eq_ignore_ascii_case("base64"));
            let bytes = if is_base64 {
                base64(payload)?
            } else {
                percent_decode(payload)
            };
            (is_svg_meta, bytes)
        } else {
            let base = self.base?;
            if link.contains("://") && !link.starts_with("file://") {
                self.miss(winc_i18n::t!("preview-svg-missing-remote-images"));
                return None;
            }
            let path = link.strip_prefix("file://").unwrap_or(link);
            let path = percent_decode(path);
            let path = std::str::from_utf8(&path).ok()?;
            // 网络路径不读取，原因见 `winc_backend::names_host`。
            if winc_backend::names_host(path) {
                self.miss(winc_i18n::t!("preview-svg-missing-remote-images"));
                return None;
            }
            let full = if winc_backend::is_remote(base) {
                winc_backend::resolve(base, path)?
            } else if cfg!(windows)
                && matches!(path.as_bytes(), [b'/', drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
            {
                PathBuf::from(&path[1..])
            } else {
                base.join(path)
            };
            // 只读取普通文件，且大小不超过 `crate::image::FILE_MAX`：`href="/dev/zero"` 或管道的
            // 读取没有尽头。
            let file = winc_backend::fs::metadata(&full)
                .ok()
                .filter(|m| m.is_file() && m.len <= crate::image::FILE_MAX);
            match file.and_then(|_| winc_backend::fs::read(&full).ok()) {
                Some(bytes) => (false, bytes),
                None => {
                    self.miss(winc_i18n::t!("preview-svg-missing-image-not-found"));
                    return None;
                }
            }
        };
        if is_svg_meta || bytes.trim_ascii_start().starts_with(b"<") {
            if self.nested_depth >= MAX_NESTED_SVG_DEPTH || bytes.len() > MAX_NESTED_SVG_BYTES {
                self.miss(winc_i18n::t!("preview-svg-missing-nested-svg"));
                return None;
            }
            let Ok(text) = std::str::from_utf8(&bytes) else {
                self.miss(winc_i18n::t!("preview-svg-missing-image-undecodable"));
                return None;
            };
            return Some(LoadedImage::Svg(Arc::from(text)));
        }
        if let Some(limit) = self.image_limit
            && crate::image::check_header(&bytes, limit).is_err()
        {
            self.miss(winc_i18n::t!("preview-svg-missing-image-undecodable"));
            return None;
        }
        let budget = self.image_limit.unwrap_or(crate::image::PIXELS_MAX) * 4;
        match crate::image::decode_bytes(&bytes) {
            Ok(pixels) => {
                let bytes = self.image_bytes + pixels.rgba.len() as u64;
                if bytes > budget {
                    self.miss(winc_i18n::t!("preview-svg-missing-images-too-large"));
                    return None;
                }
                self.image_bytes = bytes;
                Some(LoadedImage::Bitmap(Arc::new(pixels)))
            }
            Err(_) => {
                self.miss(winc_i18n::t!("preview-svg-missing-image-undecodable"));
                None
            }
        }
    }
}
