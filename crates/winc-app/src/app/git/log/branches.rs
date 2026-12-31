//! 日志左侧的分支面板。单仓库与分支选择器共用树，多仓库按来源分组并独立折叠。
//! 单击只改变日志筛选，双击和右键操作在分支所属仓库内执行。

use super::*;
pub(crate) use crate::app::git::branch::picker::BranchRow;
use crate::app::git::branch::picker::{BranchList, branch_rows, toggle_folder, without_recent};

use winc_editor::git::Branch;

/// 多仓库时同一组共享一条根路径。单仓库时不加标题，也不额外复制路径。
#[derive(Debug, Clone)]
pub(crate) enum LogBranchRow {
    Repository {
        root: Rc<PathBuf>,
        name: String,
        open: bool,
        error: Option<String>,
    },
    Item {
        root: Option<Rc<PathBuf>>,
        row: BranchRow,
    },
}

impl LogBranchRow {
    pub(crate) fn item(&self) -> Option<&BranchRow> {
        match self {
            Self::Item { row, .. } => Some(row),
            Self::Repository { .. } => None,
        }
    }

    /// 同名分支在不同仓库中独立响应悬停和长名字展开。
    pub(crate) fn name_key(&self, name: String) -> RowName {
        match self {
            Self::Item { root, .. } => RowName::Ref(root.clone(), name),
            Self::Repository { root, .. } => RowName::Repository(root.clone()),
        }
    }

    pub(crate) fn root(&self) -> Option<&Path> {
        match self {
            Self::Item { root, .. } => root.as_deref().map(PathBuf::as_path),
            Self::Repository { root, .. } => Some(root.as_path()),
        }
    }
}

pub(super) struct BranchRowsCache {
    version: u64,
    query: Vec<char>,
    roots: Vec<PathBuf>,
    rows: Rc<[LogBranchRow]>,
}

/// 日志里一个列表（分支面板、改动的文件）展开、收起一行时的一帧（与提交视图里组、目录的动画
/// 相同）。
#[derive(Debug, Clone)]
pub(crate) struct PanelFold<R = Rc<[LogBranchRow]>> {
    /// 动画期间画的各行：展开时是展开以后的，收起时是收起之前的。
    pub rows: R,
    /// 展开、收起的那一行在 `rows` 里的下标。
    pub parent: usize,
    /// 露出或收回的行数。
    pub count: usize,
    /// 是展开；`false` 是收起。
    pub expanding: bool,
    /// 这一段动画的时钟。
    pub(in crate::app) clock: crate::app::Clock,
}

impl<R> PanelFold<R> {
    /// 已露出的比例：0 是完全收起，1 是完全展开。
    pub fn reveal(&self) -> f32 {
        let eased = self.clock.progress();
        if self.expanding { eased } else { 1.0 - eased }
    }

    /// 还没露出来的高度（逻辑像素）。
    pub fn hidden(&self) -> f32 {
        (1.0 - self.reveal()) * self.count as f32 * BRANCH_ROW
    }
}

/// 选中一个提交以后过多久才去查所在分支。
///
/// 长于按住方向键时连续移动的间隔（系统默认的重复间隔不到 100 ms），连续移动时不查，停下
/// 以后很快就查。
pub(super) const BRANCHES_DELAY: Duration = Duration::from_millis(150);
/// 分支面板一行的高度（逻辑像素），与详情里文件行相同。
pub(crate) const BRANCH_ROW: f32 = LOG_FILE_ROW;

impl App {
    /// 在后台查找包含日志标签 `id` 选中的提交的分支（已经查到或正在查时不再查）；只查选中的，
    /// 不随详情预取：分支多、历史长时较慢，键盘连续移动时只查停下的那个。
    pub(super) fn fetch_log_branches(&mut self, id: DocumentId) {
        let Some(view) = self.log_document(id).and_then(|d| d.log.as_deref()) else {
            return;
        };
        let (Some(details), Some(root)) = (view.details.as_ref(), view.selected_root()) else {
            return;
        };
        let Some(commit) = view.selected.and_then(|i| view.commits.get(i)) else {
            return;
        };
        if !details.matches(commit) {
            return;
        }
        let root = root.to_owned();
        let key = details.key();
        let generation = view.generation();
        if details.branches.is_some()
            || !self
                .git
                .log
                .branches_fetching
                .insert((id, generation, key.clone()))
        {
            return;
        }
        let sender = self.git.log.results.0.clone();
        self.spawn_git(UserEvent::GitLog, move |tool| {
            let cancel = Cancel::default();
            let result = match tool {
                Ok(git) => git.containing_branches(&root, &key.oid, &cancel),
                Err(e) => Err(unusable(&e)),
            };
            let _ = sender.send(Loaded::Branches {
                doc: id,
                generation,
                key,
                result,
            });
        });
    }

    /// 选中了日志标签 `id` 里的一个提交：停下 [`BRANCHES_DELAY`] 以后再查包含它的分支（见
    /// [`App::log_tick`]）。上次没查出来的这次重新查。
    pub(super) fn schedule_log_branches(&mut self, id: DocumentId) {
        if let Some(details) = self
            .log_document_mut(id)
            .and_then(|d| d.log.as_deref_mut()?.details.as_mut())
        {
            details.branches_failed = false;
        }
        self.git.log.branches_due = Some((id, Instant::now() + BRANCHES_DELAY));
    }

    /// 分支树只在引用、查询或仓库筛选改变时重排，绘制和命中检测共用各行。
    pub(crate) fn log_branch_rows(&self) -> Rc<[LogBranchRow]> {
        let git = &self.git;
        let text = git.log.branch_filter.text();
        let query = crate::app::input::palette::needle(text);
        let roots = self
            .log_view()
            .map(|v| v.repositories.as_slice())
            .unwrap_or_default();
        let mut cache = git.log.branch_rows.borrow_mut();
        if let Some(saved) = cache.as_ref()
            && saved.version == git.refs_version
            && saved.query == query
            && saved.roots == roots
        {
            return Rc::clone(&saved.rows);
        }
        let trees = &git.log.ref_trees;
        let search = !query.is_empty();
        let items = |root: Option<&Path>, toggled: &HashSet<(bool, String)>| {
            let (branches, tags) = self.log_refs(root);
            let list = BranchList {
                branches,
                tags,
                recent: &[],
                favorites: self.favorite_branches_for(root),
                query: &query,
                text,
                toggled,
            };
            let mut rows = without_recent(branch_rows(&list));
            rows.retain(|row| !matches!(row, BranchRow::Create(_)));
            rows
        };
        let mut rows = Vec::new();
        if roots.is_empty() {
            let toggled = if search {
                &git.log.filtered_branch_folders
            } else {
                &git.branch_folders
            };
            rows.extend(
                items(None, toggled)
                    .into_iter()
                    .map(|row| LogBranchRow::Item { root: None, row }),
            );
        } else {
            let states = if search {
                &trees.search
            } else {
                &trees.folders
            };
            let default = references::Folders::default();
            for path in roots {
                let folders = states.get(path).unwrap_or(&default);
                let error = trees
                    .errors
                    .get(path)
                    .filter(|_| git.root.as_ref() != Some(path));
                let children = if error.is_some() || (folders.collapsed && !search) {
                    Vec::new()
                } else {
                    items(Some(path), &folders.toggled)
                };
                let loading = trees.pending.contains_key(path)
                    && !git.kept.contains_key(path)
                    && git.root.as_ref() != Some(path);
                if search && children.is_empty() && !loading && error.is_none() {
                    continue;
                }
                let root = Rc::new(path.clone());
                let mut name = self.log_repository_title(path);
                if loading {
                    name.push_str(" · ");
                    name.push_str(t!("git-log-loading"));
                }
                let open = !folders.collapsed;
                rows.push(LogBranchRow::Repository {
                    root: root.clone(),
                    name,
                    open,
                    error: error.cloned(),
                });
                if open {
                    rows.extend(children.into_iter().map(|row| LogBranchRow::Item {
                        root: Some(root.clone()),
                        row,
                    }));
                }
            }
        }
        let rows = Rc::from(rows);
        *cache = Some(BranchRowsCache {
            version: git.refs_version,
            query,
            roots: roots.to_vec(),
            rows: Rc::clone(&rows),
        });
        rows
    }

    pub(crate) fn log_branch(&self, row: &LogBranchRow) -> Option<&Branch> {
        let BranchRow::Branch { index, .. } = row.item()? else {
            return None;
        };
        self.log_refs(row.root()).0.get(*index)
    }

    pub(crate) fn log_branch_starred(&self, row: &LogBranchRow) -> bool {
        self.log_branch(row)
            .is_some_and(|branch| self.is_favorite_in(row.root(), branch))
    }

    pub(super) fn toggle_log_favorite(&mut self, i: usize) {
        let rows = self.log_branch_rows();
        if let Some(row) = rows.get(i)
            && let Some(branch) = self.log_branch(row)
            && let Some(root) = row.root().or(self.git.root.as_deref())
        {
            self.toggle_favorite_in(root.to_owned(), branch.remote, branch.name.clone());
        }
    }

    /// 进入分支操作前切到所属仓库，切换后按完整身份重新定位，不能跨仓库沿用行号。
    fn activate_log_branch(&mut self, i: usize, double_click: bool) -> Option<usize> {
        let rows = self.log_branch_rows();
        let row = rows.get(i)?;
        let BranchRow::Branch { index, .. } = row.item()? else {
            return None;
        };
        let Some(root) = row.root() else {
            return Some(*index);
        };
        let branch = self.log_branch(row)?;
        if double_click
            && !self
                .git
                .log
                .ref_trees
                .pressed
                .as_ref()
                .is_some_and(|(path, name)| path == root && *name == branch.full_ref())
        {
            return None;
        }
        let branch = branch.clone();
        if !self.activate_log_root(root) {
            return None;
        }
        self.git
            .branches
            .iter()
            .position(|b| b.remote == branch.remote && b.name == branch.name)
    }

    pub(in crate::app) fn checkout_log_branch_row(&mut self, i: usize) {
        if let Some(index) = self.activate_log_branch(i, true)
            && let Some(branch) = self.git.branches.get(index).filter(|b| !b.current).cloned()
        {
            self.run_branch_op(crate::app::git::branch::BranchOp::Checkout, branch);
        }
    }

    pub(in crate::app) fn log_branch_context_target(&mut self, x: f32, y: f32) -> Option<usize> {
        if !self.log_active() {
            return None;
        }
        let (LogTarget::BranchRow(i) | LogTarget::StarBranch(i)) =
            winc_layout::hit(&self.hits.log, x, y)?
        else {
            return None;
        };
        self.activate_log_branch(i, false)
    }

    /// 分支面板露出的比例：关着为 0，开着为 1，打开、关闭途中在两者之间。
    pub(crate) fn log_branches_shown(&self) -> f32 {
        let open = f32::from(u8::from(self.state.log_branches.unwrap_or(true)));
        let motion = self.git.log.branches_motion;
        motion.map_or(open, |(from, clock)| clock.between(from, open))
    }

    /// 显示或隐藏分支面板，面板从左边滑进、滑出，与侧栏开合的节奏相同；所有窗口共用，下次
    /// 启动沿用。
    pub(super) fn toggle_log_branches(&mut self) {
        let from = self.log_branches_shown();
        let shown = !self.state.log_branches.unwrap_or(true);
        self.update_state(move |state| state.log_branches = Some(shown));
        self.refresh_log_ref_trees();
        let clock = self.clock(crate::app::animation::SIDEBAR_ANIMATION);
        self.git.log.branches_motion = clock.map(|clock| (from, clock));
        if !shown && self.focus == Focus::LogBranchSearch {
            self.set_focus(self.log_focus());
        }
        self.relayout();
    }

    /// 分支、标签搜索输入框里的文字变了：分支面板回到顶部显示新的结果，不改提交列表的筛选。
    pub(in crate::app) fn log_branch_search_changed(&mut self) {
        self.git.log.filtered_branch_folders.clear();
        self.git.log.ref_trees.search.clear();
        self.git.log.branch_fold = None;
        self.git.log.branch_rows.get_mut().take();
        self.git.log.branches_scroll = 0.0;
        self.request_redraw();
    }

    /// 提交详情栏露出的比例：收起时为 0，展开时为 1，开合动画途中在两者之间。
    pub(crate) fn log_details_shown(&self) -> f32 {
        let open = f32::from(u8::from(self.state.log_details.unwrap_or(true)));
        let motion = self.git.log.details_motion;
        motion.map_or(open, |(from, clock)| clock.between(from, open))
    }

    /// 显示或隐藏提交详情栏，与分支面板采用相同的状态记忆和开合动画。
    pub(super) fn toggle_log_details(&mut self) {
        let from = self.log_details_shown();
        let shown = !self.state.log_details.unwrap_or(true);
        self.update_state(move |state| state.log_details = Some(shown));
        let clock = self.clock(crate::app::animation::SIDEBAR_ANIMATION);
        self.git.log.details_motion = clock.map(|clock| (from, clock));
        if !shown {
            self.git.log.file = None;
            self.git.log.text_sel = None;
        }
        self.relayout();
    }

    /// 分支选择器和侧栏都用完整引用名写入筛选，避免同名标签被当成分支。
    pub(in crate::app::git) fn log_reference(
        &self,
        root: Option<&Path>,
        row: &BranchRow,
    ) -> Option<String> {
        let (branches, tags) = self.log_refs(root);
        match row {
            BranchRow::Head => Some("HEAD".to_owned()),
            BranchRow::Branch { index, .. } => Some(branches.get(*index)?.full_ref()),
            BranchRow::Tag(index) => Some(format!("refs/tags/{}", tags.get(*index)?)),
            _ => None,
        }
    }

    pub(crate) fn log_row_selected(&self, line: &LogBranchRow, query: &LogQuery) -> bool {
        let Some(row) = line.item() else {
            return false;
        };
        match line.root() {
            Some(root) => query.repository_branches.iter().any(|(path, name)| {
                root == path && self.log_reference_matches(Some(root), row, name)
            }),
            None => query
                .branches
                .iter()
                .any(|name| self.log_reference_matches(None, row, name)),
        }
    }

    /// 渲染和定位时直接比较切片，不为每一行构造引用名。
    pub(in crate::app::git) fn log_reference_matches(
        &self,
        root: Option<&Path>,
        row: &BranchRow,
        name: &str,
    ) -> bool {
        let (branches, tags) = self.log_refs(root);
        match row {
            BranchRow::Head => name == "HEAD",
            BranchRow::Branch { index, .. } => branches.get(*index).is_some_and(|b| {
                let prefix = if b.remote {
                    "refs/remotes/"
                } else {
                    "refs/heads/"
                };
                name.strip_prefix(prefix) == Some(b.name.as_str())
            }),
            BranchRow::Tag(index) => tags
                .get(*index)
                .is_some_and(|tag| name.strip_prefix("refs/tags/") == Some(tag.as_str())),
            _ => false,
        }
    }

    /// 点击分支面板的第 `i` 行：分支、标签只看它的提交，已经在看它时改回全部，按住 `⌘` 点时加上或
    /// 去掉它；组、目录收起或展开（和分支选择器共用）。
    pub(super) fn press_log_branch_row(&mut self, i: usize) {
        let before = self.log_branch_rows();
        let Some(row) = before.get(i) else {
            return;
        };
        self.git.log.ref_trees.pressed = None;
        if let LogBranchRow::Repository { root, .. } = row
            && self.command_held()
        {
            self.set_log_repositories(vec![root.as_ref().clone()]);
            return;
        }
        if self.toggle_log_folder(row, None) {
            self.animate_branch_fold(i, before);
        } else if let Some(name) = row
            .item()
            .and_then(|item| self.log_reference(row.root(), item))
        {
            let multiple = self.command_held() && !self.log_line_history();
            let scoped = row.root().map(|root| (root.to_owned(), name.clone()));
            self.git.log.ref_trees.pressed = scoped.clone();
            self.change_log_query(|q| {
                q.branch_scope = BranchScope::All;
                if let Some(key) = scoped {
                    q.branches.clear();
                    choose(&mut q.repository_branches, key, multiple);
                } else {
                    q.repository_branches.clear();
                    choose(&mut q.branches, name, multiple);
                }
            });
        }
        self.request_redraw();
    }

    /// 搜索时的展开状态只对本次搜索有效；仓库和同名目录各自独立。
    fn toggle_log_folder(&mut self, line: &LogBranchRow, desired: Option<bool>) -> bool {
        let search = !self.git.log.branch_filter.text().trim().is_empty();
        let trees = &mut self.git.log.ref_trees;
        let states = if search {
            &mut trees.search
        } else {
            &mut trees.folders
        };
        match line {
            LogBranchRow::Repository { root, open, .. } => {
                if desired == Some(*open) {
                    return false;
                }
                states.entry(root.as_ref().clone()).or_default().collapsed = *open;
            }
            LogBranchRow::Item { root, row } => {
                let Some((key, open)) = row.fold_key() else {
                    return false;
                };
                if desired == Some(open) || (root.is_some() && desired == Some(false)) {
                    return false;
                }
                let folders = if let Some(root) = root {
                    &mut states.entry(root.as_ref().clone()).or_default().toggled
                } else if search {
                    &mut self.git.log.filtered_branch_folders
                } else {
                    self.git.refs_version += 1;
                    &mut self.git.branch_folders
                };
                toggle_folder(folders, key);
            }
        }
        self.git.log.branch_rows.get_mut().take();
        true
    }

    /// 逐层展开；多仓库折叠到仓库标题，再打开时保留各仓库内部的展开状态。
    pub(super) fn fold_all_log_branches(&mut self, open: bool) {
        let before = self.log_branch_rows();
        for _ in 0..8 {
            let rows = self.log_branch_rows();
            let mut changed = false;
            for line in rows.iter() {
                changed |= self.toggle_log_folder(line, Some(open));
            }
            if !changed {
                break;
            }
        }
        if before.len() != self.log_branch_rows().len() {
            self.animate_branch_fold(0, before);
            self.request_redraw();
        }
    }

    /// 按折叠前后的行数变化启动分支面板的展开/收起过渡动画。
    fn animate_branch_fold(&mut self, parent: usize, before: Rc<[LogBranchRow]>) {
        let after = self.log_branch_rows();
        let expanding = after.len() > before.len();
        let count = after.len().abs_diff(before.len());
        // 连续切换同一组时从当前展开程度反向播放，避免子行先跳到终点。
        if let Some(fold) = &mut self.git.log.branch_fold
            && fold.parent == parent
            && fold.count == count
            && fold.expanding != expanding
        {
            fold.expanding = expanding;
            fold.clock = fold.clock.reversed();
            return;
        }
        let rows = if expanding { after } else { before };
        self.git.log.branch_fold = (count > 0)
            .then(|| self.clock(crate::app::animation::TREE_ANIMATION))
            .flatten()
            .map(|clock| PanelFold {
                rows,
                parent,
                count,
                expanding,
                clock,
            });
    }
}

/// 普通点击只选一个，再点取消；按住修饰键时保留其他选择。
fn choose<T: Clone + PartialEq>(values: &mut Vec<T>, key: T, multiple: bool) {
    if multiple {
        select::toggle_value(values, &key);
    } else if values.as_slice() == std::slice::from_ref(&key) {
        values.clear();
    } else {
        *values = vec![key];
    }
}

/// 返回分支搜索 `query` 在名字的一部分 `part`（目录名、分支或标签名）中匹配的字符下标。
///
/// 查询带 `/` 时各段分别匹配：分支名按 `/` 分成目录和名称显示，`feature/lo` 在目录 `feature`
/// 和分支 `login` 上各标出一段。
pub(crate) fn name_matches(query: &str, part: &str) -> Vec<usize> {
    use crate::app::input::palette::{matched, needle};
    (query.split('/'))
        .map(|segment| matched(&needle(segment), part))
        .find(|found| !found.is_empty())
        .unwrap_or_default()
}
