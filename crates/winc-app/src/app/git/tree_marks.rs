//! 文件树中其他仓库的状态标记：打开的目录里有多个仓库时，每个仓库的文件夹和其中有变化的文件
//! 都显示各自的状态，而不只是当前仓库的。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

use winc_editor::git::Change;

use super::GitState;
use super::location_picker::PlaceState;

/// 仓库根目录的摘要和该仓库内的忽略路径。干净的仓库也保留分支和上游差异。
struct RepositoryMarks {
    state: PlaceState,
    ignored: HashSet<PathBuf>,
}

/// 当前仓库以外各仓库的文件树状态与忽略路径，由 [`GitState::summaries`] 换算。
///
/// 绘制文件树时按行查询，换算一次后按状态的版本缓存；每次状态版本或当前仓库变化时整体替换，
/// 不累积过期条目。
#[derive(Default)]
pub(super) struct OtherMarks {
    /// 各仓库状态的版本、当前仓库、界面文字的版本（游离提交的说明随语言变化）。
    built_for: RefCell<Option<(u64, Option<PathBuf>, winc_i18n::Revision)>>,
    marks: RefCell<HashMap<PathBuf, Change>>,
    repositories: RefCell<HashMap<PathBuf, RepositoryMarks>>,
}

impl OtherMarks {
    /// 清空缓存并释放已分配的条目（切换工作区或关闭 Git 模块时调用）。
    pub(super) fn clear(&self) {
        *self.built_for.borrow_mut() = None;
        self.marks.borrow_mut().clear();
        self.repositories.borrow_mut().clear();
    }
}

impl GitState {
    /// 文件树中仓库根目录的摘要。当前仓库用最新状态，其他仓库与文件标记共用一次缓存读取。
    pub(crate) fn tree_repository(&self, path: &Path) -> Option<PlaceState> {
        if self.root.as_deref()? == path {
            return self.status.as_ref().map(PlaceState::of);
        }
        self.ensure_other_marks();
        self.other_marks
            .repositories
            .borrow()
            .get(path)
            .map(|repo| repo.state.clone())
    }

    /// 返回文件树中 `path` 显示的状态：当前仓库的，没有时取其他仓库最近一次读到的。
    ///
    /// 当前仓库的文件夹本身（打开的目录里有多个仓库时它也是树中的一行）取其中最显眼的状态，
    /// 与其他仓库的文件夹一致。
    pub fn change_of(&self, path: &Path) -> Option<Change> {
        let own = || {
            let top = || self.decorations.values().max().copied();
            (self.root.as_deref() == Some(path)).then(top).flatten()
        };
        (self.decorations.get(path).copied())
            .or_else(own)
            .or_else(|| self.other_change_of(path))
    }

    /// `path` 是否被所属的 Git 仓库忽略。
    ///
    /// 先定位包含 `path` 的最深层已知仓库（作为仓库边界，防止父仓 `.gitignore` 穿透到独立的
    /// 嵌套子仓）；仓库根目录本身不算被忽略，其余路径只按所属仓库自己的忽略列表判断。
    pub fn is_ignored(&self, path: &Path) -> bool {
        let owner = self
            .root
            .as_deref()
            .into_iter()
            .chain(self.repositories.iter().map(PathBuf::as_path))
            .filter(|repo| path.starts_with(repo))
            .max_by_key(|repo| repo.as_os_str().len());
        let Some(owner) = owner else {
            return false;
        };
        if path == owner {
            return false;
        }
        if Some(owner) == self.root.as_deref() {
            if self.ignored_paths.is_empty() {
                return false;
            }
            return path
                .ancestors()
                .take_while(|p| *p != owner)
                .any(|p| self.ignored_paths.contains(p));
        }
        self.ensure_other_marks();
        let repositories = self.other_marks.repositories.borrow();
        let Some(repo) = repositories.get(owner).filter(|r| !r.ignored.is_empty()) else {
            return false;
        };
        path.ancestors()
            .take_while(|p| *p != owner)
            .any(|p| repo.ignored.contains(p))
    }

    /// 确保 `other_marks` 缓存与仓库状态和界面语言同步。
    fn ensure_other_marks(&self) {
        if self.root.is_none() {
            return;
        }
        let version = self.summaries_version();
        let language = winc_i18n::revision();
        let cache = &self.other_marks;
        let fresh = (cache.built_for.borrow().as_ref()).is_some_and(|(built, root, locale)| {
            *built == version && *root == self.root && *locale == language
        });
        if !fresh {
            let (marks, repositories) = self.build_other_marks();
            *cache.marks.borrow_mut() = marks;
            *cache.repositories.borrow_mut() = repositories;
            *cache.built_for.borrow_mut() = Some((version, self.root.clone(), language));
        }
    }

    /// 返回 `path` 在当前仓库以外的仓库中的状态。
    fn other_change_of(&self, path: &Path) -> Option<Change> {
        self.root.as_ref()?;
        self.ensure_other_marks();
        self.other_marks.marks.borrow().get(path).copied()
    }

    /// 返回列出的仓库中除当前仓库 `root` 以外、包含 `paths` 中某个未被忽略的路径的仓库。
    pub(super) fn other_repositories_of(&self, paths: &[PathBuf], root: &Path) -> Vec<PathBuf> {
        (self.repositories.iter())
            .filter(|repo| {
                let changed = |path: &PathBuf| path.starts_with(repo) && !self.is_ignored(path);
                *repo != root && paths.iter().any(changed)
            })
            .cloned()
            .collect()
    }

    /// 一次加锁换算出其他各仓库的文件树标记、仓库摘要与忽略路径集合。
    fn build_other_marks(&self) -> (HashMap<PathBuf, Change>, HashMap<PathBuf, RepositoryMarks>) {
        let summaries = self
            .summaries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut merged: HashMap<PathBuf, Change> = HashMap::new();
        let mut repositories = HashMap::new();
        let others = summaries
            .iter()
            .filter(|(root, _)| Some(*root) != self.root.as_ref());
        for (root, status) in others {
            let marks = status.decorations(root);
            if let Some(&top) = marks.values().max() {
                let slot = merged.entry(root.clone()).or_insert(top);
                *slot = (*slot).max(top);
            }
            for (path, change) in marks {
                let slot = merged.entry(path).or_insert(change);
                *slot = (*slot).max(change);
            }
            let repo = RepositoryMarks {
                state: PlaceState::of(status),
                ignored: status.ignored.iter().cloned().collect(),
            };
            repositories.insert(root.clone(), repo);
        }
        (merged, repositories)
    }
}
