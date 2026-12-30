//! 设置页中的数值设置。输入框和加减按钮共用取值范围、逐档调整和配置写回逻辑。
//! 草稿在提交前只改变输入框中的文字，不改变正在使用的设置。

use std::ops::RangeInclusive;

use super::*;

/// 设置页中背景图片不透明度每次调整的量（百分比）。
const OPACITY_STEP: f32 = 5.0;

/// 设置页中字重每次调整的量。
const FONT_WEIGHT_STEP: f32 = 100.0;

/// 设置页中行高与字号之比每 1 倍分成的档数：每档 0.1 倍，12 号字下约 1 像素。
const LINE_HEIGHT_DIVISIONS: f32 = 10.0;

/// 设置页中鼠标滚轮灵敏度每 1 倍分成的档数：每档 0.25 倍。
const WHEEL_SPEED_DIVISIONS: f32 = 4.0;

/// 设置页中等待模型响应的时间每次调整的量（秒）：取自调参，逐秒调整过细。
const AI_TIMEOUT_STEP: f32 = 10.0;

/// 设置页中行尾追溯悬浮延迟每次调整的量（毫秒）。
const BLAME_HOVER_DELAY_STEP: f32 = 100.0;

/// 终端回滚缓冲每次调整的行数，默认容量的十分之一。
const SCROLLBACK_STEP: f32 = 1000.0;

/// Vim 映射等待时间每次调整的毫秒数，默认时长的十分之一。
const VIM_TIMEOUT_STEP: f32 = 100.0;

/// Vim 复制高亮每次调整的毫秒数，从默认时长减三档即关闭高亮。
const VIM_YANK_STEP: f32 = 50.0;

/// 把数值调整一档，结果限制在 `range` 内。
pub(super) fn step_amount(value: f32, amount: f32, up: bool, range: RangeInclusive<f32>) -> f32 {
    let next = if up { value + amount } else { value - amount };
    // 保留两位小数以内的输入，避免 5.1 减 5 后写出 0.099999905。配置中更精细的值不取整。
    let hundredths = |n: f32| (n * 100.0).round() / 100.0;
    // 大整数乘 100 可能超出 f32 的精确范围，回滚缓冲的行数等整数结果不必舍入。
    let next = if next.fract() != 0.0 && value == hundredths(value) {
        hundredths(next)
    } else {
        next
    };
    next.clamp(*range.start(), *range.end())
}

/// 按 `1 / divisions` 一档把 `current` 调大（`up` 为 `true`）或调小一档，限制在 `range` 内。
///
/// 不在档位上的值移到该方向上最近的一档；按档位序号计算，避免浮点累加误差。
fn step_fraction(current: f32, divisions: f32, up: bool, range: RangeInclusive<f32>) -> f32 {
    // 序号的浮点误差在 0.001 档以内时视为已在档位上。
    let index = current * divisions;
    let next = if up {
        (index + 1e-3).floor() + 1.0
    } else {
        (index - 1e-3).ceil() - 1.0
    };
    (next / divisions).clamp(*range.start(), *range.end())
}

/// 整数和小数从当前值加减固定的量。行高和滚轮速度向指定方向移至最近的档位。
#[derive(Clone, Copy)]
enum Increment {
    Integer(f32),
    Decimal(f32),
    LineHeight,
    WheelSpeed,
}

/// 数值设置当前的有效值和编辑规则。整数项的上限均不超过一百万，能以 `f32` 精确表示。
struct Number {
    value: f32,
    range: RangeInclusive<f32>,
    increment: Increment,
}

fn invalid_number() -> String {
    t!("settings-stepper-number").to_owned()
}

impl Number {
    fn text(&self, value: f32) -> String {
        if matches!(self.increment, Increment::Integer(_)) {
            return format!("{value:.0}");
        }
        // 行高至少显示一位小数（如 2.0），其余设置只显示有效的小数位。
        let mut text = format!("{value:.2}");
        if text.ends_with('0') {
            text.pop();
            if !matches!(self.increment, Increment::LineHeight) && text.ends_with(".0") {
                text.truncate(text.len() - 2);
            }
        }
        text
    }

    fn next(&self, current: f32, up: bool) -> f32 {
        match self.increment {
            Increment::Integer(amount) | Increment::Decimal(amount) => {
                step_amount(current, amount, up, self.range.clone())
            }
            Increment::LineHeight => {
                step_fraction(current, LINE_HEIGHT_DIVISIONS, up, self.range.clone())
            }
            Increment::WheelSpeed => {
                step_fraction(current, WHEEL_SPEED_DIVISIONS, up, self.range.clone())
            }
        }
    }

    fn range_error(&self) -> String {
        let range = format!("{}–{}", self.range.start(), self.range.end());
        t!("settings-stepper-range", range = range)
    }

    // 逐字符检查整段输入，避免过滤粘贴内容时把 1.5 变为 15。允许暂时留空或只有小数点。
    fn input(&self, text: &str) -> Result<String, String> {
        // 最长不超过 f32 最大有限值的十进制整数位数，限制大段粘贴时的分配。
        const LIMIT: usize = f32::MAX_10_EXP as usize + 1;
        let mut result = String::with_capacity(text.len().min(LIMIT));
        let mut point = None;
        for c in text.chars() {
            if result.len() == LIMIT {
                return Err(self.range_error());
            }
            let c = match c {
                '0'..='9' => c,
                '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
                '.' | '．' | '。' => {
                    if matches!(self.increment, Increment::Integer(_)) {
                        return Err(t!("settings-stepper-integer").to_owned());
                    }
                    if point.is_some() {
                        return Err(invalid_number());
                    }
                    point = Some(result.len());
                    '.'
                }
                _ => return Err(invalid_number()),
            };
            result.push(c);
        }
        if let Some(point) = point
            && result.len() - point - 1 > 2
        {
            return Err(t!("settings-stepper-precision").to_owned());
        }
        Ok(result)
    }

    fn parse(&self, text: &str) -> Result<f32, String> {
        let value = self
            .input(text)?
            .parse::<f32>()
            .map_err(|_| invalid_number())?;
        if !self.range.contains(&value) {
            return Err(self.range_error());
        }
        Ok(value)
    }
}

impl App {
    /// 编辑区竖直滚动条滑块平时的宽度（逻辑像素）。
    pub(in crate::app) fn scrollbar_width(&self) -> f32 {
        (self.config.scrollbar_width).unwrap_or(winc_theme::SCROLLBAR_THUMB)
    }

    fn stepper_number(&self, setting: Setting) -> Option<Number> {
        use Increment::{Decimal, Integer, LineHeight, WheelSpeed};
        let (value, range, increment) = match setting {
            Setting::EditorSize => (
                self.config.editor_size.unwrap_or(CODE_FONT),
                Config::EDITOR_SIZE_RANGE,
                Decimal(1.0),
            ),
            Setting::EditorLineHeight => (
                self.config.editor_line_height.unwrap_or(LINE_HEIGHT_RATIO),
                Config::LINE_HEIGHT_RANGE,
                LineHeight,
            ),
            Setting::MouseWheelSpeed => (
                self.config.mouse_wheel_scroll_sensitivity.unwrap_or(1.0),
                Config::WHEEL_SPEED_RANGE,
                WheelSpeed,
            ),
            Setting::ScrollbarWidth => (
                self.scrollbar_width(),
                Config::SCROLLBAR_WIDTH_RANGE,
                Decimal(1.0),
            ),
            Setting::UiSize => (
                self.config.ui_size.unwrap_or(UI_FONT),
                Config::UI_SIZE_RANGE,
                Decimal(1.0),
            ),
            Setting::FontWeight => (
                f32::from(ui_font_weight(&self.config)),
                Config::FONT_WEIGHT_RANGE,
                Integer(FONT_WEIGHT_STEP),
            ),
            Setting::EditorFontWeight => (
                f32::from(editor_font_weight(&self.config)),
                Config::FONT_WEIGHT_RANGE,
                Integer(FONT_WEIGHT_STEP),
            ),
            Setting::BackgroundOpacity => (
                (self.config.ui_background_opacity).unwrap_or(Config::BACKGROUND_OPACITY),
                Config::BACKGROUND_OPACITY_RANGE,
                Decimal(OPACITY_STEP),
            ),
            Setting::TerminalSize => (
                ViewFonts::of(&self.config).terminal,
                Config::EDITOR_SIZE_RANGE,
                Decimal(1.0),
            ),
            Setting::TerminalLineHeight => (
                self.config
                    .terminal_line_height
                    .unwrap_or(LINE_HEIGHT_RATIO),
                Config::LINE_HEIGHT_RANGE,
                LineHeight,
            ),
            Setting::TerminalFontWeight => (
                f32::from(terminal_font_weight(&self.config)),
                Config::FONT_WEIGHT_RANGE,
                Integer(FONT_WEIGHT_STEP),
            ),
            Setting::TerminalScrollback => (
                self.terminal_scrollback() as f32,
                Config::SCROLLBACK_RANGE,
                Integer(SCROLLBACK_STEP),
            ),
            Setting::TerminalMinimumContrast => (
                self.terminal_contrast(),
                Config::CONTRAST_RANGE,
                Decimal(0.5),
            ),
            Setting::VimScrollOff => (
                self.config.vim_scroll_off.unwrap_or_default() as f32,
                Config::VIM_SCROLL_OFF_RANGE,
                Integer(1.0),
            ),
            Setting::VimYankHighlight => (
                self.vim_yank_highlight() as f32,
                Config::VIM_YANK_HIGHLIGHT_RANGE,
                Integer(VIM_YANK_STEP),
            ),
            Setting::VimTimeoutLen => (
                self.vim_mapping_timeout() as f32,
                Config::VIM_TIMEOUT_LEN_RANGE,
                Integer(VIM_TIMEOUT_STEP),
            ),
            Setting::MarkdownSize => (
                crate::app::preview::markdown::laid::body_size(self),
                Config::EDITOR_SIZE_RANGE,
                Decimal(1.0),
            ),
            Setting::TabWidth => (
                self.config.tab_width.unwrap_or(Editor::DEFAULT_TAB_WIDTH) as f32,
                Config::TAB_WIDTH_RANGE,
                Integer(1.0),
            ),
            Setting::MaxTabs => (
                self.config.max_tabs.unwrap_or(0) as f32,
                Config::MAX_TABS_RANGE,
                Integer(1.0),
            ),
            Setting::GitScanDepth => (
                self.repository_scan_depth() as f32,
                Config::REPOSITORY_SCAN_DEPTH_RANGE,
                Integer(1.0),
            ),
            Setting::GitInlineBlameHoverDelay => (
                self.config
                    .git_inline_blame_hover_delay
                    .unwrap_or(Config::GIT_INLINE_BLAME_HOVER_DELAY) as f32,
                Config::GIT_INLINE_BLAME_HOVER_DELAY_RANGE,
                Integer(BLAME_HOVER_DELAY_STEP),
            ),
            Setting::LspInitializeTimeout => (
                self.config
                    .lsp_initialize_timeout
                    .unwrap_or(Config::LSP_INITIALIZE_TIMEOUT) as f32,
                Config::LSP_INITIALIZE_TIMEOUT_RANGE,
                Integer(5.0),
            ),
            Setting::AiTimeout => (
                self.config.ai_timeout.unwrap_or(Config::AI_TIMEOUT) as f32,
                Config::AI_TIMEOUT_RANGE,
                Integer(AI_TIMEOUT_STEP),
            ),
            _ => return None,
        };
        Some(Number {
            value,
            range,
            increment,
        })
    }

    /// 返回数值设置当前的显示值，以及是否已到范围的下限、上限（到限的一侧按钮变淡）。
    pub(crate) fn setting_value(&self, setting: Setting) -> (String, bool, bool) {
        let Some(number) = self.stepper_number(setting) else {
            return (String::new(), true, true);
        };
        let value = number.value;
        let text = if setting == Setting::MaxTabs && value == 0.0 {
            t!("settings-max-tabs-unlimited").to_owned()
        } else {
            number.text(value)
        };
        (
            text,
            value <= *number.range.start(),
            value >= *number.range.end(),
        )
    }

    /// 返回开始编辑时的数值文字。「不限制」以对应的数字 0 填入。
    pub(super) fn stepper_text(&self, setting: Setting) -> String {
        self.stepper_number(setting)
            .map(|number| number.text(number.value))
            .unwrap_or_default()
    }

    /// 正在编辑加减按钮之间的数值。
    pub(in crate::app) fn editing_stepper(&self) -> bool {
        matches!(&self.settings.editing, Some((s, _)) if s.control() == SettingControl::Stepper)
    }

    /// 先检查粘贴原文，再检查替换选区后的数字。输入不合法时保留草稿及选区。
    pub(in crate::app) fn insert_stepper_text(&mut self, text: &str) {
        let Some((setting, field)) = &self.settings.editing else {
            return;
        };
        let setting = *setting;
        let Some(number) = self.stepper_number(setting) else {
            return;
        };
        let input = number.input(text).and_then(|insert| {
            let (from, to) = field.selection();
            let mut next = field.text().to_owned();
            next.replace_range(from..to, &insert);
            number.input(&next)?;
            Ok(insert)
        });
        match input {
            Ok(insert) => {
                // 重输相同的数字也能解除上一次被拒绝的粘贴提示。
                self.settings.error = None;
                self.edit_field(|field| field.insert(&insert));
            }
            Err(reason) => self.stepper_error(setting, reason),
        }
    }

    /// 上下键只调整草稿，回车或失焦才写回。调用方已排除未改动的提交，保留原始精度和继承关系。
    pub(in crate::app) fn edit_stepper(&mut self, up: Option<bool>) {
        let Some((setting, field)) = &self.settings.editing else {
            return;
        };
        let setting = *setting;
        let Some(number) = self.stepper_number(setting) else {
            return;
        };
        let current = match number.parse(field.text()) {
            Ok(value) => value,
            Err(reason) => return self.stepper_error(setting, reason),
        };
        if let Some(up) = up {
            let next = number.text(number.next(current, up));
            self.edit_field(|field| {
                field.set_text(&next);
                true
            });
        } else {
            self.settings_close_field();
            if current != number.value {
                self.set_stepper(setting, current);
            }
            self.request_redraw();
        }
    }

    fn stepper_error(&mut self, setting: Setting, reason: String) {
        self.settings.error = Some((setting, reason));
        self.request_redraw();
    }

    /// 将设置调大（`up` 为 `true`）或调小一档，并写回配置。
    pub(in crate::app) fn settings_adjust(&mut self, setting: Setting, up: bool) {
        if let Some(number) = self.stepper_number(setting) {
            if matches!(&self.settings.error, Some((s, _)) if *s == setting) {
                self.settings.error = None;
                self.request_redraw();
            }
            let next = number.next(number.value, up);
            if next != number.value {
                self.set_stepper(setting, next);
            }
        }
    }

    // 手动输入与逐档调整共用写回逻辑。调用前已按配置的范围和精度校验数值。
    fn set_stepper(&mut self, setting: Setting, next: f32) {
        self.vim_forget_option(setting);
        match setting {
            Setting::EditorSize => {
                self.config.editor_size = Some(next);
                self.apply_fonts().ok();
            }
            Setting::EditorLineHeight => {
                self.config.editor_line_height = Some(next);
                self.apply_font_sizes();
            }
            Setting::MouseWheelSpeed => self.config.mouse_wheel_scroll_sensitivity = Some(next),
            Setting::ScrollbarWidth => {
                self.config.scrollbar_width = Some(next);
                self.relayout();
            }
            Setting::UiSize => {
                self.config.ui_size = Some(next);
                self.apply_fonts().ok();
            }
            Setting::FontWeight | Setting::EditorFontWeight | Setting::TerminalFontWeight => {
                let weight = next as u16;
                let changed = (weight != Config::FONT_WEIGHT).then_some(weight);
                match setting {
                    Setting::FontWeight => self.config.ui_font_weight = changed,
                    Setting::EditorFontWeight => self.config.editor_font_weight = changed,
                    // 与终端字号相同，调整后不再随编辑区字重变化。
                    _ => self.config.terminal_font_weight = Some(weight),
                }
                self.apply_fonts().ok();
            }
            Setting::BackgroundOpacity => self.config.ui_background_opacity = Some(next),
            Setting::TerminalSize => {
                self.config.terminal_size = Some(next);
                self.apply_font_sizes();
            }
            Setting::TerminalLineHeight => {
                self.config.terminal_line_height = Some(next);
                self.apply_font_sizes();
            }
            Setting::TerminalScrollback => self.config.terminal_scrollback = Some(next as u32),
            Setting::TerminalMinimumContrast => {
                self.config.terminal_minimum_contrast = Some(next);
                self.terminal_theme_changed();
            }
            Setting::VimScrollOff => self.config.vim_scroll_off = Some(next as usize),
            Setting::VimYankHighlight => self.config.vim_yank_highlight = Some(next as u32),
            Setting::VimTimeoutLen => self.config.vim_timeout_len = Some(next as u32),
            Setting::MarkdownSize => {
                use crate::app::preview::markdown::laid::scaled_body_size;
                // 调回随编辑区变化的字号时清除设置，之后继续随编辑区字号变化。
                self.config.markdown_size = (next != scaled_body_size(self)).then_some(next);
            }
            Setting::TabWidth => {
                self.config.tab_width = Some(next as usize);
                self.editor.tab_width = next as usize;
                self.editor
                    .set_indent_defaults(self.config.insert_spaces, self.config.tab_width);
                self.refresh_language_defaults();
                self.ensure_caret_visible();
            }
            Setting::MaxTabs => self.config.max_tabs = Some(next as usize),
            // 加深后查找新增的层；减少层数不移除已列出的仓库。
            Setting::GitScanDepth => {
                self.config.repository_scan_depth = Some(next as usize);
                self.git_scan_repositories();
            }
            Setting::LspInitializeTimeout => self.config.lsp_initialize_timeout = Some(next as u64),
            Setting::AiTimeout => self.config.ai_timeout = Some(next as u64),
            Setting::GitInlineBlameHoverDelay => {
                self.config.git_inline_blame_hover_delay = Some(next as u64);
            }
            _ => return,
        }
        self.save_config();
        self.request_redraw();
    }
}
