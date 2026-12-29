//! Git 日志、历史和提交视图的右键菜单。

use super::*;

/// 提交菜单里哪些操作可用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitActions {
    /// 没有别的 Git 操作在运行，也没有停在合并、变基中间：会修改仓库的操作可用。
    pub enabled: bool,
    /// 这个提交是可以撤销的上一次提交。
    pub undo: bool,
    /// 有可以推送到的远程。
    pub push: bool,
    /// 提交是否在当前分支上；日志里判断不出时为 `None`，操作时再检查。
    pub on_head: Option<bool>,
    /// 列表里有它的子提交。
    pub child: bool,
    /// 它有父提交（不是第一个提交）。
    pub parent: bool,
    /// 提交视图里有可以提交的更改：可以修正、压缩到这个提交。
    pub changes: bool,
    /// 菜单在日志中弹出；否则在提交历史中弹出，没有比较、转到等依赖日志的项，
    /// 改为第一项「在日志中显示」。
    pub in_log: bool,
    /// 远程仓库有网页：可以在浏览器中打开这个提交、复制它的网页链接。
    pub web: bool,
}

/// 日志或提交历史里一个提交的右键菜单（见 [`CommitActions::in_log`]），按高频优先与语义分层组织：
/// 签出、比较与拣选；复制提交号与复制子菜单；编辑历史子菜单、重置、还原与撤销；各分支、标签的
/// 子菜单及新建；转到子菜单。
///
/// `actions` 说明哪些操作可用，`branch` 是当前分支名（分离的 `HEAD` 时为「HEAD」），写进重置子菜单
/// 的标题；`branches` 是指向这个提交的分支及其操作（见 [`crate::app::git::branch::branch_ops`]）。
/// 分支、标签不超过 [`BRANCH_SUBMENUS`]、[`TAG_SUBMENUS`] 个时各自一个子菜单，多了收进一个。
pub fn log_commit_menu(
    actions: CommitActions,
    branch: &str,
    branches: Vec<(String, Vec<MenuEntry>)>,
    tags: &[&str],
) -> Vec<MenuEntry> {
    use crate::app::git::branch::TagOp;
    use MenuCommand::*;
    use MenuEntry::{Item, Separator, Submenu};

    let enabled = actions.enabled;
    // 改写历史、推送只对当前分支上的提交；已经在当前分支上的提交不用拣选。
    let (history, foreign) = (
        actions.on_head != Some(false),
        actions.on_head != Some(true),
    );
    let mut menu = Vec::new();
    if !actions.in_log {
        menu.extend([Item(LogShowInLog, true), Separator]);
    }
    menu.push(Item(LogCheckout, enabled));
    if actions.in_log {
        menu.push(Item(LogCompareWorktree, true));
        menu.push(Item(LogCompareRevision, true));
    }
    menu.push(Item(LogCherryPick, enabled && foreign));
    menu.push(Separator);

    // 高频的「复制提交号」保留在一级，其余复制与网页链接收进「复制」子菜单。
    let mut copy_items = vec![
        Item(LogCopyShortOid, true),
        Item(LogCopyMessage, true),
        Item(LogCopyPatch, true),
    ];
    if actions.web {
        copy_items.extend([
            Separator,
            Item(LogOpenInBrowser, true),
            Item(LogCopyWebLink, true),
        ]);
    }
    menu.extend([
        Item(LogCopyOid, true),
        Submenu(t!("menu-log-copy").to_owned(), copy_items),
        Separator,
    ]);

    // 历史改写、压缩、交互式变基等低频/高危操作收进「编辑历史」子菜单。
    let edit_history = vec![
        Item(LogReword, enabled && history),
        Item(LogFixup, enabled && history && actions.changes),
        Item(LogSquashInto, enabled && history && actions.changes),
        Item(LogDropCommit, enabled && history),
        Item(LogInteractiveRebase, enabled && history),
        Separator,
        Item(LogPushUpTo, enabled && history && actions.push),
    ];
    menu.extend([
        Submenu(t!("menu-log-edit-history").to_owned(), edit_history),
        Submenu(
            t!("menu-log-reset-branch", branch = branch),
            vec![
                Item(LogResetSoft, enabled),
                Item(LogResetMixed, enabled),
                Separator,
                Item(LogResetHard, enabled),
            ],
        ),
        Item(LogRevert, enabled),
        Item(LogUndoCommit, enabled && actions.undo),
        Separator,
    ]);

    // 提交上的分支、标签：有引用时在日志中可直接打开完整引用弹窗，其余每个一个子菜单，多了收进一个子菜单。
    if actions.in_log && (!branches.is_empty() || !tags.is_empty()) {
        menu.push(Item(LogShowRefs, true));
    }
    let branch_title = |name: &str| t!("menu-log-branch", name = name);
    let group = t!("menu-log-branches");
    menu.extend(ref_submenus(branches, BRANCH_SUBMENUS, branch_title, group));
    let tags = (tags.iter().enumerate())
        .map(|(i, name)| {
            let ops = TagOp::ALL.map(|op| Item(LogTag(op, i), enabled || !op.changes_repository()));
            ((*name).to_owned(), ops.into())
        })
        .collect();
    let tag_title = |name: &str| t!("menu-log-tag", name = name);
    menu.extend(ref_submenus(
        tags,
        TAG_SUBMENUS,
        tag_title,
        t!("menu-log-tags"),
    ));
    menu.extend([
        Item(LogNewBranch, enabled),
        Item(LogNewTag, enabled),
        Item(LogNewWorktree, enabled),
    ]);
    if actions.in_log {
        menu.extend([
            Separator,
            Submenu(
                t!("menu-log-navigate").to_owned(),
                vec![
                    Item(LogGoTo, true),
                    Item(LogGoToChild, actions.child),
                    Item(LogGoToParent, actions.parent),
                ],
            ),
        ]);
    }
    menu
}

/// 提交菜单中直接列出的分支子菜单最多几个，多了收进「分支」子菜单。
pub const BRANCH_SUBMENUS: usize = 2;
/// 提交菜单中直接列出的标签子菜单最多几个，多了收进「标签」子菜单。
pub const TAG_SUBMENUS: usize = 1;

/// 把引用 `refs`（名字和操作）排成子菜单：不超过 `max` 个时每个一个以 `title(名字)` 为题的
/// 子菜单，多了放进以 `group` 为题的一个子菜单，里面每个引用一个以名字为题的子菜单。
fn ref_submenus(
    refs: Vec<(String, Vec<MenuEntry>)>,
    max: usize,
    title: impl Fn(&str) -> String,
    group: &str,
) -> Vec<MenuEntry> {
    if refs.len() <= max {
        let each = |(name, ops): (String, Vec<MenuEntry>)| MenuEntry::Submenu(title(&name), ops);
        return refs.into_iter().map(each).collect();
    }
    let each = |(name, ops)| MenuEntry::Submenu(name, ops);
    vec![MenuEntry::Submenu(
        group.to_owned(),
        refs.into_iter().map(each).collect(),
    )]
}

/// 日志详情里一个改动文件的右键菜单：显示这次的差异、打开工作区里的文件、显示文件历史，
/// 在文件树、文件管理器中显示，复制路径、相对路径和文件名。
///
/// `exists` 决定工作区的文件能否打开，`in_workspace` 表示它在打开的目录里；`reveal`
/// 表示本机文件管理器能否显示它；`compare_local` 为假（已在与工作区比较）时不重复列「与本地版本比较」。
pub fn log_file_menu(
    exists: bool,
    in_workspace: bool,
    reveal: bool,
    compare_local: bool,
    restorable: bool,
) -> Vec<MenuEntry> {
    use MenuCommand::*;
    use MenuEntry::{Item, Separator};

    let mut items = vec![Item(GitShowDiff, true)];
    if compare_local {
        items.push(Item(LogCompareWithLocal, exists));
    }
    items.push(Item(LogRestoreFile, restorable));
    items.extend([
        Item(GitOpenFile, exists),
        Item(FileHistory, true),
        Separator,
        Item(RevealInTree, exists && in_workspace),
        Item(Reveal, reveal),
        Separator,
        Item(CopyPath, true),
        Item(CopyRelativePath, in_workspace),
        Item(CopyFileName, true),
    ]);
    items
}

/// 返回「加入 .gitignore」「加入 .git/info/exclude」两个子菜单，各列出范围 `kinds`；`kinds`
/// 为空（不是未跟踪的文件或目录）时返回空。
pub fn ignore_menus(kinds: &[crate::app::git::commit::IgnoreKind]) -> Vec<MenuEntry> {
    use winc_editor::git::IgnoreFile;
    if kinds.is_empty() {
        return Vec::new();
    }
    let files = [
        (IgnoreFile::Gitignore, t!("menu-git-ignore")),
        (IgnoreFile::Exclude, t!("menu-git-exclude")),
    ];
    let submenu = |(file, title): (IgnoreFile, &str)| {
        let items = kinds
            .iter()
            .map(|&kind| MenuEntry::Item(MenuCommand::GitIgnore(file, kind), true));
        MenuEntry::Submenu(title.to_owned(), items.collect())
    };
    files.into_iter().map(submenu).collect()
}

/// 返回提交视图里一个文件的菜单项：显示差异、打开文件，回滚、储藏、加入忽略规则，在文件树中
/// 显示、在文件管理器中显示，复制路径、相对路径和文件名。
///
/// `exists`、`in_workspace` 和 `reveal` 的含义同 [`log_file_menu`]。`ignore` 是可以加入
/// 忽略规则的各种范围（见 [`ignore_menus`]）。
pub fn commit_file_menu(
    exists: bool,
    in_workspace: bool,
    reveal: bool,
    ignore: &[crate::app::git::commit::IgnoreKind],
) -> Vec<MenuEntry> {
    use MenuCommand::*;
    use MenuEntry::{Item, Separator};

    let mut changes = vec![Item(GitRollbackFile, true), Item(GitStashFiles, true)];
    changes.extend(ignore_menus(ignore));
    let mut menu = vec![
        Item(GitShowDiff, true),
        Item(GitOpenFile, exists),
        Separator,
    ];
    menu.extend(changes);
    menu.extend([
        Separator,
        Item(RevealInTree, exists && in_workspace),
        Item(Reveal, reveal),
        Separator,
        Item(CopyPath, true),
        Item(CopyRelativePath, in_workspace),
        Item(CopyFileName, true),
    ]);
    menu
}

/// 返回提交视图里选中了多个文件、右键点在其中一个上时的菜单项：打开（`any_exists`：有还在
/// 磁盘上的）、暂存、取消暂存（全部为冲突文件时不显示）、回滚、储藏、复制路径、相对路径和文件名，
/// 都作用于选中的各个文件。
pub fn commit_selection_menu(any_exists: bool, all_conflicted: bool) -> Vec<MenuEntry> {
    use MenuCommand::*;
    use MenuEntry::{Item, Separator};

    let mut menu = vec![Item(GitOpenFile, any_exists), Separator];
    if !all_conflicted {
        menu.extend([
            Item(CommitCheck(true), true),
            Item(CommitCheck(false), true),
            Separator,
        ]);
    }
    menu.extend([
        Item(GitRollbackFile, true),
        Item(GitStashFiles, true),
        Separator,
        Item(CopyPath, true),
        Item(CopyRelativePath, true),
        Item(CopyFileName, true),
    ]);
    menu
}
