//! 快速打开的文件匹配：子序列打分和带 `*` 的文件名筛选，文件多时分成几个线程计算。

use super::*;

/// 给 `candidates`（为 `None` 时是整张表）里的每个文件打分，返回命中的 `(分数, 下标)`，
/// 按下标顺序排列。
///
/// 文件数达到 [`PARALLEL_MIN`] 时分成几段，交给后台线程并行计算。
pub(super) fn score_all(
    files: &Arc<Files>,
    query: &Query,
    candidates: Option<&[u32]>,
) -> Vec<(u32, u32)> {
    let count = candidates.map_or(files.len(), <[u32]>::len);
    let run = |files: &Files, query: &Query, candidates: Option<&[u32]>, from: usize, to: usize| {
        let mut scratch = Scratch::default();
        let mut out = Vec::new();
        for k in from..to {
            let i = candidates.map_or(k as u32, |c| c[k]);
            if let Some(file) = files.get(i as usize)
                && let Some(s) = query.score(file, &mut scratch)
            {
                out.push((s, i));
            }
        }
        out
    };

    let threads = thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_THREADS);
    if count < PARALLEL_MIN || threads < 2 {
        return run(files, query, candidates, 0, count);
    }

    // 后台线程拿不到这里借用的数据：文件表原本就是共享的（`Arc`），查询和候选集则需要各复制一次。
    let chunk = count.div_ceil(threads);
    let (files, query) = (Arc::clone(files), query.clone());
    let candidates: Option<Arc<[u32]>> = candidates.map(Arc::from);
    background::split(count.div_ceil(chunk), threads, move |part| {
        let from = part * chunk;
        run(
            &files,
            &query,
            candidates.as_deref(),
            from,
            (from + chunk).min(count),
        )
    })
    .into_iter()
    .flatten()
    .collect()
}

/// 普通查询按子序列打分，带星号的文件查询从文件名向上逐段匹配。
#[derive(Debug, Clone)]
pub(super) enum Query {
    Fuzzy(Vec<char>),
    Glob { rooted: bool, parts: Vec<Segment> },
}

impl Query {
    /// 空白可以分隔模糊查询的各部分，Windows 路径的反斜杠统一为 `/`。
    pub(super) fn fuzzy(text: &str) -> Self {
        Self::Fuzzy(
            text.chars()
                .filter(|c| !c.is_whitespace())
                .take(MAX_QUERY_CHARS)
                .map(|c| if c == '\\' { '/' } else { fold(c) })
                .collect(),
        )
    }

    /// 文件名模式保留空格和完整后缀，截断可能改变匹配的文件类型。
    pub(super) fn file(text: &str) -> Self {
        if !text.contains('*') {
            return Self::fuzzy(text);
        }
        let mut path = text.trim().split(['/', '\\']).peekable();
        let rooted = path.next_if_eq(&".").is_some();
        let parts = path.map(Segment::new).collect();
        Self::Glob { rooted, parts }
    }

    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Self::Fuzzy(needle) if needle.is_empty())
    }

    pub(super) fn score(&self, file: IndexedFile<'_>, scratch: &mut Scratch) -> Option<u32> {
        align(self, file, scratch, None)
    }

    /// 面板只为可见的几行记录命中位置，沿用筛选时的对齐方式。
    pub(super) fn matched(&self, file: IndexedFile<'_>) -> Option<Vec<usize>> {
        let mut positions = Vec::new();
        align(self, file, &mut Scratch::default(), Some(&mut positions))?;
        Some(positions)
    }
}

/// 把一个字符转成小写，保证一对一。
///
/// `str::to_lowercase` 会把个别字符变成两个（`İ` → `i̇`），字符下标就与原路径对不上；
/// 这里只取第一个，查询和路径使用同一个函数，因此匹配结果一致。
fn fold(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

/// 打分时复用的缓冲，整次搜索只分配一次。
#[derive(Default)]
pub(super) struct Scratch {
    /// 路径逐字符转小写后的字符序列。
    lower: Vec<char>,
    /// 路径的原始字符序列，用于判断由小写到大写的词首。
    original: Vec<char>,
    /// 查询每个字符命中的位置（字符下标）。
    positions: Vec<usize>,
}

/// 是否 `needle` 是 `path` 的子序列（大小写不敏感）。
///
/// 不分配内存；大项目里绝大多数路径在这一步就被淘汰。
fn is_subsequence(needle: &[char], path: &str) -> bool {
    // 查询和路径都是 ASCII（常见情形）时按字节比较，省去 UTF-8 解码和 Unicode 折叠。
    // 路径含非 ASCII 字符时不能这样：有些字符折叠后是 ASCII（`İ` → `i`、`K`（开尔文）→ `k`），
    // 按字节比较会漏掉。
    if path.is_ascii() && needle.iter().all(char::is_ascii) {
        let mut rest = needle.iter().map(|&c| c as u8);
        let mut want = rest.next();

        for &b in path.as_bytes() {
            match want {
                Some(w) if b.to_ascii_lowercase() == w => want = rest.next(),
                Some(_) => {}
                None => return true,
            }
        }

        return want.is_none();
    }

    let mut rest = needle.iter().peekable();

    for c in path.chars() {
        match rest.peek() {
            Some(&&want) if fold(c) == want => {
                rest.next();
            }
            Some(_) => {}
            None => return true,
        }
    }

    rest.peek().is_none()
}

/// 路径的一段。`*` 分隔的文字只在解析查询时拆分，匹配时首尾固定，中间各段依次查找。
#[derive(Debug, Clone)]
pub(super) struct Segment {
    pieces: Vec<Vec<char>>,
}

impl Segment {
    fn new(text: &str) -> Self {
        let pieces = text
            .split('*')
            .map(|s| s.chars().map(fold).collect())
            .collect();
        Self { pieces }
    }

    fn matches(
        &self,
        name: &str,
        lower: &mut Vec<char>,
        mut keep: Option<&mut Vec<usize>>,
        start: usize,
    ) -> Option<()> {
        let (prefix, rest) = self.pieces.split_first()?;
        let mut chars = name.chars().map(fold);
        if !prefix.iter().all(|&c| chars.next() == Some(c)) {
            return None;
        }
        if let Some(positions) = &mut keep {
            positions.extend(start..start + prefix.len());
        }
        let Some((suffix, middle)) = rest.split_last() else {
            return chars.next().is_none().then_some(());
        };
        if !suffix.iter().rev().all(|&c| chars.next_back() == Some(c)) {
            return None;
        }
        // `*.go` 等只需检查首尾，不必展开整个文件名。
        if !middle.is_empty() {
            lower.clear();
            lower.extend(chars);
            let mut at = 0;
            for piece in middle.iter().filter(|p| !p.is_empty()) {
                at += lower[at..].windows(piece.len()).position(|w| w == piece)?;
                if let Some(positions) = &mut keep {
                    let pos = start + prefix.len() + at;
                    positions.extend(pos..pos + piece.len());
                }
                at += piece.len();
            }
        }
        if let Some(positions) = keep {
            let end = start + name.chars().count();
            positions.extend(end - suffix.len()..end);
        }
        Some(())
    }
}

/// 未指定的上级目录不限，`./` 开头的模式从工作区根目录匹配。
fn glob(
    parts: &[Segment],
    rooted: bool,
    file: IndexedFile<'_>,
    lower: &mut Vec<char>,
    mut keep: Option<&mut Vec<usize>>,
) -> Option<()> {
    let path = if rooted {
        file.path
    } else if parts.len() == 1 {
        file.name
    } else {
        file.path
            .rmatch_indices('/')
            .nth(parts.len() - 1)
            .map_or(file.path, |(at, _)| &file.path[at + 1..])
    };
    let mut start = keep.as_ref().map_or(0, |_| {
        file.path[..file.path.len() - path.len()].chars().count()
    });
    let mut names = path.split('/');
    for part in parts {
        let name = names.next()?;
        part.matches(name, lower, keep.as_deref_mut(), start)?;
        if keep.is_some() {
            start += name.chars().count() + 1;
        }
    }
    names.next().is_none().then_some(())
}

/// 给一条路径打分；不匹配时返回 `None`。
///
/// 命中的字符挨在一起、在词首或文件名里都加分。记录位置时保留分数最高的对齐方式。
fn align(
    query: &Query,
    file: IndexedFile<'_>,
    scratch: &mut Scratch,
    mut keep: Option<&mut Vec<usize>>,
) -> Option<u32> {
    let needle = match query {
        Query::Fuzzy(needle) => needle.as_slice(),
        Query::Glob { rooted, parts } => {
            // 通配符只筛选文件，同分时沿用快速打开或最近打开的排序。
            glob(parts, *rooted, file, &mut scratch.lower, keep)?;
            return Some(0);
        }
    };

    // 先做不分配内存的子序列检查，通过的路径才展开成字符表细算。
    if !is_subsequence(needle, file.path) {
        return None;
    }

    let Scratch {
        lower,
        original,
        positions,
    } = scratch;
    original.clear();
    original.extend(file.path.chars());
    lower.clear();
    lower.extend(original.iter().map(|&c| fold(c)));
    positions.clear();

    let haystack = &lower[..];
    let name_start = haystack.len() - file.name.chars().count();

    // 先从前往后找出每个字符第一次出现的位置。
    let mut hay = 0;
    for &c in needle {
        let found = haystack[hay..].iter().position(|&h| h == c)?;
        hay += found;
        positions.push(hay);
        hay += 1;
    }

    // 每个查询字符的命中位置有两种对齐方式，各算一遍分取较高者：往回收（`src/lib.rs` 中找
    // `src` 时命中开头连续的三个字符）与从路径末尾往回找（`button/button.ts` 中找 `button`
    // 时命中文件名内部）。只用其中一种时另一种情形会选错；往回找时每个字符一定找得到。
    let forward = hay;
    let mut best = 0;
    for limit in [forward, haystack.len()] {
        let mut limit = limit;
        for i in (0..positions.len()).rev() {
            let c = needle[i];
            let pos = haystack[..limit].iter().rposition(|&h| h == c)?;
            positions[i] = pos;
            limit = pos;
        }
        let points = rate(positions, haystack, original, name_start, needle.len());
        if let Some(keep) = keep.as_deref_mut()
            && (points > best || keep.is_empty())
        {
            keep.clone_from(positions);
        }
        best = best.max(points);
    }
    Some(best)
}

/// 计算一种对齐方式（每个查询字符命中的位置 `positions`）的分数。
///
/// 各项权重取自调参，没有单位，只表示相对大小，相对顺序由本文件的测试验证。
fn rate(
    positions: &[usize],
    haystack: &[char],
    original: &[char],
    name_start: usize,
    needle: usize,
) -> u32 {
    let mut total: u32 = 0;
    let mut run: u32 = 0;
    let whole_name = positions[0] >= name_start;

    for (i, &pos) in positions.iter().enumerate() {
        let mut points: u32 = 10;

        // 词首：路径开头、分隔符后面，或小写到大写的转换处（`fooBar` 中的 `B`）。
        let boundary = pos == 0
            || matches!(haystack[pos - 1], '/' | '_' | '-' | '.' | ' ')
            || (original[pos].is_uppercase() && original[pos - 1].is_lowercase());
        if boundary {
            points += 15;
        }

        // 连续命中的字符越多，加分越大（逐级递增），以奖励整段命中。
        if i > 0 && positions[i - 1] + 1 == pos {
            run += 1;
            points += 15 * run;
        } else {
            run = 0;
        }

        // 命中在文件名那一段。
        if pos >= name_start {
            points += 10;
        }

        // 查询整个落在文件名内：用户多半按文件名查找。
        if whole_name {
            points += 5;
        }

        total += points;
    }

    // 命中越靠前、占路径的比例越高，分数越高；路径越长，扣分越多。
    let span = positions[positions.len() - 1] - positions[0] + 1;
    let density = (needle as u32 * 20 / span.max(1) as u32).min(20);
    let start_bonus = 20u32.saturating_sub(positions[0] as u32);
    let length_penalty = (haystack.len() as u32 / 8).min(30);

    (total + density + start_bonus).saturating_sub(length_penalty)
}
