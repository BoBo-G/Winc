//! 预览与 LaTeX 插件共用编译的产物：插件的编译命令已经写出过 PDF 时，预览运行同一个命令并显示
//! 那份 PDF，不在缓存目录中另外编译。

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use winc_config::plugin::CommandOutput;
use winc_editor::DocumentId;
use winc_editor::latex::Job;

use super::{LatexBuilds, Refresh};
use crate::app::App;
use crate::app::plugins::background::Destination;
use crate::app::plugins::{PluginCommand, PluginTarget};
use crate::app::terminal::TermTab;
use crate::app::terminal::run::RunEntry;

/// 插件的编译命令。
pub(in crate::app) struct Shared {
    /// 所属插件的标识。
    pub plugin: String,
    pub job: Job,
    /// 插件是否正在编译或监视这个主文件，此时预览只读取产物。
    pub busy: bool,
}

/// `command` 是否是用 `latexmk` 在后台编译并打开 PDF 的命令，可以不经用户操作运行。
fn builds_pdf(command: &PluginCommand) -> bool {
    let declared = &command.command;
    let pdf = matches!(&declared.output, CommandOutput::Open { path } if path.ends_with(".pdf"));
    pdf && declared.run.command == "latexmk"
        && !declared.shell
        && !declared.terminal
        && declared.confirm.is_none()
        && command.inputs.is_empty()
        && command.secret_settings.is_empty()
}

impl PluginCommand {
    /// 命令的目标文件在展开前确定，终端命令和后台命令不必从各自的参数还原路径。
    pub(in crate::app) fn latex_root(&self, file: Option<&Path>) -> Option<Arc<Path>> {
        let watch =
            self.command.terminal && !self.command.shell && self.command.run.command == "latexmk";
        file.filter(|_| watch || builds_pdf(self)).map(Arc::from)
    }
}

impl LatexBuilds {
    /// 从后台命令或终端的运行配置取出预览对应的插件和主文件。
    pub(in crate::app) fn plugin_run(&mut self, entry: &RunEntry) {
        if let (Some(plugin), Some(root)) = (&entry.plugin, &entry.latex_root) {
            self.plugin_ran(&plugin.plugin_id, root);
        }
    }

    /// 插件开始或结束编译，只更新同一主文件的预览。下一次绘制读取产物，不再发起编译。
    pub(in crate::app) fn plugin_ran(&mut self, plugin: &str, root: &Path) {
        for build in self.builds.values_mut() {
            if build.root.as_deref() == Some(root)
                && build.shared.as_ref().is_some_and(|(by, _)| by == plugin)
            {
                if let Some((_, cancel)) = build.running.take() {
                    cancel.cancel();
                }
                build.refresh = Some(Refresh::Output);
            }
        }
    }
}

impl App {
    /// 返回插件编译主文件 `root` 的命令，没有这样的插件时为 `None`。
    pub(in crate::app) fn latex_shared(&mut self, root: &Path) -> Option<Shared> {
        let command = (self.plugin_commands().iter())
            .find(|command| builds_pdf(command))?
            .clone();
        let target = PluginTarget::File(root);
        let (entry, background) =
            (self.prepare_plugin_run(&command, target, &BTreeMap::new(), false)).ok()?;
        let background = background?;
        let Destination::Open { base, relative } = background.destination else {
            return None;
        };
        let pdf = winc_backend::join(&base, &relative);
        let dir = entry.working_directory();
        let program = background
            .program
            .unwrap_or_else(|| command.command.run.command.clone());
        Some(Shared {
            busy: self.latex_plugin_busy(&command.plugin_id, root),
            plugin: command.plugin_id,
            job: Job {
                root: root.to_path_buf(),
                program: program.into(),
                args: entry.config.args.iter().map(OsString::from).collect(),
                env: entry.config.env,
                dir,
                synctex: pdf.with_extension("synctex.gz"),
                log: pdf.with_extension("log"),
                pdf,
            },
        })
    }

    /// 插件 `plugin` 是否正在后台或终端中编译或监视同一个主文件。
    fn latex_plugin_busy(&self, plugin: &str, root: &Path) -> bool {
        let runs = &self.plugin_runtime.command_runs.running;
        let same = |run: &RunEntry| {
            run.latex_root.as_deref() == Some(root)
                && run
                    .plugin
                    .as_ref()
                    .is_some_and(|command| command.plugin_id == plugin)
        };
        runs.of_plugin(plugin)
            .any(|run| run.latex_root.as_deref() == Some(root))
            || self.terminal.queued_runs().any(same)
            || (self.terminal.all_tabs().flat_map(TermTab::panes))
                .filter(|tab| tab.ended.is_none())
                .any(|tab| tab.run.as_ref().is_some_and(same))
    }

    /// 插件是否正在编译或监视文档 `id` 的主文件，产物由它更新。
    pub(super) fn latex_followed(&self, id: DocumentId) -> bool {
        let Some(build) = self.preview.latex.builds.get(&id) else {
            return false;
        };
        matches!((&build.shared, &build.root), (Some((plugin, _)), Some(root))
            if self.latex_plugin_busy(plugin, root))
    }

    /// 工作区以外的产物也要监视其所在目录，尤其是单独打开源文件时的输出子目录。
    pub(in crate::app) fn latex_outputs(&self) -> impl Iterator<Item = &Path> {
        self.preview
            .latex
            .builds
            .values()
            .filter_map(|build| build.shared.as_ref().map(|(_, pdf)| pdf.as_path()))
    }

    /// 插件更新了产物时重读预览。首次构建可能刚刚创建输出目录，此时补上对它的监视。
    pub(in crate::app) fn latex_output_changed(&mut self, paths: &[PathBuf], all: bool) {
        let mut new_dir = false;
        let mut changed = Vec::new();
        for (&id, build) in &self.preview.latex.builds {
            let Some((_, pdf)) = &build.shared else {
                continue;
            };
            let dir = pdf.parent();
            let created = paths.iter().any(|path| Some(path.as_path()) == dir);
            new_dir |= created;
            if (all || created || paths.iter().any(|path| output_file(path, pdf)))
                && self.latex_followed(id)
            {
                changed.push(id);
            }
        }
        if new_dir {
            self.watch_document_dirs();
        }
        if !changed.is_empty() {
            for id in changed {
                if let Some(build) = self.preview.latex.builds.get_mut(&id) {
                    build.refresh = Some(Refresh::Output);
                }
            }
            self.request_redraw();
        }
    }
}

/// 只核对 PDF 所在目录中同名的产物，不为每次磁盘通知构造日志和 `SyncTeX` 路径。
fn output_file(path: &Path, pdf: &Path) -> bool {
    if path.parent() != pdf.parent() {
        return false;
    }
    let (Some(name), Some(stem)) = (path.file_name(), pdf.file_stem()) else {
        return false;
    };
    let suffix = name
        .as_encoded_bytes()
        .strip_prefix(stem.as_encoded_bytes());
    matches!(suffix, Some(b".pdf" | b".log" | b".synctex.gz"))
}
