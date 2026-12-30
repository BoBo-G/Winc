//! 按范围读取文件，以及以局部改动保存文件页面。

use super::*;

/// 要读取的起点和字节数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app::plugins::code) struct Range {
    offset: u64,
    length: usize,
}

/// 局部改动所依据的文件。另存为时，原文件和目标可能位于不同的目录或主机。
pub(super) struct Source {
    path: PathBuf,
    seen: fs::Metadata,
    root: Option<PathBuf>,
    receipt: Receipt,
}

/// 写入文件的内容。
#[derive(Clone, Copy)]
pub(super) enum Data<'a> {
    /// 完整内容。
    Whole(&'a [u8]),
    /// 对给出的文件及其版本所作的局部改动。
    Patched(&'a [fs::Patch], &'a Source),
}

impl Data<'_> {
    /// 目标的版本为 `meta` 时写入 `path`。
    pub(super) fn publish(
        self,
        path: &Path,
        meta: &mut Option<fs::Metadata>,
        protected: &[PathBuf],
        access: &fs::FileAccess<'_>,
    ) -> std::io::Result<Vec<u8>> {
        match self {
            Self::Whole(bytes) => access.write_excluding(path, bytes, Some(meta), protected),
            Self::Patched(edits, source) => {
                let read = fs::FileAccess {
                    root: source.root.as_deref(),
                    session: source.receipt.session.as_ref(),
                    ..*access
                };
                access.patch_checked(
                    path,
                    (&source.path, source.seen, &read),
                    edits,
                    meta,
                    protected,
                )?;
                Ok(Vec::new())
            }
        }
    }
}

/// 读取 `winc/readFile` 的 `range` 及读取的范围，未按范围读取时返回 `None`。
pub(super) fn range(params: &Json) -> Result<Option<Range>, Reason> {
    let bad = |field| Reason::BadParams {
        method: "winc/readFile",
        field,
    };
    match params.get("range") {
        None | Some(Json::Bool(false)) => return Ok(None),
        Some(Json::Bool(true)) if params.get("staged").is_none() => {}
        Some(_) => return Err(bad("range")),
    }
    let number =
        |field, min, max| messages::integer(params.get(field), min, max).ok_or_else(|| bad(field));
    Ok(Some(Range {
        offset: number("offset", 0.0, messages::MAX_INTEGER)?,
        length: number("length", 1.0, MAX_CHUNK as f64)? as usize,
    }))
}

/// 读取 `winc/writeFile` 的 `edits`：按起点排列、互不重叠的改动，须有保存凭据。
pub(super) fn patches(params: &Json, file: FileRef) -> Result<Request, Reason> {
    let bad = |field| Reason::BadParams {
        method: "winc/writeFile",
        field,
    };
    let others = ["text", "base64", "offset", "length"];
    if others.iter().any(|field| params.get(field).is_some()) {
        return Err(bad("edits"));
    }
    let token = save_token(params.get("saveToken").ok_or_else(|| bad("saveToken"))?)?;
    let list = (params.get("edits").and_then(Json::as_array)).ok_or_else(|| bad("edits"))?;
    let (mut end, mut bytes) = (0, 0);
    let edits = list.iter().map(|edit| {
        let number = |field| messages::integer(edit.get(field), 0.0, messages::MAX_INTEGER);
        let (offset, length) = (number("offset")?, number("length")?);
        let data = base64::decode(edit.get("base64")?.as_str()?)?;
        bytes += data.len();
        if offset < end || bytes > PLUGIN_TEXT_LIMIT {
            return None;
        }
        end = offset.checked_add(length)?;
        Some(fs::Patch {
            offset,
            length,
            data,
        })
    });
    let edits = edits
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| bad("edits"))?;
    Ok(Request::Host(HostRequest::File(
        file,
        FileOp::Patch(edits, token),
    )))
}

/// 待交付的范围读取。被取消、过期或因队列已满而丢弃的应答不能改变页面的保存依据。
#[derive(Debug)]
pub(super) struct Read {
    pub(super) base64: String,
    path: PathBuf,
    tab: Option<DocumentId>,
    disk: Option<DiskVersion>,
    before: Option<fs::Metadata>,
    seen: fs::Metadata,
    changed: bool,
    through: Option<u64>,
}

impl Read {
    /// 换版前先处理已入队的 `setDirty`，不能把无关消息当作修改。
    pub(super) fn waiting(&mut self, process: &Process) -> bool {
        self.tab.is_some()
            && self.before.is_some_and(|old| old != self.seen)
            && process.waiting_for_messages(&mut self.through)
    }

    /// 交付时再核对页面身份和修改状态。读取期间发生过保存或换版时，迟到的应答不能回退版本。
    pub(super) fn record(&mut self, app: &App, plugin: &str) -> Result<(), Failure> {
        let Some(disk) = &self.disk else {
            return Ok(());
        };
        let page = PageFile::read(app, plugin, &self.path, self.tab)?;
        if !page.disk.is_some_and(|current| Arc::ptr_eq(&current, disk)) {
            return Err(denied());
        }
        let mut version = disk.try_lock().map_err(|_| busy(1))?;
        self.changed = version.metadata().is_some_and(|old| *old != self.seen);
        let replace = self.changed
            && version.metadata() == self.before.as_ref()
            && self.tab.is_some_and(|tab| app.page_may_rebase(plugin, tab));
        if !version.record_read(Some(self.seen), replace) {
            return Err((CONFLICT, t!("plugin-page-conflict").to_owned()));
        }
        Ok(())
    }

    pub(super) fn json(self) -> Json {
        Json::object([
            ("base64", Json::String(self.base64)),
            ("length", Json::Number(self.seen.len as f64)),
            ("changed", Json::Bool(self.changed)),
        ])
    }
}

impl PageFile {
    /// 读取前记下页面版本，工作线程完成编码后交给界面线程核对。
    pub(super) fn range(
        self,
        path: PathBuf,
        range: Range,
        tab: Option<DocumentId>,
        access: &fs::FileAccess<'_>,
    ) -> Result<Payload, Failure> {
        let before = match &self.disk {
            Some(disk) => disk.try_lock().map_err(|_| busy(1))?.metadata().copied(),
            None => None,
        };
        let (data, seen) = access
            .read_range(&path, range.offset, range.length)
            .map_err(|error| self.failure(&path, &error, false))?;
        Ok(Payload::Range(Box::new(Read {
            base64: encode_base64(&data),
            path,
            tab,
            disk: self.disk,
            before,
            seen,
            changed: false,
            through: None,
        })))
    }

    /// 按已验证的保存请求绑定原文件。目标和原件各自使用所属工作区和主机的访问范围。
    pub(super) fn patch_source(
        &self,
        app: &App,
        plugin: &str,
        receipt: &Receipt,
    ) -> Result<Source, Failure> {
        let save = self.save.as_ref().ok_or_else(denied)?;
        let page = app
            .plugin_page(save.tab)
            .filter(|p| p.plugin == plugin && !p.detached())
            .ok_or_else(denied)?;
        let path = page.file.as_ref().ok_or_else(denied)?;
        Ok(Source {
            path: path.clone(),
            seen: save
                .basis
                .ok_or_else(|| (CONFLICT, t!("plugin-page-conflict").to_owned()))?,
            root: app.code_page_root(plugin, path),
            receipt: receipt.bind(Some(path))?,
        })
    }

    /// 以局部改动保存文件页面。
    pub(super) fn patch(
        &self,
        path: &Path,
        edits: &[fs::Patch],
        source: &Source,
        access: &fs::FileAccess<'_>,
    ) -> Result<Json, Failure> {
        let access = fs::FileAccess {
            cancelled: &|| (access.cancelled)() || !source.receipt.valid(),
            ..*access
        };
        self.complete(
            path,
            Some(Data::Patched(edits, source)),
            &access,
            self.order.as_deref(),
        )?;
        Ok(Json::object([("written", Json::Bool(true))]))
    }
}

impl App {
    /// 未处理的文件输入或仍在使用的快照依赖原版本。
    fn page_may_rebase(&self, plugin: &str, tab: DocumentId) -> bool {
        let Some(plugins) = self.plugins.as_ref() else {
            return false;
        };
        let code = &plugins.code;
        if code.running.get(plugin).is_some_and(|process| {
            process.staging(tab) || process.files.limit(|doc| doc == tab) != 0
        }) || code.staged.contains_key(&tab)
            || code
                .views
                .as_ref()
                .is_some_and(|views| views.barrier(tab).is_some())
        {
            return false;
        }
        if let Some(pending) = code.saving.iter().find(|p| p.tab == tab) {
            return pending.reverting(self);
        }
        self.editor.document(tab).is_some_and(|doc| !doc.is_dirty())
    }
}
