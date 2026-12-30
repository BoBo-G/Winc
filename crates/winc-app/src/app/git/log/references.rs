//! 多仓库日志的分支和标签。活动仓库沿用状态刷新，其余仓库与切换仓库共用引用缓存。

use super::*;
use winc_editor::git::Branch;

#[derive(Default)]
pub(super) struct RefTrees {
    /// 多仓库日志隐藏期间合并刷新请求，再次显示时读取最新的引用。
    pub deferred: bool,
    /// 双击期间其他仓库可能刚好加载完成，行号相同并不保证分支相同。
    pub pressed: Option<(PathBuf, String)>,
    pub pending: HashMap<PathBuf, Cancel>,
    pub errors: HashMap<PathBuf, String>,
    pub folders: HashMap<PathBuf, Folders>,
    pub search: HashMap<PathBuf, Folders>,
}

#[derive(Default)]
pub(super) struct Folders {
    pub collapsed: bool,
    pub toggled: HashSet<(bool, String)>,
}

pub(super) struct RepositoryRefs {
    branches: Vec<Branch>,
    tags: Vec<String>,
}

impl App {
    /// 改变仓库筛选、刷新或开关侧栏时丢弃不再需要的任务，保留仍在列表中的展开状态。
    pub(super) fn refresh_log_ref_trees(&mut self) {
        let roots = self
            .log_view()
            .map(|v| v.repositories.clone())
            .unwrap_or_default();
        let trees = &mut self.git.log.ref_trees;
        for (_, cancel) in trees.pending.drain() {
            cancel.cancel();
        }
        trees.errors.clear();
        trees.deferred = false;
        trees.pressed = None;
        trees.folders.retain(|root, _| roots.contains(root));
        trees.search.retain(|root, _| roots.contains(root));
        self.git.log.branch_rows.get_mut().take();
        self.update_log_ref_trees(&roots);
    }

    /// 监听到变化时仅更新筛选内的仓库。同一批顺序读取，避免同时启动大量 Git 进程。
    pub(in crate::app::git) fn update_log_ref_trees(&mut self, changed: &[PathBuf]) {
        if !self.state.log_branches.unwrap_or(true) || changed.is_empty() {
            return;
        }
        if self.log_visible_doc().is_none() {
            if !self.git.log.ref_trees.deferred
                && self.log_documents().any(|doc| {
                    doc.log.as_deref().is_some_and(|view| {
                        view.repositories.iter().any(|repo| changed.contains(repo))
                    })
                })
            {
                self.git.log.ref_trees.deferred = true;
            }
            return;
        }
        let Some(view) = self.log_view().filter(|v| !v.repositories.is_empty()) else {
            return;
        };
        let roots: Vec<_> = changed
            .iter()
            .filter(|root| {
                Some(*root) != self.git.root.as_ref() && view.repositories.contains(root)
            })
            .cloned()
            .collect();
        if roots.is_empty() {
            return;
        }
        let mut requests = Vec::new();
        for root in roots {
            let cancel = Cancel::default();
            if let Some(old) = self
                .git
                .log
                .ref_trees
                .pending
                .insert(root.clone(), cancel.clone())
            {
                old.cancel();
            }
            requests.push((root, cancel));
        }
        let sender = self.git.log.results.0.clone();
        self.spawn_git(UserEvent::GitLog, move |tool| {
            for (root, cancel) in requests {
                if cancel.is_cancelled() {
                    continue;
                }
                let result = tool.as_ref().map_err(unusable).and_then(|git| {
                    Ok(RepositoryRefs {
                        branches: git.branches(&root, &cancel)?,
                        tags: git.tags(&root, &cancel)?,
                    })
                });
                if sender
                    .send(Loaded::RepositoryRefs {
                        root,
                        cancel,
                        result,
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
    }

    /// 切换期间已经成为当前仓库的，以它自己的状态刷新为准。
    pub(super) fn log_refs_arrived(
        &mut self,
        root: PathBuf,
        result: Result<RepositoryRefs, String>,
    ) {
        let trees = &mut self.git.log.ref_trees;
        trees.pending.remove(&root);
        if self.git.root.as_ref() == Some(&root) || !self.git.repositories.contains(&root) {
            return;
        }
        match result {
            Ok(refs) => {
                let recovered = trees.errors.remove(&root).is_some();
                let previous = self.git.kept.get(&root);
                if !recovered
                    && previous.is_some_and(|kept| {
                        kept.branches.as_ref() == &refs.branches && kept.tags == refs.tags
                    })
                {
                    return;
                }
                let had_previous = previous.is_some();
                let cached = self.git.kept.entry(root.clone()).or_default();
                cached.branches = Arc::new(refs.branches);
                cached.tags = refs.tags;
                if had_previous {
                    self.reload_logs_for(&root);
                } else {
                    self.sync_log_trunks();
                }
            }
            Err(error) => {
                trees.errors.insert(root, error);
            }
        }
        self.git.log.branch_fold = None;
        self.git.log.branch_rows.get_mut().take();
        self.request_redraw();
    }

    /// 分支、标签的下标只能在所属仓库中解释。单仓库面板使用当前仓库。
    pub(crate) fn log_refs(&self, root: Option<&Path>) -> (&[Branch], &[String]) {
        if let Some(root) = root.filter(|r| Some(*r) != self.git.root.as_deref()) {
            if let Some(kept) = self.git.kept.get(root) {
                return (&kept.branches, &kept.tags);
            }
            return (&[], &[]);
        }
        (&self.git.branches, &self.git.tags)
    }
}
