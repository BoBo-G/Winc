//! 按完整文件名和扩展名查询的文件类型表。

use std::collections::BTreeMap;

/// 按完整文件名、用户指定的模式和扩展名查询的表。
///
/// 文件名和模式区分大小写，扩展名不区分大小写。扩展名之前的部分不能为空，因此
/// `.blade.php` 没有扩展名 `blade.php`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileNames<T> {
    extensions: BTreeMap<String, T>,
    /// 含多段的扩展名（如 `blade.php`），按长度从长到短排列。
    compound: Vec<(String, T)>,
    names: BTreeMap<String, T>,
    patterns: Vec<(String, T)>,
}

impl<T> Default for FileNames<T> {
    fn default() -> Self {
        Self::empty()
    }
}

impl<T> FileNames<T> {
    /// 创建一个空的查询表（可用于 `static` 初始化）。
    pub const fn empty() -> Self {
        Self {
            extensions: BTreeMap::new(),
            compound: Vec::new(),
            names: BTreeMap::new(),
            patterns: Vec::new(),
        }
    }

    /// 表中是否没有任何条目。
    pub fn is_empty(&self) -> bool {
        self.extensions.is_empty()
            && self.compound.is_empty()
            && self.names.is_empty()
            && self.patterns.is_empty()
    }

    /// 登记一个扩展名（`exact` 为假，不带点号，可含多段）或完整文件名。已有条目时保留原值并
    /// 返回否。
    pub fn insert(&mut self, name: &str, exact: bool, value: T) -> bool {
        use std::collections::btree_map::Entry;

        if !exact && name.contains('.') {
            let name = name.to_ascii_lowercase();
            if self.compound.iter().any(|(ext, _)| *ext == name) {
                return false;
            }
            let at = self
                .compound
                .partition_point(|(ext, _)| ext.len() >= name.len());
            self.compound.insert(at, (name, value));
            return true;
        }
        let (table, name) = if exact {
            (&mut self.names, name.to_owned())
        } else {
            (&mut self.extensions, name.to_ascii_lowercase())
        };
        if let Entry::Vacant(entry) = table.entry(name) {
            entry.insert(value);
            true
        } else {
            false
        }
    }

    /// 用户设置的文件名和模式先于扩展名。多个模式同时适用时，选用较长的一个。
    pub(super) fn insert_user(&mut self, key: &str, value: T) {
        if key.contains(['*', '?', '/']) {
            let index = self.patterns.partition_point(|(p, _)| p.len() >= key.len());
            self.patterns.insert(index, (key.to_owned(), value));
        } else {
            self.insert(key, key.contains('.'), value);
        }
    }

    /// 返回文件名 `file_name` 对应的值。扩展名不含大写字母时不分配内存。
    pub fn get(&self, file_name: &str) -> Option<&T> {
        self.get_path(file_name, file_name)
    }

    /// 用文件名查表，带目录的模式则与路径末尾逐段匹配。
    pub(super) fn get_path(&self, path: &str, file_name: &str) -> Option<&T> {
        if self.is_empty() {
            return None;
        }
        self.names
            .get(file_name)
            .or_else(|| {
                self.patterns
                    .iter()
                    .find(|(pattern, _)| matches_path(pattern, path, file_name))
                    .map(|(_, value)| value)
            })
            .or_else(|| self.compound_value(file_name))
            .or_else(|| self.extensions.get(super::extension(file_name)?.as_ref()))
    }

    /// 文件名以含多段的扩展名结尾，且之前的部分不为空时，返回对应的值。
    fn compound_value(&self, file_name: &str) -> Option<&T> {
        self.compound
            .iter()
            .find(|(ext, _)| super::matches_compound(file_name, ext))
            .map(|(_, value)| value)
    }

    /// 收集满足 `matches` 的文件名与扩展名模式，供项目搜索按关联语言收敛范围。
    pub(super) fn collect_globs(
        &self,
        mut matches: impl FnMut(&T) -> bool,
        out: &mut std::collections::BTreeSet<String>,
    ) {
        let safe = |s: &str| !s.contains([',', '{', '}', '[', ']', '*', '?']);
        let extensions = self
            .extensions
            .iter()
            .chain(self.compound.iter().map(|(ext, value)| (ext, value)));
        for (ext, value) in extensions {
            if safe(ext) && matches(value) {
                out.insert(format!("*.{ext}"));
            }
        }
        for (name, value) in &self.names {
            if safe(name) && matches(value) {
                out.insert(name.clone());
            }
        }
        // 搜索从工作区内部开始，路径模式可能包含上级目录。先按文件名收敛，命中后再核对路径。
        for (pattern, value) in &self.patterns {
            if matches(value) {
                let name = pattern.rsplit('/').next().unwrap_or(pattern);
                if !name.contains([',', '{', '}', '[', ']']) {
                    out.insert(name.replace('?', "*"));
                }
            }
        }
    }
}

/// 从文件名向上逐段匹配，未指定的上级目录不限。`**` 可跨越零个或多个目录。
fn matches_path(pattern: &str, path: &str, file_name: &str) -> bool {
    if !pattern.contains('/') {
        return glob_matches(pattern, file_name, false);
    }
    wildcard(
        pattern.rsplit('/').chain(["**"]),
        path.rsplit(std::path::is_separator),
        "**",
        |p, part| glob_matches(p, part, false),
    )
}

/// 名称 `name` 是否与模式 `pattern` 相符：`*` 匹配任意多个字符，`?` 匹配一个字符。
/// `ignore_case` 为真时不区分 ASCII 大小写。
pub fn glob_matches(pattern: &str, name: &str, ignore_case: bool) -> bool {
    wildcard(pattern.chars(), name.chars(), '*', |a, b| {
        a == '?' || a == b || ignore_case && a.eq_ignore_ascii_case(&b)
    })
}

/// 按字符或路径段匹配，只记录最近一次通配符的位置，避免递归和临时分配。
fn wildcard<T: Copy + Eq>(
    mut pattern: impl Iterator<Item = T> + Clone,
    mut name: impl Iterator<Item = T> + Clone,
    wildcard: T,
    same: impl Fn(T, T) -> bool,
) -> bool {
    let mut star = None;
    while let Some(c) = name.clone().next() {
        match pattern.next() {
            Some(p) if p == wildcard => {
                if pattern.clone().next().is_none() {
                    return true;
                }
                star = Some((pattern.clone(), name.clone()));
            }
            Some(p) if same(p, c) => {
                name.next();
            }
            _ => {
                // 让上次的通配符多匹配一项，从它后面的模式重新尝试。
                let Some((after, from)) = &mut star else {
                    return false;
                };
                from.next();
                pattern = after.clone();
                name = from.clone();
            }
        }
    }
    pattern.all(|c| c == wildcard)
}
