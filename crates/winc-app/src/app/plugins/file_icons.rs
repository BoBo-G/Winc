//! 插件提供的文件与目录图标：按文件名或目录名查找插件目录中的 SVG 图标，并保持图标自身的颜色。

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use cpui_render::{Frame, Rect};
use winc_syntax::FileNames;

use super::interface::{Icon, IconPixels};
use super::*;

/// 文件与目录图标在逻辑像素中的最长边，略大于 12 像素宽的图标位，与同一行的文字留有间隔。
const EDGE: f32 = 13.0;

/// 已启用插件提供的文件与目录图标。名称查到的是 `icons` 中的序号。
#[derive(Debug, Default, PartialEq)]
pub(super) struct FileIcons {
    names: FileNames<usize>,
    directory_names: BTreeMap<String, usize>,
    icons: Vec<Icon>,
}

impl FileIcons {
    /// 加入插件 `plugin` 的文件与目录图标，`file_icons` 与 `directory_icons` 是各条目已读取的图标。
    ///
    /// 已有插件登记的名称保留原条目，并向 `problems` 报告冲突。
    pub(super) fn add(
        &mut self,
        plugin: &Plugin,
        file_icons: &[Option<Icon>],
        directory_icons: &[Option<Icon>],
        problems: &mut Vec<String>,
    ) {
        let mut taken = Vec::new();
        for (entry, icon) in plugin.file_icons.iter().zip(file_icons) {
            let Some(icon) = icon else { continue };
            let index = self.icons.len();
            let mut used = false;
            let extensions = entry.extensions.iter().map(|name| (name, false));
            let names = entry.file_names.iter().map(|name| (name, true));
            for (name, exact) in extensions.chain(names) {
                if self.names.insert(name, exact, index) {
                    used = true;
                } else {
                    taken.push(name.clone());
                }
            }
            if used {
                self.icons.push(icon.clone());
            }
        }
        if !taken.is_empty() {
            let names = super::provides::listed(&taken);
            problems.push(super::contributions::conflict("fileIcons", &names));
        }
        let mut taken = Vec::new();
        for (entry, icon) in plugin.directory_icons.iter().zip(directory_icons) {
            let Some(icon) = icon else { continue };
            let index = self.icons.len();
            let mut used = false;
            for name in &entry.directory_names {
                match self.directory_names.entry(name.clone()) {
                    Entry::Vacant(slot) => {
                        slot.insert(index);
                        used = true;
                    }
                    Entry::Occupied(_) => taken.push(name.clone()),
                }
            }
            if used {
                self.icons.push(icon.clone());
            }
        }
        if !taken.is_empty() {
            let names = super::provides::listed(&taken);
            problems.push(super::contributions::conflict("directoryIcons", &names));
        }
    }

    /// 返回文件名 `name` 的图标序号：先按完整文件名，再按最长的匹配扩展名。
    pub(super) fn find(&self, name: &str) -> Option<usize> {
        self.names.get(name).copied()
    }

    /// 返回目录名 `name` 的图标序号。
    pub(super) fn find_directory(&self, name: &str) -> Option<usize> {
        self.directory_names.get(name).copied()
    }
}

impl App {
    /// 返回插件为文件名 `name` 提供的图标序号，没有时为 `None`。
    pub(crate) fn plugin_file_icon(&self, name: &str) -> Option<usize> {
        self.contributions()?.file_icons.find(name)
    }

    /// 返回插件为目录名 `name` 提供的图标序号，没有时为 `None`。
    pub(crate) fn plugin_directory_icon(&self, name: &str) -> Option<usize> {
        self.contributions()?.file_icons.find_directory(name)
    }

    /// 以 `center` 为中心绘制序号为 `index` 的插件图标。图标正在栅格化时留空，无法绘制时返回
    /// `false`，调用方绘制内置图标。
    pub(crate) fn draw_plugin_icon(
        &self,
        frame: &mut Frame<'_>,
        index: usize,
        (cx, cy): (f32, f32),
        clip: Rect,
    ) -> bool {
        let Some(icon) = self
            .contributions()
            .and_then(|active| active.file_icons.icons.get(index))
        else {
            return false;
        };
        let scale = frame.scale();
        let edge = (EDGE * scale).round().max(1.0) as u32;
        let pixels = match icon.natural(self, edge) {
            IconPixels::Ready(pixels) => pixels,
            IconPixels::Pending => return true,
            IconPixels::Failed => return false,
        };
        let fit = EDGE / pixels.width.max(pixels.height).max(1) as f32;
        let (w, h) = (pixels.width as f32 * fit, pixels.height as f32 * fit);
        let snap = |value: f32| (value * scale).round() / scale;
        let rect = Rect::new(snap(cx - w / 2.0), snap(cy - h / 2.0), w, h);
        frame.pixels_scaled(rect, pixels.width, pixels.height, &pixels.rgba, clip);
        true
    }
}
