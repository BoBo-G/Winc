//! 主窗口和设置窗口的尺寸、位置及设置页停留状态。

use crate::json::Json;

/// 窗口没有最大化、全屏时的大小和位置，以及关闭时是否最大化或全屏。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WindowFrame {
    /// 窗口外框左上角的（横，纵）坐标（物理像素）；系统不告诉应用窗口的位置时为 `None`。
    pub position: Option<(f64, f64)>,
    /// 内容区的宽度（逻辑像素）。
    pub width: f64,
    /// 内容区的高度（逻辑像素）。
    pub height: f64,
    /// 记录时窗口所在显示器的缩放比例，用于在物理像素和逻辑像素之间换算。
    pub scale: f64,
    /// 关闭时是否最大化。
    pub maximized: bool,
    /// 关闭时是否全屏。
    pub fullscreen: bool,
}

impl WindowFrame {
    /// 读取窗口大小和位置，缺少有效尺寸或缩放比例时不恢复窗口。
    pub(super) fn read(value: &Json) -> Option<Self> {
        let json = value.as_object()?;
        let flag = |key: &str| json.get(key).and_then(Json::as_bool) == Some(true);
        let number = |key: &str| json.get(key).and_then(Json::as_number);
        let (width, height, scale) = (number("width")?, number("height")?, number("scale")?);
        (width > 0.0 && height > 0.0 && scale > 0.0).then_some(Self {
            position: number("x").zip(number("y")),
            width,
            height,
            scale,
            maximized: flag("maximized"),
            fullscreen: flag("fullscreen"),
        })
    }

    /// 返回写进 `state.json` 的窗口大小和位置。
    pub(super) fn json(&self) -> Json {
        let mut window = vec![
            ("width", Json::Number(self.width)),
            ("height", Json::Number(self.height)),
            ("scale", Json::Number(self.scale)),
            ("maximized", Json::Bool(self.maximized)),
        ];
        if self.fullscreen {
            window.push(("fullscreen", Json::Bool(true)));
        }
        if let Some((x, y)) = self.position {
            window.push(("x", Json::Number(x)));
            window.push(("y", Json::Number(y)));
        }
        Json::object(window)
    }
}

/// 上次关闭设置时停留的分类页与滚动位置（逻辑像素）。
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsView {
    /// 分类页的稳定键名（见 `winc_layout::SettingsPage::key`）。
    pub page: String,
    /// 右侧内容区的滚动位置（逻辑像素）。
    pub scroll: f32,
    /// 左侧分类栏的滚动位置（逻辑像素）。
    pub nav_scroll: f32,
}

impl SettingsView {
    /// 恢复设置页和滚动位置。缺少页名时忽略该项，无效的滚动位置从顶部开始。
    pub(super) fn read(value: &Json) -> Option<Self> {
        let object = value.as_object()?;
        let page = object
            .get("page")
            .and_then(Json::as_str)
            .filter(|page| !page.is_empty())?
            .to_owned();
        let finite = |key| {
            object
                .get(key)
                .and_then(Json::as_number)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map_or(0.0, |v| v as f32)
        };
        Some(Self {
            page,
            scroll: finite("scroll"),
            nav_scroll: finite("navScroll"),
        })
    }

    /// 保存设置页与两侧的滚动位置。
    pub(super) fn json(&self) -> Json {
        let finite = |v: f32| {
            if v.is_finite() && v > 0.0 {
                f64::from(v)
            } else {
                0.0
            }
        };
        Json::object(vec![
            ("page", Json::String(self.page.clone())),
            ("scroll", Json::Number(finite(self.scroll))),
            ("navScroll", Json::Number(finite(self.nav_scroll))),
        ])
    }
}
