//! 从仓库标记读取中断的操作和冲突双方，处理继续、跳过和放弃操作的命令。

use super::*;

/// 停下来等用户处理冲突的操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operation {
    /// `git merge`（还有 `pull` 时的合并）。
    Merge,
    /// `git rebase`。
    Rebase,
    /// `git cherry-pick`。
    CherryPick,
    /// `git revert`。
    Revert,
}

impl Operation {
    /// 命令的名字，例如「合并」「变基」。
    pub fn label(self) -> &'static str {
        match self {
            Operation::Merge => winc_i18n::t!("git-operation-merge"),
            Operation::Rebase => winc_i18n::t!("git-operation-rebase"),
            Operation::CherryPick => winc_i18n::t!("git-operation-cherry-pick"),
            Operation::Revert => winc_i18n::t!("git-operation-revert"),
        }
    }

    fn command(self) -> &'static str {
        match self {
            Operation::Merge => "merge",
            Operation::Rebase => "rebase",
            Operation::CherryPick => "cherry-pick",
            Operation::Revert => "revert",
        }
    }

    /// 仓库目录 `git_dir` 里的标记文件记录的、这次操作停在的提交，变基不读取。
    fn stopped_at(self, git_dir: &Path) -> Option<String> {
        let name = match self {
            Operation::Merge => "MERGE_HEAD",
            Operation::CherryPick => "CHERRY_PICK_HEAD",
            Operation::Revert => "REVERT_HEAD",
            Operation::Rebase => return None,
        };
        winc_backend::fs::read_to_string(git_dir.join(name)).ok()
    }

    /// 仓库目录 `git_dir` 里 `git` 为这次操作准备的提交信息（见 [`Status::message`]），变基不读取。
    fn message(self, git_dir: &Path) -> Option<String> {
        if self == Operation::Rebase {
            return None;
        }
        let text = winc_backend::fs::read_to_string(git_dir.join("MERGE_MSG")).ok()?;
        // 其他操作的说明行也在正文之前或中间，拣选的只在末尾，正文中 `#` 开头的行保留。
        if self == Operation::CherryPick {
            return Some(without_conflict_list(&text).trim().to_owned());
        }
        let kept: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
        Some(kept.join("\n").trim().to_owned())
    }

    /// 从仓库目录 `git_dir` 里的标记文件看出正在进行的操作。
    pub(super) fn detect(git_dir: &Path) -> Option<Operation> {
        // 各标记的文件信息一次取回：远端的仓库只需一次往返。先列出的优先。
        let markers = [
            ("rebase-merge", true, Operation::Rebase),
            ("rebase-apply", true, Operation::Rebase),
            ("MERGE_HEAD", false, Operation::Merge),
            ("CHERRY_PICK_HEAD", false, Operation::CherryPick),
            ("REVERT_HEAD", false, Operation::Revert),
        ];
        // 拣选、还原多个提交时，停着的提交由 `git commit` 完成后只剩记录其余提交的待办列表。
        let names = markers.iter().map(|(name, _, _)| *name);
        let paths: Vec<_> = (names.chain(["sequencer/todo"]))
            .map(|name| git_dir.join(name))
            .collect();
        let found = winc_backend::fs::metadata_many(&paths);
        let marked =
            (markers.into_iter().zip(&found)).find_map(|((_, dir, operation), metadata)| {
                let metadata = metadata.as_ref().ok()?;
                let present = if dir {
                    metadata.is_dir()
                } else {
                    metadata.is_file()
                };
                present.then_some(operation)
            });
        if marked.is_some() || found.last()?.is_err() {
            return marked;
        }
        let todo = winc_backend::fs::read(paths.last()?).ok()?;
        match todo.split(|&b| b == b' ').next()? {
            b"pick" => Some(Operation::CherryPick),
            b"revert" => Some(Operation::Revert),
            _ => None,
        }
    }
}

/// 返回仓库目录 `git_dir` 中进行中的变基的进度：（正在处理第几个提交，共几个）。
///
/// 两种变基方式各用一个目录记录，文件名不同：`rebase-merge` 中是 `msgnum` 和 `end`，
/// `rebase-apply` 中是 `next` 和 `last`。
fn rebase_progress(git_dir: &Path) -> Option<(u32, u32)> {
    let number = |path: PathBuf| -> Option<u32> {
        let text = winc_backend::fs::read_to_string(path).ok()?;
        text.trim().parse().ok()
    };
    let layouts = [
        ("rebase-merge", "msgnum", "end"),
        ("rebase-apply", "next", "last"),
    ];
    layouts.into_iter().find_map(|(dir, at, total)| {
        let dir = git_dir.join(dir);
        Some((number(dir.join(at))?, number(dir.join(total))?))
    })
}

/// 返回进行中的变基正在重放的原分支名及短提交号（如 `feature · a1b2c3d`）。
fn rebase_head(git_dir: &Path) -> Option<String> {
    let clean = |rel: &str| {
        let text = winc_backend::fs::read_to_string(git_dir.join(rel)).ok()?;
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };
    let branch = ["rebase-merge/head-name", "rebase-apply/head-name"]
        .into_iter()
        .find_map(clean)
        .and_then(|raw| {
            (raw != "detached HEAD")
                .then(|| raw.strip_prefix("refs/heads/").unwrap_or(&raw).to_owned())
        });
    let commit = [
        "REBASE_HEAD",
        "rebase-merge/stopped-sha",
        "rebase-apply/original-commit",
    ]
    .into_iter()
    .find_map(clean)
    .and_then(|oid| short_hash(&oid).map(str::to_owned));
    match (branch, commit) {
        (Some(branch), Some(commit)) => Some(format!("{branch} · {commit}")),
        (Some(branch), None) => Some(branch),
        (None, Some(commit)) => Some(commit),
        (None, None) => None,
    }
}

fn short_hash(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    is_commit_hash(trimmed).then(|| &trimmed[..trimmed.len().min(7)])
}

fn merge_target_from_message(message: &str) -> Option<String> {
    let line = message.lines().next()?.trim();
    let rest = line.strip_prefix("Merge ")?;
    let (_, after_quote) = rest.split_once('\'')?;
    let (target, _) = after_quote.split_once('\'')?;
    (!target.is_empty()).then(|| target.to_owned())
}

impl Status {
    /// 根据已识别的操作补齐变基进度、停下的提交和提交信息。
    pub(super) fn read_operation(&mut self, remote: bool) {
        let Some((dir, operation)) = self.git_dir.as_deref().zip(self.operation) else {
            return;
        };
        if operation == Operation::Rebase {
            (self.progress, self.rebase_head) =
                crate::background::both(remote, || rebase_progress(dir), || rebase_head(dir));
        }
        let stopped_at = || operation.stopped_at(dir);
        (self.stopped_at, self.message) =
            crate::background::both(remote, stopped_at, || operation.message(dir));
    }

    /// 冲突两侧（「当前」与「传入」）对应的分支名或短提交号；无法确定时相应一侧为 `None`。
    ///
    /// 变基期间 `HEAD`（「当前」）是变基的目标基底，「传入」是正在重放的原分支提交。
    pub fn conflict_targets(&self) -> [Option<String>; 2] {
        let head_label = || match &self.head {
            Some(Head::Branch(name)) if !name.is_empty() => Some(name.clone()),
            Some(Head::Detached(short)) if !short.is_empty() => Some(format!("HEAD · {short}")),
            _ => self
                .oid
                .as_deref()
                .and_then(short_hash)
                .map(|s| format!("HEAD · {s}")),
        };
        let stopped = || {
            self.stopped_at
                .as_deref()
                .and_then(short_hash)
                .map(str::to_owned)
        };
        match self.operation {
            Some(Operation::Rebase) => {
                let ours = self
                    .oid
                    .as_deref()
                    .and_then(short_hash)
                    .map(|s| format!("HEAD · {s}"))
                    .or_else(|| Some("HEAD".to_owned()));
                [ours, self.rebase_head.clone()]
            }
            Some(Operation::Merge) => {
                let theirs = self
                    .message
                    .as_deref()
                    .and_then(merge_target_from_message)
                    .or_else(stopped);
                [head_label(), theirs]
            }
            Some(Operation::CherryPick | Operation::Revert) => [head_label(), stopped()],
            None => [head_label(), None],
        }
    }
}

impl Git {
    /// 处理完冲突以后继续 `operation`（例如 `git rebase --continue`）。
    ///
    /// 合并的继续由提交视图提交完成，不经过该函数。
    ///
    /// # Errors
    ///
    /// 还有未解决的冲突、hooks 拒绝时返回 `git` 给出的原因。
    pub fn continue_operation(&self, root: &Path, operation: Operation) -> Result<String, String> {
        self.operate(root, &[operation.command(), "--continue"])
    }

    /// 跳过 `operation` 正在处理的提交，继续处理其后的提交（例如 `git rebase --skip`）。
    ///
    /// 该提交的更改和已经解决的冲突被丢弃。合并没有可以跳过的提交。
    ///
    /// # Errors
    ///
    /// `git` 报错时返回它的说明。
    pub fn skip_operation(&self, root: &Path, operation: Operation) -> Result<String, String> {
        if operation == Operation::Rebase && self.require_trust(root).is_ok() {
            self.drop_reword(root)?;
        }
        self.operate(root, &[operation.command(), "--skip"])
    }

    /// 放弃 `operation`，回到开始之前的状态（例如 `git merge --abort`）。
    ///
    /// # Errors
    ///
    /// `git` 报错时返回它的说明。
    pub fn abort_operation(&self, root: &Path, operation: Operation) -> Result<String, String> {
        self.operate(root, &[operation.command(), "--abort"])
    }
}
