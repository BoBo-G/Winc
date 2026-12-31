//! LaTeX 的预览：用本机的 TeX 编译并显示 PDF，编译不了时显示转换出的阅读视图。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, mpsc};

use winc_core::Lines;
use winc_editor::format::{Cancel, ToolPlace};
use winc_editor::latex::{self, Compiled, Job, Missing, Problem, Progress, Toolchain};
use winc_editor::{DocumentId, PreviewKind, PreviewMode};
use winc_i18n::t;
use winc_preview::synctex::Synctex;

use crate::app::animation::LATEX_STATUS_MOTION;
use crate::app::input::context_menu::{MenuLabel, MenuTarget};
use crate::app::{App, UserEvent};

mod focus;
mod plugin;

pub(crate) use focus::paragraph_lines;
use plugin::Shared;

/// 找主文件时向上看的目录层数。
const ROOT_SEARCH_DEPTH: usize = 3;
/// 找主文件时读的 `.tex` 文件最大字节数。
const MAX_CANDIDATE_BYTES: usize = 1 << 20;
/// 错误列表的菜单最多列出的项数。
const MENU_PROBLEMS: usize = 20;
/// 行号栏里错误红点的点击范围：中心左右各多宽（逻辑像素）。
const PROBLEM_HIT: f32 = 7.0;
/// 分栏对齐时基线往上让出的距离（bp）。
const SYNC_LEAD: f32 = 12.0;

/// 某个主机位置上的 TeX 查找状态。
#[derive(Default, Clone)]
struct PlaceTool {
    /// 找到的 TeX 程序；还没找到时为 `None`。
    tool: Option<Toolchain>,
    /// 上一次找的时候是否没有找到。
    missing: bool,
    /// 正在为设置页找程序时，按第几次的设置找。
    finding: Option<u64>,
}

/// 各文档的编译。
pub(crate) struct LatexBuilds {
    /// 按主机缓存的 TeX 程序查找状态。
    tools: HashMap<ToolPlace, PlaceTool>,
    /// 设置的程序改过几次，旧设置下的结果不再记下。
    generation: u64,
    /// 上一帧设置是否开着。
    settings_open: bool,
    /// 显示过预览的各文档的编译。
    builds: HashMap<DocumentId, Build>,
    /// 最近一次编译的序号。
    serial: u64,
    /// 已经问过要不要运行的项目 `latexmkrc`：同一份只问一次。
    asked: Vec<ProjectRcFile>,
    sender: mpsc::Sender<Done>,
    receiver: mpsc::Receiver<Done>,
}

impl Default for LatexBuilds {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        LatexBuilds {
            tools: HashMap::new(),
            generation: 0,
            settings_open: false,
            builds: HashMap::new(),
            serial: 0,
            asked: Vec::new(),
            sender,
            receiver,
        }
    }
}

impl LatexBuilds {
    /// 取消文档 `id` 的编译并丢掉结果。
    pub(crate) fn forget(&mut self, id: DocumentId) {
        if let Some(build) = self.builds.remove(&id)
            && let Some((_, cancel)) = build.running
        {
            cancel.cancel();
        }
    }

    /// 设置的 TeX 程序改了，丢掉所有主机上找到的程序。
    pub(crate) fn forget_tool(&mut self) {
        self.generation += 1;
        self.tools.clear();
    }
}

/// 源文件保存后需要编译，插件更新产物后只需重读。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Refresh {
    Source,
    Output,
}

/// 一个文档的编译。
#[derive(Default)]
struct Build {
    /// 正在进行的编译的序号和取消标记，以及它进行到哪一步。
    running: Option<(u64, Cancel)>,
    progress: Option<Progress>,
    /// 是否完成过一次编译。
    done: bool,
    /// 下次显示预览时待处理的更新。
    refresh: Option<Refresh>,
    /// 最近一次可以显示的 PDF 和它的序号。
    pdf: Option<(PathBuf, u64)>,
    synctex: Option<Arc<Synctex>>,
    /// 最近一次编译的错误，和下一次点击跳到第几个。
    problems: Vec<Problem>,
    next: usize,
    /// 编译没能完成又读不出错误时的原因。
    failure: Option<String>,
    /// 最近一次编译没有运行的项目 `latexmkrc`。
    skipped_rc: Option<ProjectRcFile>,
    /// 预览的主文件。首次编译确定主文件前使用当前文档的路径。
    root: Option<PathBuf>,
    /// 能编译这个主文件的插件和它写出的 PDF。
    shared: Option<(String, PathBuf)>,
}

/// 项目中的一份 `latexmkrc`：所在的目录和内容。
type ProjectRcFile = (PathBuf, String);

/// 后台完成的工作。
enum Done {
    /// 为设置页找到的程序，和找的时候设置改过几次；远端暂不可达时结果项为 `None`。
    Found(u64, ToolPlace, Option<Result<Toolchain, Missing>>),
    /// 文档、编译的序号和进行到的一步。
    Progress(DocumentId, u64, Progress),
    Built(Box<Built>),
}

/// 后台完成的一次编译。
struct Built {
    doc: DocumentId,
    serial: u64,
    /// 编译所在主机、用的程序，和开始编译时设置改过几次。
    place: ToolPlace,
    tool: Option<Result<Toolchain, Missing>>,
    generation: u64,
    /// 子文件指向另一份主文件时，先按它重新展开插件命令。
    redirect: Option<PathBuf>,
    output: Option<(Job, Compiled)>,
    synctex: Option<Synctex>,
    /// 这次编译没有运行的项目 `latexmkrc`：用户还没有同意过。
    unread_rc: Option<ProjectRcFile>,
}

impl App {
    /// 当前 TeX 工具链所在的主机（优先取当前活动 LaTeX 文档，其次取打开的目录）。
    fn latex_place(&self) -> ToolPlace {
        self.latex_doc()
            .map(|(_, path)| path)
            .or_else(|| self.editor.root())
            .map_or(ToolPlace::Local, ToolPlace::of)
    }

    /// 返回当前标签里能编译成 PDF 的 LaTeX 文档和它的路径。
    fn latex_doc(&self) -> Option<(DocumentId, &Path)> {
        let doc = self.editor.active()?;
        if doc.preview_kind() != Some(PreviewKind::Latex) {
            return None;
        }
        let path = doc.path.as_deref().filter(|p| latex::compiles_here(p))?;
        Some((doc.id, path))
    }

    /// 当前标签显示编译出的 PDF 时，返回文档、PDF 的路径和序号。
    pub(crate) fn latex_pdf(&self) -> Option<(DocumentId, &Path, u64)> {
        let doc = self.editor.active()?;
        let shown = doc.preview_kind() == Some(PreviewKind::Latex)
            && doc.preview_mode() != PreviewMode::Source;
        if !shown {
            return None;
        }
        let (path, serial) = self.preview.latex.builds.get(&doc.id)?.pdf.as_ref()?;
        Some((doc.id, path, *serial))
    }

    /// 按需开始编译，设置刚打开时重新找 TeX 程序；每次绘制前调用。
    pub(crate) fn advance_latex(&mut self) {
        let open = self.settings.open;
        if open && !std::mem::replace(&mut self.preview.latex.settings_open, true) {
            self.find_latex_tool();
        }
        self.preview.latex.settings_open = open;
        let Some((id, _)) = self.latex_doc() else {
            return;
        };
        if self.editor.active().map(|d| d.preview_mode()) == Some(PreviewMode::Source) {
            return;
        }
        let build = self.preview.latex.builds.get(&id);
        if build.is_none_or(|b| b.refresh.is_some() && b.running.is_none()) {
            self.build_latex(id);
        }
    }

    /// 文档 `id` 保存后，`.tex` 文件的预览重新编译。
    pub(in crate::app) fn latex_saved(&mut self, id: DocumentId) {
        let tex = self.editor.document(id).and_then(|d| d.preview_kind());
        if tex != Some(PreviewKind::Latex) {
            return;
        }
        // 插件正在监视时由它编译，写出产物后再读取。
        if self.latex_followed(id) {
            return;
        }
        // 已知主文件时只更新同一份文档的预览。没有预览过的子文件可能被其他主文件引用。
        let builds = &mut self.preview.latex.builds;
        let root = builds.get(&id).and_then(|build| build.root.clone());
        for build in builds.values_mut() {
            if root.is_none() || build.root == root {
                build.refresh = Some(Refresh::Source);
            }
        }
        if let Some((active, _)) = self.latex_doc()
            && self
                .preview
                .latex
                .builds
                .get(&active)
                .is_some_and(|build| build.refresh == Some(Refresh::Source))
            && self.editor.active().map(|d| d.preview_mode()) != Some(PreviewMode::Source)
        {
            self.build_latex(active);
        }
    }

    /// 在后台编译文档 `id`。
    fn build_latex(&mut self, id: DocumentId) {
        let Some(doc) = self.editor.document(id) else {
            return;
        };
        let (Some(path), Some(rope)) = (doc.path.clone(), doc.text().rope().cloned()) else {
            return;
        };
        let shell = self.format.formatter.shell().clone();
        let setting = self.config.latex_path.clone();
        let folder = self.editor.root().map(Path::to_path_buf);
        let local_cache = self.latex_cache();
        let place = ToolPlace::of(&path);
        let proxy = self.link.proxy.clone();
        // 还不知道主文件时先当作就是这个文件。
        let root = self
            .preview
            .latex
            .builds
            .get(&id)
            .and_then(|build| build.root.clone())
            .unwrap_or_else(|| path.clone());
        let shared = self.latex_shared(&root);
        let latex = &mut self.preview.latex;
        latex.serial += 1;
        let serial = latex.serial;
        let build = latex.builds.entry(id).or_default();
        if let Some((_, cancel)) = build.running.take() {
            cancel.cancel();
        }
        let cancel = Cancel::default();
        build.running = Some((serial, cancel.clone()));
        build.progress = None;
        let output = shared
            .as_ref()
            .map(|s| (s.plugin.clone(), s.job.pdf.clone()));
        let changed = build.shared != output;
        let read = build.refresh.take() == Some(Refresh::Output) && !changed;
        build.root = Some(root);
        build.shared = output;
        let (tool, sender, generation) = (
            latex.tools.get(&place).and_then(|t| t.tool.clone()),
            latex.sender.clone(),
            latex.generation,
        );
        if changed {
            self.watch_document_dirs();
        }
        let follow = read || shared.as_ref().is_some_and(|s| s.busy);
        let approved = if follow {
            Vec::new()
        } else {
            self.state.approved_commands().to_vec()
        };
        // 进度在读取输出的线程上送来，和上一步相同的不送。
        let report = Mutex::new((sender.clone(), proxy.clone(), None));
        let progress = move |step: Progress| {
            let Ok(mut report) = report.lock() else {
                return;
            };
            let (sender, proxy, last) = &mut *report;
            if last.as_ref() == Some(&step) {
                return;
            }
            *last = Some(step.clone());
            if sender.send(Done::Progress(id, serial, step)).is_ok()
                && let Some(proxy) = proxy
            {
                let _ = proxy.send_event(UserEvent::Latex);
            }
        };
        let lookup_place = place.clone();
        winc_editor::background::spawn_blocking(move || {
            let tool = if follow {
                None
            } else if let Some(known) = tool {
                Some(Ok(known))
            } else {
                latex::find(&shell, setting.as_deref(), Some(&path))
            };
            let mut redirect = None;
            let mut synctex_dir = None;
            let result = match (shared, &tool) {
                (Some(shared), _) if read => Some(read_shared(shared.job)),
                (None, Some(Err(_)) | None) => None,
                (shared, tool) => {
                    let cache = if winc_backend::is_remote(&path) {
                        remote_latex_cache(&path)
                    } else {
                        Some(local_cache)
                    };
                    let text = rope.to_string();
                    let root = latex::root_of(&path, &text, &[]).or_else(|| {
                        latex::root_of(&path, &text, &candidates(&path, folder.as_deref()))
                    });
                    cache.zip(root).and_then(|(cache, root)| {
                        // 命令的参数和工作目录都取决于主文件。在界面线程重新展开前不编译。
                        if shared.as_ref().is_some_and(|s| s.job.root != root) {
                            redirect = Some(root);
                            return None;
                        }
                        let (job, mut compiled, unread_rc) = compile(
                            &shell,
                            tool.as_ref().and_then(|t| t.as_ref().ok()),
                            (&path, &text),
                            (&root, &cache),
                            (&approved, shared),
                            &cancel,
                            progress,
                        )?;
                        if winc_backend::is_remote(&job.dir)
                            && let Ok(real_dir) = winc_backend::fs::remote_directory(&job.dir)
                            && real_dir != job.dir
                        {
                            for problem in &mut compiled.problems {
                                if let Some(file) = problem.file.as_mut()
                                    && let Some(rebased) =
                                        winc_editor::rebase(file, &real_dir, &job.dir)
                                {
                                    *file = rebased;
                                }
                            }
                            synctex_dir = Some(real_dir);
                        }
                        Some((job, compiled, unread_rc))
                    })
                }
            };
            let mut built = Built {
                doc: id,
                serial,
                place: lookup_place,
                tool,
                generation,
                redirect,
                output: None,
                synctex: None,
                unread_rc: None,
            };
            if let Some((job, compiled, unread_rc)) = result {
                built.synctex = compiled
                    .pdf
                    .then(|| read_synctex(&job, synctex_dir.as_deref()))
                    .flatten();
                built.output = Some((job, compiled));
                built.unread_rc = unread_rc;
            }
            if cancel.is_cancelled() {
                return;
            }
            if sender.send(Done::Built(Box::new(built))).is_ok()
                && let Some(proxy) = proxy
            {
                let _ = proxy.send_event(UserEvent::Latex);
            }
        });
    }

    /// 在后台找 TeX 程序。
    pub(in crate::app) fn find_latex_tool(&mut self) {
        let place = self.latex_place();
        let dir = self
            .latex_doc()
            .map(|(_, path)| path.to_path_buf())
            .or_else(|| self.editor.root().map(Path::to_path_buf));
        let latex = &mut self.preview.latex;
        let generation = latex.generation;
        let slot = latex.tools.entry(place.clone()).or_default();
        if slot.finding == Some(generation) {
            return;
        }
        slot.finding = Some(generation);
        let (sender, proxy) = (latex.sender.clone(), self.link.proxy.clone());
        let shell = self.format.formatter.shell().clone();
        let setting = self.config.latex_path.clone();
        winc_editor::background::spawn(move || {
            let found = latex::find(&shell, setting.as_deref(), dir.as_deref());
            if sender.send(Done::Found(generation, place, found)).is_ok()
                && let Some(proxy) = proxy
            {
                let _ = proxy.send_event(UserEvent::Latex);
            }
        });
    }

    /// 返回设置里「LaTeX 程序」留空时显示的文字。
    pub(crate) fn latex_tool_label(&self) -> String {
        let place = self.latex_place();
        let state = self.preview.latex.tools.get(&place);
        let name = |path: &Path| latex::program_name(path);
        let found = match state.and_then(|s| s.tool.as_ref()) {
            Some(Toolchain::Latexmk(path) | Toolchain::Tectonic(path)) => name(path),
            Some(Toolchain::Engines(engines)) => engines.first().and_then(|(_, p)| name(p)),
            None => None,
        };
        match found {
            Some(program) => t!("settings-latex-path-found", program = program),
            None if state.is_some_and(|s| s.missing) => {
                t!("settings-latex-path-missing").to_owned()
            }
            None => t!("settings-latex-path-auto").to_owned(),
        }
    }

    /// 返回编译产物的存放处：系统缓存目录下的 `winc`；没有状态文件时在临时目录。
    fn latex_cache(&self) -> PathBuf {
        if self.store.state_path.is_none() {
            return std::env::temp_dir();
        }
        let var = |key: &str| {
            let value = std::env::var_os(key).filter(|v| !v.is_empty());
            value.map(PathBuf::from)
        };
        let base = if cfg!(target_os = "macos") {
            var("HOME").map(|home| home.join("Library/Caches"))
        } else if cfg!(windows) {
            var("LOCALAPPDATA")
        } else {
            var("XDG_CACHE_HOME").or_else(|| var("HOME").map(|home| home.join(".cache")))
        };
        base.map_or_else(std::env::temp_dir, |base| base.join("winc"))
    }

    /// 收下后台完成的编译。
    pub(crate) fn poll_latex(&mut self) {
        let latex = &mut self.preview.latex;
        let mut changed = false;
        let mut ask = None;
        while let Ok(done) = latex.receiver.try_recv() {
            let built = match done {
                Done::Found(generation, place, found) => {
                    if generation == latex.generation {
                        let slot = latex.tools.entry(place).or_default();
                        slot.finding = None;
                        if let Some(found) = found {
                            slot.missing = found.is_err();
                            slot.tool = found.ok();
                        }
                        changed = true;
                    }
                    continue;
                }
                Done::Progress(id, serial, step) => {
                    if let Some(build) = latex.builds.get_mut(&id)
                        && build.running.as_ref().is_some_and(|(s, _)| *s == serial)
                    {
                        build.progress = Some(step);
                        changed = true;
                    }
                    continue;
                }
                Done::Built(built) => *built,
            };
            if built.generation == latex.generation
                && let Some(tool) = built.tool
            {
                let slot = latex.tools.entry(built.place).or_default();
                slot.missing = tool.is_err();
                slot.tool = tool.ok();
            }
            let Some(build) = latex.builds.get_mut(&built.doc) else {
                continue;
            };
            if build.running.as_ref().map(|(serial, _)| *serial) != Some(built.serial) {
                continue;
            }
            build.running = None;
            build.progress = None;
            changed = true;
            if let Some(root) = built.redirect {
                build.root = Some(root);
                build.refresh = Some(Refresh::Source);
                continue;
            }
            build.done = true;
            build.skipped_rc = built.unread_rc;
            if let Some(rc) = &build.skipped_rc
                && !latex.asked.contains(rc)
            {
                latex.asked.push(rc.clone());
                ask = Some((built.doc, rc.clone()));
            }
            let Some((job, compiled)) = built.output else {
                // 没有 TeX 或主文件时不提示。
                build.problems.clear();
                build.failure = None;
                continue;
            };
            if compiled.pdf {
                build.pdf = Some((job.pdf, built.serial));
                build.synctex = built.synctex.map(Arc::new);
            }
            build.root = Some(job.root);
            build.problems = compiled.problems;
            build.failure = compiled.failure;
            build.next = 0;
        }
        if changed {
            self.request_redraw();
        }
        if let Some((doc, (dir, text))) = ask {
            self.ask_latex_rc(doc, dir, text);
        }
    }

    /// 询问要不要运行目录 `dir` 中内容为 `text` 的 `latexmkrc`；同意后重新编译文档 `doc`。
    ///
    /// 这次编译没有运行它，文档仍然排出来了；同意只对这份内容有效。
    fn ask_latex_rc(&mut self, doc: DocumentId, dir: PathBuf, text: String) {
        let message = t!("latex-rc-confirm");
        let path = winc_backend::display(&dir).unwrap_or_else(|| dir.display().to_string());
        let detail = t!("latex-rc-confirm-detail", path = path);
        let button = t!("latex-rc-confirm-button");
        let approved = (doc, dir, text);
        self.show_confirm(message, &detail, button, move |ok| {
            ok.then(|| UserEvent::LatexRc(Box::new(approved.clone())))
        });
    }

    /// 用户同意运行目录 `dir` 中内容为 `text` 的 `latexmkrc`：记下来，重新编译文档 `doc`。
    pub(in crate::app) fn latex_rc_approved(&mut self, doc: DocumentId, dir: &Path, text: &str) {
        let (dir, text) = (dir.to_path_buf(), text.to_owned());
        self.update_state(move |state| state.approve_command(&dir, &text));
        self.build_latex(doc);
    }

    /// 返回当前标签的编译状态和它是否是错误。
    pub(crate) fn latex_status(&self) -> Option<(String, bool)> {
        let (id, _) = self.latex_doc()?;
        if self.editor.active()?.preview_mode() == PreviewMode::Source {
            return None;
        }
        let build = self.preview.latex.builds.get(&id)?;
        if build.running.is_some() {
            let label = match &build.progress {
                Some(Progress::Download(name)) => t!("latex-progress-download", name = name),
                Some(Progress::Pass(pass)) => t!("latex-progress-pass", pass = *pass),
                Some(Progress::Page(page)) => t!("latex-progress-page", page = *page),
                None => t!("latex-compiling").to_owned(),
            };
            return Some((label, false));
        }
        match (build.problems.len(), &build.failure) {
            (0, None) => {
                (build.skipped_rc.as_ref()).map(|_| (t!("latex-rc-skipped").to_owned(), false))
            }
            (0, Some(_)) => Some((t!("latex-failed").to_owned(), true)),
            (n, _) => Some((t!("latex-problems", count = n), true)),
        }
    }

    /// 返回编译状态这一帧的宽度，宽度 `target` 变了时从当前宽度过渡过去。
    ///
    /// 过渡只由前台窗格推进，其他窗格直接用新的宽度。
    pub(crate) fn latex_status_width(&mut self, target: f32) -> f32 {
        if self.showing_background_pane() {
            let pdf = &mut self.preview.pdf;
            (pdf.status_width, pdf.status_motion) = (Some(target), None);
            return target;
        }
        let pdf = &self.preview.pdf;
        let shown = match pdf.status_motion {
            Some((from, to, clock)) => clock.between(from, to),
            None => pdf.status_width.unwrap_or(target),
        };
        if pdf.status_width != Some(target) {
            let appearing = pdf.status_width.is_none();
            let motion = match appearing {
                true => None,
                false => self.clock(LATEX_STATUS_MOTION).map(|c| (shown, target, c)),
            };
            let animated = motion.is_some();
            let pdf = &mut self.preview.pdf;
            (pdf.status_width, pdf.status_motion) = (Some(target), motion);
            if !animated {
                return target;
            }
        }
        shown
    }

    /// 编译状态不显示了。
    pub(crate) fn hide_latex_status(&mut self) {
        let pdf = &mut self.preview.pdf;
        (pdf.status_width, pdf.status_motion) = (None, None);
    }

    /// 是否在等第一次编译的结果。
    pub(crate) fn latex_waiting(&self) -> bool {
        let Some((id, path)) = self.latex_doc() else {
            return false;
        };
        let shown = self.editor.active().map(|d| d.preview_mode()) != Some(PreviewMode::Source);
        let latex = &self.preview.latex;
        let missing = latex
            .tools
            .get(&ToolPlace::of(path))
            .is_some_and(|s| s.missing);
        shown
            && !missing
            && latex
                .builds
                .get(&id)
                .is_none_or(|b| b.pdf.is_none() && !b.done)
    }

    /// 返回悬停在编译状态上时的说明。
    pub(crate) fn latex_status_tip(&self) -> Option<String> {
        let (id, _) = self.latex_doc()?;
        let build = self.preview.latex.builds.get(&id)?;
        match (build.problems.is_empty(), &build.failure) {
            (false, _) => Some(t!("latex-problems-tip").to_owned()),
            (true, Some(failure)) => Some(failure.clone()),
            (true, None) => {
                (build.skipped_rc.as_ref()).map(|_| t!("latex-rc-skipped-tip").to_owned())
            }
        }
    }

    /// 当前标签最近一次编译是否有没运行的项目 `latexmkrc`；编译状态据此可以点击。
    pub(crate) fn latex_rc_skipped(&self) -> bool {
        let build = (self.latex_doc()).and_then(|(id, _)| self.preview.latex.builds.get(&id));
        build.is_some_and(|b| b.running.is_none() && b.skipped_rc.is_some())
    }

    /// 再问一次要不要运行当前标签最近一次编译没有运行的 `latexmkrc`。
    pub(in crate::app) fn ask_skipped_latex_rc(&mut self) {
        let Some((doc, _)) = self.latex_doc() else {
            return;
        };
        let build = self.preview.latex.builds.get(&doc);
        if let Some((dir, text)) = build.and_then(|b| b.skipped_rc.clone()) {
            self.ask_latex_rc(doc, dir, text);
        }
    }

    /// 返回当前标签最近一次编译的前 [`MENU_PROBLEMS`] 条错误。
    fn latex_problems(&self) -> &[Problem] {
        let build = (self.latex_doc()).and_then(|(id, _)| self.preview.latex.builds.get(&id));
        let problems = build.map_or(&[][..], |b| b.problems.as_slice());
        &problems[..problems.len().min(MENU_PROBLEMS)]
    }

    /// 返回错误列表的项数。
    pub(crate) fn latex_problem_count(&self) -> usize {
        self.latex_problems().len()
    }

    /// 返回错误列表第 `i` 项的文字。
    pub(crate) fn latex_problem_label(&self, i: usize) -> MenuLabel {
        let Some(problem) = self.latex_problems().get(i) else {
            return MenuLabel::plain("");
        };
        let place = problem_place(problem);
        MenuLabel {
            title: problem.message.clone(),
            subtitle: (!place.is_empty()).then_some(place),
            tooltip: None,
        }
    }

    /// 在编译状态下方列出各处错误；没有错误而有没运行的 `latexmkrc` 时直接询问要不要运行。
    pub(in crate::app) fn open_latex_problems(&mut self) {
        if self.latex_problem_count() == 0 {
            if self.latex_rc_skipped() {
                self.ask_skipped_latex_rc();
            }
            return;
        }
        let bar = self.hits.latex_status;
        let at = (bar.right(), bar.bottom() + 4.0);
        self.open_context_menu(MenuTarget::LatexProblems, at);
    }

    /// 打开第 `i` 个错误所在的文件，跳到那一行。
    pub(in crate::app) fn show_latex_problem(&mut self, i: usize) {
        let Some((_, path)) = self.latex_doc() else {
            return;
        };
        let Some(problem) = self.latex_problems().get(i).cloned() else {
            return;
        };
        let file = problem.file.unwrap_or_else(|| path.to_path_buf());
        self.show_source_line(&file, problem.line.unwrap_or(1));
    }

    /// 返回窗口坐标 (`x`, `y`) 处错误红点所在的行（从 0 起）。
    pub(in crate::app) fn latex_problem_at(&self, x: f32, y: f32) -> Option<usize> {
        if !self.line_numbers_shown() {
            return None;
        }
        let doc = self.editor.active()?;
        let l = self.layout;
        let center = l.gutter.x + self.blame_width() + winc_theme::GUTTER_PADDING / 2.0 + 1.0;
        if (x - center).abs() > PROBLEM_HIT || y < l.text.y || y > l.text.bottom() {
            return None;
        }
        let lh = self.fonts.line_height;
        let row = (f64::from((y - l.text.y) / lh) + doc.scroll_line).floor() as usize;
        let line = doc.line_of_row(row);
        let lines = self.latex_problem_lines(doc.id);
        lines.binary_search(&line).is_ok().then_some(line)
    }

    /// 返回第 `line` 行（从 0 起）错误红点的位置和说明。
    pub(crate) fn latex_problem_tip(&self, line: usize) -> Option<(cpui_render::Rect, String)> {
        if !self.line_numbers_shown() {
            return None;
        }
        let doc = self.editor.active()?;
        let path = doc.path.as_deref()?;
        let messages: Vec<&str> = (self.preview.latex.builds.values())
            .flat_map(|b| &b.problems)
            .filter(|p| p.file.as_deref() == Some(path) && p.line == Some(line + 1))
            .map(|p| p.message.as_str())
            .collect();
        if messages.is_empty() {
            return None;
        }
        let (l, lh) = (self.layout, self.fonts.line_height);
        let center = l.gutter.x + self.blame_width() + winc_theme::GUTTER_PADDING / 2.0 + 1.0;
        let y = l.text.y + (doc.row_of(line) as f64 - doc.scroll_line) as f32 * lh;
        let rect = cpui_render::Rect::new(center - PROBLEM_HIT, y, PROBLEM_HIT * 2.0, lh);
        let mut unique: Vec<&str> = Vec::new();
        for message in messages {
            if !unique.contains(&message) {
                unique.push(message);
            }
        }
        Some((rect, unique.join("\n")))
    }

    /// 把光标移到第 `line` 行（从 0 起）的开头。
    pub(in crate::app) fn go_to_latex_problem_line(&mut self, line: usize) {
        if let Some(path) = self.editor.active().and_then(|d| d.path.clone()) {
            self.show_source_line(&path, line + 1);
        }
    }

    /// 返回文档 `id` 中出错的行（从 0 起）。
    pub(crate) fn latex_problem_lines(&self, id: DocumentId) -> Vec<usize> {
        let Some(doc) = self.editor.document(id) else {
            return Vec::new();
        };
        if doc.preview_kind() != Some(PreviewKind::Latex) {
            return Vec::new();
        }
        let Some(path) = doc.path.as_deref() else {
            return Vec::new();
        };
        let mut lines: Vec<usize> = (self.preview.latex.builds.iter())
            .flat_map(|(&build_id, build)| {
                build.problems.iter().filter(move |p| match &p.file {
                    Some(file) => file == path,
                    None => build_id == id,
                })
            })
            .filter_map(|p| p.line.map(|l| l.saturating_sub(1)))
            .collect();
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    /// 分栏时让 PDF 对齐左侧顶端那一行；每次绘制前调用。
    pub(crate) fn sync_latex_pdf(&mut self) {
        let Some((id, _, serial)) = self.latex_pdf() else {
            return;
        };
        let Some(doc) = self.editor.active() else {
            return;
        };
        if doc.preview_mode() != PreviewMode::Split {
            return;
        }
        let key = (id, serial, doc.scroll_line.to_bits());
        if self.preview.pdf.synced == Some(key) {
            return;
        }
        let Some(synctex) = (self.preview.latex.builds.get(&id)).and_then(|b| b.synctex.clone())
        else {
            return;
        };
        // 重新打开期间显示的仍是原来的页，等新的页打开后再对齐。
        if self.preview.pdf.reopening {
            return;
        }
        let Some(Ok(pages)) = self.preview.pdf.pages.clone() else {
            return;
        };
        let (Some(path), line) = (
            doc.path.clone(),
            super::markdown::text_line(doc, doc.scroll_line),
        ) else {
            return;
        };
        let Some((page, _, v)) = synctex.forward(&path, line.floor() as usize + 1) else {
            return;
        };
        let Some(size) = pages.get(page) else {
            return;
        };
        let top = ((v - SYNC_LEAD) / size.height as f32).clamp(0.0, 1.0);
        if self.preview.pdf.scroll_to_place(page, top) {
            self.preview.pdf.synced = Some(key);
            self.request_redraw();
        }
    }

    /// 跳到 PDF 上 (`x`, `y`) 处对应的源码行，返回是否找到。
    pub(in crate::app) fn latex_source_at(&mut self, x: f32, y: f32) -> bool {
        let Some((id, _, _)) = self.latex_pdf() else {
            return false;
        };
        let Some(synctex) = (self.preview.latex.builds.get(&id)).and_then(|b| b.synctex.clone())
        else {
            return false;
        };
        let Some((page, fx, fy)) = self.preview.pdf.page_at(x, y) else {
            return false;
        };
        let Some(Ok(pages)) = self.preview.pdf.pages.clone() else {
            return false;
        };
        let Some(size) = pages.get(page) else {
            return false;
        };
        let (h, v) = (fx * size.width as f32, fy * size.height as f32);
        let Some((file, line)) = synctex.inverse(page, h, v) else {
            return false;
        };
        self.show_source_line(&file, line);
        true
    }

    /// 在源码中显示文件 `file` 的第 `line` 行（从 1 起）。
    fn show_source_line(&mut self, file: &Path, line: usize) {
        let line = line.saturating_sub(1);
        let here = self.editor.active().and_then(|d| d.path.as_deref()) == Some(file);
        let go = move |app: &mut App| {
            let Some(doc) = app.editor.active_mut() else {
                return;
            };
            let text = doc.text();
            let line = line.min(text.line_count().saturating_sub(1));
            let pos = text.line_col_to_pos(line, 0);
            app.set_focus(crate::app::Focus::Editor);
            app.scroll_to_line(line, 1.0 / 3.0, true);
            app.select(pos, pos);
            app.request_redraw();
        };
        if here {
            go(self);
        } else {
            self.open_path_then(file, go);
        }
    }
}

/// 计算远端主机上的私有 LaTeX 产物缓存目录（禁止使用共享 `/tmp/winc`）。
fn remote_latex_cache(path: &Path) -> Option<PathBuf> {
    let at = winc_backend::locate(path)?;
    let host = winc_backend::remote::host(&at.target)?;
    match host {
        winc_backend::remote::Host::Windows(_) => {
            let env = winc_editor::remote_env::windows_env(path)?;
            let local = env.get("LOCALAPPDATA").filter(|v| !v.is_empty())?;
            let base = winc_editor::host::resolve(path, local);
            Some(winc_backend::join(&base, "winc"))
        }
        winc_backend::remote::Host::Macos => {
            let home = winc_editor::remote_env::home_dir(path)?;
            Some(winc_backend::join(&home, "Library/Caches/winc"))
        }
        winc_backend::remote::Host::Linux | winc_backend::remote::Host::Unix => {
            let env = winc_editor::remote_env::tool_env(path);
            let xdg = env
                .iter()
                .rev()
                .find(|(k, _)| k == "XDG_CACHE_HOME")
                .map(|(_, v)| v.as_str())
                .filter(|v| v.starts_with('/'));
            if let Some(xdg) = xdg {
                let base = winc_backend::virtual_path(&at.target, xdg.as_bytes());
                return Some(winc_backend::join(&base, "winc"));
            }
            let home = winc_editor::remote_env::home_dir(path)?;
            Some(winc_backend::join(&home, ".cache/winc"))
        }
    }
}

/// 各个产物目录的锁，同一目录的编译依次进行。
static BUILDING: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);

/// 编译主文件；没有可用的编译程序或被取消时为 `None`。
///
/// `shared` 是插件的编译命令，它写出过同一个主文件的 PDF 时用它代替 `tool`。
///
/// 编译工作目录中的 `latexmkrc` 只在 `approved`（用户同意过的目录和内容）中有它时运行；
/// 没有运行时一并返回它所在的目录和内容，由界面询问。
fn compile(
    shell: &winc_editor::shell::Shell,
    tool: Option<&Toolchain>,
    (path, text): (&Path, &str),
    (root, cache): (&Path, &Path),
    (approved, shared): (&[(PathBuf, String)], Option<Shared>),
    cancel: &Cancel,
    progress: impl Fn(Progress) + Send + Sync + 'static,
) -> Option<(Job, Compiled, Option<ProjectRcFile>)> {
    let shared = match shared {
        // 插件第一次编译时产物尚不存在，也不能在缓存目录同时启动另一次编译。
        Some(shared) if shared.busy => return Some(read_shared(shared.job)),
        Some(shared)
            if winc_backend::fs::is_file(&shared.job.pdf)
                && winc_backend::fs::is_file(&shared.job.synctex) =>
        {
            Some(shared.job)
        }
        _ => None,
    };
    let tool = tool?;
    let out = match shared.as_ref().and_then(|job| job.pdf.parent()) {
        Some(dir) => dir.to_path_buf(),
        None => latex::out_dir(cache, root),
    };
    let turn = {
        let mut building = BUILDING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(building.entry(out.clone()).or_default())
    };
    let _turn = turn
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // 等待期间已被更新的编译取代。
    if cancel.is_cancelled() {
        return None;
    }
    // 插件的工作目录可以与主文件所在目录不同。按 latexmk 实际读取配置的目录核对用户同意。
    let dir = shared.as_ref().map_or_else(
        || root.parent().unwrap_or(Path::new("")).to_path_buf(),
        |job| job.dir.clone(),
    );
    // 按字节读取并宽松解码，避免非 UTF-8 的 `latexmkrc` 绕过确认门禁。
    let rc_candidates = [
        winc_backend::join(&dir, ".latexmkrc"),
        winc_backend::join(&dir, "latexmkrc"),
    ];
    let rc_refs: Vec<&Path> = rc_candidates.iter().map(PathBuf::as_path).collect();
    let rc = winc_backend::fs::metadata_many(&rc_refs)
        .into_iter()
        .zip(&rc_candidates)
        .find_map(|(meta, file)| {
            meta.ok().filter(|m| m.is_file())?;
            let bytes = winc_backend::fs::read(file).ok()?;
            Some(String::from_utf8_lossy(&bytes).into_owned())
        });
    let run = |text: &String| {
        approved
            .iter()
            .any(|(at, known)| at == &dir && known == text)
    };
    let project = rc.as_ref().map(|text| latex::ProjectRc {
        text,
        run: run(text),
    });
    // 只有 `latexmk` 读取这个文件。
    let reads = shared.is_some() || matches!(tool, Toolchain::Latexmk(_));
    let unread = reads && project.is_some_and(|rc| !rc.run);
    let job = match shared {
        Some(mut job) => {
            if unread {
                job.args.splice(..0, latex::skip_project_rc(&dir));
            }
            job
        }
        None => {
            let source;
            let root_text = if root == path {
                text
            } else {
                source = winc_backend::fs::read_to_string(root).ok()?;
                &source
            };
            latex::job(tool, root, latex::engine_of(root_text), &out, project)
        }
    };
    let compiled = latex::compile(shell, &job, cancel, progress)?;
    let unread_rc = rc.filter(|_| unread).map(|text| (job.dir.clone(), text));
    Some((job, compiled, unread_rc))
}

/// 读取插件命令写出的产物，不运行编译程序或项目配置。
fn read_shared(job: Job) -> (Job, Compiled, Option<ProjectRcFile>) {
    let compiled = latex::read_output(&job);
    (job, compiled, None)
}

/// 返回 `path` 所在目录和往上几层里的 `.tex` 文件和原文，不出打开的目录 `folder`。
fn candidates(path: &Path, folder: Option<&Path>) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut dir = path.parent();
    for _ in 0..ROOT_SEARCH_DEPTH {
        let Some(here) = dir else {
            break;
        };
        let files: Vec<PathBuf> = winc_backend::fs::read_dir(here)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let file = entry.path();
                let tex = file
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("tex"));
                (tex && file != path).then_some(file)
            })
            .collect();
        let refs: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
        for (file, meta) in files.iter().zip(winc_backend::fs::metadata_many(&refs)) {
            if meta.is_ok_and(|m| m.is_file() && m.len <= MAX_CANDIDATE_BYTES as u64)
                && let Ok(text) = winc_backend::fs::read_to_string(file)
            {
                out.push((file.clone(), text));
            }
        }
        if folder.is_some_and(|f| here == f) {
            break;
        }
        dir = here.parent();
    }
    out
}

/// 读编译写出的 `SyncTeX` 对照；`real_dir` 不为空时按真实工作目录解析再回映到 `job.dir`。
fn read_synctex(job: &Job, real_dir: Option<&Path>) -> Option<Synctex> {
    let base = real_dir.unwrap_or(&job.dir);
    let mut synctex = Synctex::read(
        &winc_backend::fs::read(&job.synctex).ok()?,
        base,
        winc_editor::encoding::region(),
    )?;
    if let Some(real_dir) = real_dir {
        synctex.rebase_inputs(real_dir, &job.dir);
    }
    Some(synctex)
}

/// 返回错误所在的文件名和行号。
fn problem_place(problem: &Problem) -> String {
    let name = problem
        .file
        .as_deref()
        .and_then(winc_editor::file_name)
        .map(std::borrow::Cow::into_owned);
    match (name, problem.line) {
        (Some(name), Some(line)) => format!("{name}:{line}"),
        (Some(name), None) => name,
        (None, Some(line)) => line.to_string(),
        (None, None) => String::new(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::ffi::OsStrExt;

    use super::*;
    use crate::app::snapshot::remote::{loopback, remote_test};

    #[test]
    fn non_utf8_remote_latexmkrc_cannot_bypass_confirmation_gate() {
        let _connections = remote_test();
        let target = loopback("latex-rc-gate-test");
        let dir = tempfile::tempdir().unwrap();
        let root_local = dir.path().canonicalize().unwrap();
        let tex_local = root_local.join("paper.tex");
        let tex_text = "\\documentclass{article}\\begin{document}Hi\\end{document}";
        std::fs::write(&tex_local, tex_text).unwrap();
        std::fs::write(root_local.join(".latexmkrc"), b"# \xff\n$pdf_mode = 5;\n").unwrap();

        let args_log = root_local.join("args.log");
        let fake = root_local.join("fake-latexmk");
        winc_backend::testing::write_script(
            &fake,
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$@\" > '{}'\n\
                 echo 'Run number 1 of rule xelatex'\n\
                 out=''\n\
                 for a in \"$@\"; do case $a in -outdir=*) out=${{a#-outdir=}} ;; esac; done\n\
                 mkdir -p \"$out\"\n\
                 printf '%%PDF-1.4\\n' > \"$out/paper.pdf\"\n\
                 printf './paper.tex:1: Undefined control sequence.\\n' > \"$out/paper.log\"\n\
                 exit 0\n",
                args_log.display()
            ),
        );

        let dir_virtual = winc_backend::virtual_path(&target, root_local.as_os_str().as_bytes());
        let tex_virtual = winc_backend::virtual_path(&target, tex_local.as_os_str().as_bytes());
        let cache_virtual = winc_backend::join(&dir_virtual, "cache");
        let tool = Toolchain::Latexmk(fake);
        let saw_pass = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&saw_pass);
        let (_, compiled, unread_rc) = winc_backend::remote::allow_blocking(|| {
            compile(
                &winc_editor::shell::Shell::default(),
                Some(&tool),
                (&tex_virtual, tex_text),
                (&tex_virtual, &cache_virtual),
                (&[], None),
                &Cancel::default(),
                move |step| {
                    if step == Progress::Pass(1) {
                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                },
            )
            .unwrap()
        });
        assert!(compiled.pdf);
        assert!(saw_pass.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(
            compiled.problems,
            vec![Problem {
                file: Some(tex_virtual.clone()),
                line: Some(1),
                message: "Undefined control sequence.".to_owned(),
            }]
        );
        assert_eq!(
            unread_rc.as_ref().map(|(at, _)| at.as_path()),
            Some(dir_virtual.as_path())
        );
        let logged = std::fs::read_to_string(&args_log).unwrap();
        let args: Vec<&str> = logged.lines().collect();
        assert!(args.contains(&"-norc"));
        assert!(args.contains(&"-xelatex"));
        winc_backend::remote::disconnect(&target);
    }
}
