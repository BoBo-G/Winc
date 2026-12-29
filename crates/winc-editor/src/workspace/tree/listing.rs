//! 读取、筛选和排序单个目录的直接子项。

use super::*;

/// 目录里的一项，由 [`list_dir`] 读出。
#[derive(Debug, Clone)]
pub struct DirEntry {
    /// 绝对路径。
    pub path: PathBuf,
    /// 文件名（不含路径）。
    pub name: String,
    /// 这一项的类别：目录或文件。
    pub kind: EntryKind,
    /// 是否为符号链接；类别按它指向的对象给出。
    pub symlink: bool,
    /// 修改时间；读取时不要求详情（见 [`Listing::details`]）或文件系统无法提供时为 `None`。
    pub modified: Option<winc_backend::fs::Stamp>,
    /// 文件的大小（字节）；目录、读取时不要求详情或读不到时为 `None`。
    pub size: Option<u64>,
}

/// 读目录的方式：排序方式，以及是否读出各项的修改时间和大小。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Listing {
    /// 排序方式。
    pub order: TreeSortOrder,
    /// 是否读出各项的修改时间和大小：文件树显示其中一项时为真。
    pub details: bool,
}

impl Listing {
    /// 是否查询各项的元数据：显示详情或按修改时间排序时要用。
    pub fn metadata(self) -> bool {
        self.details || self.order == TreeSortOrder::Modified
    }

    /// 在界面线程上先列出时用的方式：只按名称排列、不查询元数据，元数据由后台补齐。
    pub(super) fn quick(self) -> Self {
        match self.metadata() {
            true => Self::default(),
            false => self,
        }
    }
}

/// 按 `order` 对同一目录中的各项排序：目录始终在前。
///
/// - [`TreeSortOrder::Name`]：同类按名称自然排序（[`natural_cmp`]）。
/// - [`TreeSortOrder::Modified`]：同类按修改时间倒序（最近修改的在前），缺少修改时间的排在后面，
///   时间相同时按名称自然排序。
/// - [`TreeSortOrder::Type`]：目录按名称自然排序，文件按扩展名（不区分大小写）分组，没有扩展名的
///   一组排在最前，同组按名称自然排序。
pub fn sort_entries(entries: &mut [DirEntry], order: TreeSortOrder) {
    entries.sort_by(|a, b| {
        (a.kind != EntryKind::Dir)
            .cmp(&(b.kind != EntryKind::Dir))
            .then_with(|| match order {
                TreeSortOrder::Name => natural_cmp(&a.name, &b.name),
                TreeSortOrder::Modified => b
                    .modified
                    .cmp(&a.modified)
                    .then_with(|| natural_cmp(&a.name, &b.name)),
                TreeSortOrder::Type if a.kind == EntryKind::Dir => natural_cmp(&a.name, &b.name),
                TreeSortOrder::Type => extension_cmp(extension(&a.name), extension(&b.name))
                    .then_with(|| natural_cmp(&a.name, &b.name)),
            })
    });
}

/// 返回文件名 `name` 的扩展名：最后一个 `.` 之后的部分。没有 `.`，或以 `.` 开头且没有其他
/// `.` 的名字（如 `.gitignore`）没有扩展名，返回空串。
fn extension(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext,
        _ => "",
    }
}

/// 比较两个扩展名：按自然顺序（空扩展名排在最前），只有大小写不同时视为相同，由文件名决定顺序。
fn extension_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    if a.chars()
        .flat_map(char::to_lowercase)
        .eq(b.chars().flat_map(char::to_lowercase))
    {
        std::cmp::Ordering::Equal
    } else {
        natural_cmp(a, b)
    }
}

/// 读取目录的直接子项：跳过排除的条目（[`winc_search::rules_for`]），目录在前，同类按名字
/// 自然排序（见
/// [`natural_cmp`]）。
///
/// # Errors
///
/// 目录不存在或没有读权限时返回对应的 `std::io::Error`。
pub fn list_dir(dir: &Path) -> io::Result<Vec<DirEntry>> {
    list_dir_with(dir, Listing::default())
}

/// 按 `listing` 读取目录的直接子项：跳过排除的条目，目录始终在前。
///
/// 符号链接指向的是否为目录，以及要用元数据时（[`Listing::metadata`]）各项的修改时间和文件的
/// 大小一次批量查询，远端的目录只需一次往返。读不到元数据的项仍保留，按修改时间排序时排在有
/// 修改时间的同类项之后。
///
/// # Errors
///
/// 目录不存在或没有读权限时返回对应的 `std::io::Error`。
pub fn list_dir_with(dir: &Path, listing: Listing) -> io::Result<Vec<DirEntry>> {
    let (_, rules) = winc_search::rules_for(dir);
    let mut children: Vec<DirEntry> = winc_backend::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            // 远端的名字在虚拟路径中经过转义（见 `winc_backend::join`）：显示、排序和排除规则都按
            // 远端的写法。
            let name = (crate::file_name(&path)).map_or_else(
                || entry.name.to_string_lossy().into_owned(),
                Cow::into_owned,
            );
            let kind = match entry.kind.is_dir() {
                true => EntryKind::Dir,
                false => EntryKind::File,
            };
            // 符号链接指向的是否为目录在下面查询，之后再按规则排除。
            let symlink = entry.kind.is_symlink();
            if !symlink && rules.excludes_child(dir, &name, kind == EntryKind::Dir) {
                return None;
            }
            Some(DirEntry {
                path,
                name,
                kind,
                symlink,
                modified: None,
                size: None,
            })
        })
        .collect();

    // 不要元数据时只查询符号链接。
    let queried = |entry: &DirEntry| entry.symlink || listing.metadata();
    let paths: Vec<&Path> = (children.iter())
        .filter(|entry| queried(entry))
        .map(|entry| entry.path.as_path())
        .collect();
    let mut metadata = winc_backend::fs::metadata_many(&paths).into_iter();
    children.retain_mut(|entry| {
        if !queried(entry) {
            return true;
        }
        let meta = metadata.next().and_then(Result::ok);
        if entry.symlink {
            let is_dir = meta.as_ref().is_some_and(|meta| meta.is_dir());
            if rules.excludes_child(dir, &entry.name, is_dir) {
                return false;
            }
            if is_dir {
                entry.kind = EntryKind::Dir;
            }
        }
        if let Some(meta) = meta.filter(|_| listing.metadata()) {
            entry.modified = meta.modified;
            entry.size = (entry.kind == EntryKind::File).then_some(meta.len);
        }
        true
    });

    sort_entries(&mut children, listing.order);
    Ok(children)
}
