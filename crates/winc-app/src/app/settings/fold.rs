//! 设置子项的过渡。配置和键盘遍历立即使用新状态，收起途中子项仍参与绘制。

use super::*;
use winc_layout::SettingsFold;

#[derive(Debug)]
pub(in crate::app) struct DetailSlide {
    pub(in crate::app) clock: animation::Clock,
    parent: Setting,
    closing_keys: Option<Vec<char>>,
    opening: bool,
    from: f32,
    scroll: f32,
}

impl SettingsState {
    /// 显示比例与自动滚动使用同一条曲线，页面底端的主项会随子项一起平移。
    pub(crate) fn fold_frame(&self) -> (Option<SettingsFold<'_>>, f32) {
        let Some(slide) = self
            .fold
            .as_ref()
            .filter(|s| s.parent.page() == self.selected.page())
        else {
            return (None, self.scroll);
        };
        let to = if slide.opening { 1.0 } else { 0.0 };
        let t = animation::stage(slide.clock.linear(), 0.0, 1.0);
        let fold = SettingsFold {
            parent: slide.parent,
            vim_keys: slide
                .closing_keys
                .as_deref()
                .unwrap_or(&self.listed.vim_keys),
            share: slide.from + (to - slide.from) * t,
        };
        (Some(fold), slide.scroll + (self.scroll - slide.scroll) * t)
    }
}

impl App {
    /// 只在当前页的主项发生变化时播放过渡。Vim 模式关闭后不再能查询原来的冲突键。
    pub(in crate::app) fn with_settings_fold(
        &mut self,
        parent: Setting,
        change: impl FnOnce(&mut Self),
    ) {
        let Some(was_open) = self.settings.listed.expanded(parent) else {
            return change(self);
        };
        if !self.settings.open
            || self.settings_searching()
            || self.settings.selected.page() != parent.page()
        {
            return change(self);
        }
        let closing_keys =
            (parent == Setting::VimMode && was_open).then(|| self.settings.listed.vim_keys.clone());
        // 在同一开关上快速反向切换时，从现在看到的高度和滚动位置接着播放。
        let (current, scroll) = self.settings.fold_frame();
        let from = current
            .filter(|fold| fold.parent == parent)
            .map(|fold| fold.share);
        self.settings.fold = None;
        change(self);
        let opening = !was_open;
        if self.settings.listed.expanded(parent) != Some(opening) {
            return;
        }
        if parent == Setting::GitGenerateCommitMessage {
            self.reveal_setting_rows(parent);
        }
        if let Some(clock) = self.clock(animation::FOLD_ANIMATION) {
            self.settings.fold = Some(DetailSlide {
                clock,
                parent,
                closing_keys,
                opening,
                scroll,
                from: from.unwrap_or(if opening { 0.0 } else { 1.0 }),
            });
        }
    }

    /// 主项可见时按需上移。收起后若内容不足一屏，滚动量回到有效范围内。
    pub(super) fn reveal_setting_rows(&mut self, parent: Setting) {
        let layout = self.settings_layout();
        // AI 设置可跨多组，只需露出提示词和接口设置的开头。
        let last = if parent == Setting::GitGenerateCommitMessage {
            layout.row(Setting::AiBaseUrl)
        } else {
            layout.last_child(parent)
        };
        if let Some(main) = layout.row(parent)
            && main.row.intersect(layout.body).h > 0.0
            && let Some(last) = last
        {
            let extra = last.row.bottom() + SETTINGS_GROUP_GAP - layout.body.bottom();
            let available = (main.row.y - layout.body.y - SETTINGS_GROUP_GAP).max(0.0);
            self.settings.scroll += extra.clamp(0.0, available);
        }
        self.settings.scroll = self.settings.scroll.min(layout.max_scroll());
    }
}
