//! 普通文档的纯文本全部替换。沿用查找的检查点，每次只保留一个匹配窗口。
//! 从原文和替换模板构造候选，期间不修改文档。提交时再次核对文档、查找条件和位置跟踪状态。

use std::sync::atomic::{AtomicBool, Ordering};

use ropey::{Rope, RopeBuilder};

use super::*;
use crate::document::replaced::SearchMap;

/// 达到此处数或预计写入量达到一次时钟检查的字节数时，在后台重新查找和构造正文。
const BACKGROUND_MATCHES: usize = 1024;

/// 固定替换文字累计写入超过 256 MiB 时先说明放大的规模。这里只改变确认流程，允许继续。
const CONFIRM_BYTES: usize = 256 << 20;

/// 用户看到的写入量和对应的查找条件。确认后只能用于原文档的同一版本。
#[derive(Debug)]
pub struct ReplaceConfirmation {
    key: Key,
    ending: &'static str,
    options: Options,
    query: String,
    replacement: String,
    count: usize,
    bytes: usize,
}

impl ReplaceConfirmation {
    /// 固定替换文字经换行符转换后的累计写入字节数，不含保留的原文和内存开销。
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// 全部替换的启动结果。
pub enum ReplaceAll {
    /// 已完成，值为替换的处数。
    Done(usize),
    /// 需要在后台准备的替换。
    Background(Box<ReplaceAllJob>),
    /// 在构造候选或分配每处替换文本前先由用户确认。
    Confirm(Arc<ReplaceConfirmation>),
}

/// 从同一文档版本和同一次查找取得的快照。
pub struct ReplaceAllJob {
    window: Search,
    original: Rope,
    ending: &'static str,
}

/// 准备完成的替换，在应用之前仍可丢弃。
pub struct PreparedReplacement {
    source: Box<ReplaceAllJob>,
    text: Rope,
    first: usize,
    positions: SearchMap,
}

impl Search {
    /// 开始全部替换。可在后台从快照生成结果时返回任务，其他情况按原有事务执行。
    ///
    /// # Errors
    ///
    /// 文档只读、搜索未完成、结果不全或匹配数超过上限时返回原因。
    pub fn start_replace_all(&mut self, doc: &mut Document) -> Result<ReplaceAll, &'static str> {
        self.start(doc, None)
    }

    /// 用户确认大批量写入后，重新核对查找条件。
    ///
    /// # Errors
    ///
    /// 除了 [`Self::start_replace_all`] 的错误，条件已经变化时也不执行替换。
    pub fn confirm_replace_all(
        &mut self,
        doc: &mut Document,
        confirmation: &ReplaceConfirmation,
    ) -> Result<ReplaceAll, &'static str> {
        self.start(doc, Some(confirmation))
    }

    fn start(
        &mut self,
        doc: &mut Document,
        confirmed: Option<&ReplaceConfirmation>,
    ) -> Result<ReplaceAll, &'static str> {
        if let Some(reason) = doc.readonly_reason() {
            return Err(reason);
        }
        self.update(doc);
        if !self.is_counted() {
            return Err(t!("editor-replace-all-pending"));
        }
        if self.gave_up() {
            return Err(t!("editor-replace-all-gave-up"));
        }
        if doc.is_large() && self.exceeds_match_limit() {
            return Err(t!("editor-large-whole-file"));
        }
        if self.total > MAX_REPLACE_ALL {
            return Err(t!("editor-replace-all-too-many"));
        }

        let ending = doc.line_ending.as_str();
        let estimate = self.total.saturating_mul(self.replacement.len());
        if let Some(prior) = confirmed {
            if Some(prior.key) != self.key
                || prior.ending != ending
                || prior.options != self.options()
                || prior.query != self.query
                || prior.replacement != self.replacement
                || prior.count != self.total
            {
                return Err(t!("editor-replace-all-changed"));
            }
        } else if estimate > CONFIRM_BYTES / 2
            && (!self.regex || !self.replacement.contains(['$', '\\']))
        {
            // 正则查询也可以直接写入固定文字。分组引用和转义则由正则模板按匹配展开。
            // LF 转 CRLF 最多翻倍，只有接近确认线时才需要精确计算。
            let inserted = normalize_newlines(&self.replacement, ending);
            let bytes = self
                .total
                .checked_mul(inserted.len())
                .ok_or(t!("editor-replace-all-incomplete"))?;
            if bytes > CONFIRM_BYTES {
                return Ok(ReplaceAll::Confirm(Arc::new(ReplaceConfirmation {
                    key: self.key.ok_or(t!("editor-replace-all-incomplete"))?,
                    ending,
                    options: self.options(),
                    query: self.query.clone(),
                    replacement: self.replacement.clone(),
                    count: self.total,
                    bytes,
                })));
            }
        }
        if !self.regex
            && (self.total >= BACKGROUND_MATCHES || estimate >= CLOCK_BYTES)
            && doc.can_swap_search_text()
            && let Some(original) = doc.text().rope()
        {
            return Ok(ReplaceAll::Background(Box::new(ReplaceAllJob {
                window: self.clone(),
                original: original.clone(),
                ending,
            })));
        }
        let all;
        let ranges = if self.exceeds_match_limit() {
            all = self.all_matches(doc.text());
            &all
        } else {
            &self.matches
        };
        if ranges.len() != self.total {
            return Err(t!("editor-replace-all-incomplete"));
        }
        let edits = self.edits_for(doc, ranges);
        if edits.len() != self.total {
            return Err(t!("editor-replace-all-incomplete"));
        }
        Self::apply_edits(doc, edits).map(ReplaceAll::Done)
    }

    /// 同步完成全部替换，返回替换的处数。界面使用 [`Self::start_replace_all`]。
    ///
    /// # Errors
    ///
    /// 需要用户确认时返回提示。其他错误与 [`Self::start_replace_all`] 和 [`ReplaceAllJob::prepare`] 相同。
    pub fn replace_all(&mut self, doc: &mut Document) -> Result<usize, &'static str> {
        match self.start_replace_all(doc)? {
            ReplaceAll::Done(n) => Ok(n),
            ReplaceAll::Background(job) => job.prepare(&AtomicBool::new(false))?.apply(self, doc),
            ReplaceAll::Confirm(_) => Err(t!("editor-replace-all-confirm-required")),
        }
    }
}

impl ReplaceAllJob {
    /// 按窗口填充新文本。调用方关闭查找条时可通过 `cancel` 停止准备。
    ///
    /// # Errors
    ///
    /// 已取消、断点与计数不符、范围交叠或越界时丢弃候选。
    pub fn prepare(
        mut self: Box<Self>,
        cancel: &AtomicBool,
    ) -> Result<PreparedReplacement, &'static str> {
        let search = &mut self.window;
        let text = &self.original;
        let incomplete = t!("editor-replace-all-incomplete");
        let check = || {
            if cancel.load(Ordering::Relaxed) {
                Err(t!("editor-replace-all-cancelled"))
            } else {
                Ok(())
            }
        };
        check()?;
        let replacement = std::mem::take(&mut search.replacement);
        let inserted = normalize_newlines(&replacement, self.ending);
        // 只检查地址空间可表示性。写入量可能远大于被替换的原文。
        if search
            .total
            .checked_mul(inserted.len())
            .and_then(|n| n.checked_add(text.len_bytes()))
            .is_none()
        {
            return Err(incomplete);
        }
        let mut result = RopeBuilder::new();
        let mut positions = SearchMap::new(inserted.chars().count());
        let mut last = 0;
        let mut first = None;
        let mut count = 0;
        let mut append = |ranges: &[(usize, usize)]| -> Result<(), &'static str> {
            for &(start, end) in ranges {
                check()?;
                if start < last || start >= end || end > text.len_chars() {
                    return Err(incomplete);
                }
                first.get_or_insert(start);
                if start > last {
                    for chunk in text.slice(last..start).chunks() {
                        check()?;
                        result.append(chunk);
                    }
                }
                positions.push(start, end);
                let mut part = inserted.as_ref();
                while part.len() > CLOCK_BYTES {
                    let (chunk, rest) = part.split_at(part.floor_char_boundary(CLOCK_BYTES));
                    result.append(chunk);
                    check()?;
                    part = rest;
                }
                result.append(part);
                last = end;
                count += 1;
            }
            Ok(())
        };
        if search.exceeds_match_limit() {
            if search.checkpoints.len() != search.total.div_ceil(CHECKPOINT_INTERVAL) {
                return Err(incomplete);
            }
            let step = MAX_MATCHES / CHECKPOINT_INTERVAL;
            for checkpoint in (0..search.checkpoints.len()).step_by(step) {
                search.refill(checkpoint);
                while let Some(from) = search.resume.take() {
                    check()?;
                    search.scan_from(text, from, SLICE, true);
                }
                if search.matches.len() != MAX_MATCHES.min(search.total - search.base) {
                    return Err(incomplete);
                }
                append(&search.matches)?;
            }
        } else {
            append(&search.matches)?;
        }
        if count != search.total {
            return Err(incomplete);
        }
        for chunk in text.slice(last..).chunks() {
            check()?;
            result.append(chunk);
        }
        check()?;
        search.replacement = replacement;
        Ok(PreparedReplacement {
            source: self,
            text: result.finish(),
            first: first.ok_or(incomplete)?,
            positions,
        })
    }
}

impl PreparedReplacement {
    /// 核对发起时的条件，换入新文本并记为一次可撤销的修改。
    ///
    /// # Errors
    ///
    /// 文档切换、正文、换行符、查找或替换条件发生变化，或现在无法整体换入时返回原因。
    pub fn apply(self, search: &Search, doc: &mut Document) -> Result<usize, &'static str> {
        if let Some(reason) = doc.readonly_reason() {
            return Err(reason);
        }
        let old = &self.source.window;
        if !old.is_for(doc)
            || doc.line_ending.as_str() != self.source.ending
            || search.query != old.query
            || search.replacement != old.replacement
            || search.options() != old.options()
            || !doc.can_swap_search_text()
            || !doc
                .text()
                .rope()
                .is_some_and(|r| r.is_instance(&self.source.original))
        {
            return Err(t!("editor-replace-all-changed"));
        }
        doc.swap_search_text(self.text, self.first, self.positions);
        Ok(old.total)
    }
}
