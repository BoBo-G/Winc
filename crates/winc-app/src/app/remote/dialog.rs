//! 远端连接对话框：校验主机、端口和密钥文件，提交连接，在询问和选择目录时让出对话框。

use std::path::Path;

use winc_backend::Target;
use winc_backend::remote::Stage;
use winc_i18n::t;
use winc_layout::DialogPart;

use super::{After, CONNECTING, key_exists, key_text, parse_port};
use crate::app::animation::Card;
use crate::app::git::form::{FormDialog, FormKind, FormPlan};
use crate::app::workspace::picker::home_dir;
use crate::app::{App, TextField};

/// 密钥回填、提交和恢复对话框时，按同一规则识别连接目标。
fn dialog_target(host: &str, port: &str) -> Option<Target> {
    Target::with_port(host, parse_port(port).ok()?)
}

impl App {
    /// 连接主机 `host`（项目名菜单中列出的主机），连接后在面板中浏览其上的目录。
    pub(in crate::app) fn browse_remote_host(&mut self, host: &str) {
        self.remote.dialog_after = After::Browse;
        self.open_connect_dialog(host, "", true);
    }

    /// 打开连接远端主机的对话框，填好主机 `host` 和端口 `port`（可以为空）；`start` 为真且
    /// 填写的内容有效时立即开始连接。
    ///
    /// 连接期间对话框一直在：按钮显示「正在连接…」，失败的原因写在对话框里，改了再连；成功
    /// 后进入选择目录的面板。取消回到主机面板。
    pub(in crate::app) fn open_connect_dialog(&mut self, host: &str, port: &str, start: bool) {
        self.remote.form = Some((host.to_owned(), port.to_owned()));
        // 已有的对话框（例如上一次的）由这一个替换，不算用户取消。
        if matches!(
            self.overlays.form_dialog.as_ref().map(|d| &d.kind),
            Some(FormKind::Connect)
        ) {
            self.remote.stepping = true;
            self.close_form_dialog();
        }
        let mut name = TextField::default();
        name.insert(host);
        self.show_form_dialog(FormKind::Connect, name, DialogPart::Branch);
        // 为这台主机指定过的密钥文件。
        let key = dialog_target(host, port)
            .and_then(|target| self.state.remote_key(target.as_str()))
            .unwrap_or_default()
            .to_owned();
        if let Some(dialog) = &mut self.overlays.form_dialog {
            dialog.second = TextField::with_filter(|c| c.is_ascii_digit());
            dialog.second.insert(port);
            dialog.third.insert(&key);
        }
        if start {
            self.submit_form_dialog();
        }
    }

    /// 连接对话框按当前填写的内容能不能连接，以及主按钮上的字。
    pub(in crate::app) fn connect_plan(&self, dialog: &FormDialog) -> FormPlan {
        let (host, port) = (dialog.name.text().trim(), dialog.second.text().trim());
        let key = dialog.third.text().trim();
        let (problem, problem_in) = if dialog.running.is_some() {
            // 提交前已验证过，旋转图标每帧重绘时不再访问密钥文件。
            (None, None)
        } else if !host.is_empty() && Target::with_port(host, None).is_none() {
            (Some(t!("workspace-remote-dialog-invalid-host")), None)
        } else if parse_port(port).is_err() {
            (
                Some(t!("workspace-remote-dialog-invalid-port")),
                Some(DialogPart::Second),
            )
        } else if !key.is_empty() && !key_exists(key) {
            // `ssh` 对不存在的密钥文件只是跳过，随后的失败看不出原因：在这里先说明。
            (
                Some(t!("workspace-remote-dialog-missing-key")),
                Some(DialogPart::Third),
            )
        } else {
            (None, None)
        };
        FormPlan {
            enabled: dialog.running.is_none() && !host.is_empty() && problem.is_none(),
            problem: problem.map(str::to_owned),
            problem_in,
            confirm: match (dialog.running, self.remote.progress.map(|(stage, _)| stage)) {
                (None, _) => t!("workspace-remote-dialog-connect"),
                (Some(_), None) => t!("workspace-remote-dialog-connecting"),
                (Some(_), Some(Stage::Checking)) => t!("workspace-remote-dialog-checking"),
                (Some(_), Some(Stage::Fetching)) => t!("workspace-remote-dialog-preparing"),
                (Some(_), Some(Stage::Uploading)) => t!("workspace-remote-dialog-installing"),
                (Some(_), Some(Stage::Starting)) => t!("workspace-remote-dialog-starting"),
            },
            base: String::new(),
            base_enabled: false,
            dir: None,
        }
    }

    /// 提交连接对话框：开始连接，对话框留着显示进度。
    pub(in crate::app) fn submit_connect(&mut self) {
        let Some(dialog) = &mut self.overlays.form_dialog else {
            return;
        };
        let (host, port, key) = (
            dialog.name.text().trim().to_owned(),
            dialog.second.text().trim().to_owned(),
            dialog.third.text().trim().to_owned(),
        );
        let Some(target) = dialog_target(&host, &port) else {
            return;
        };
        // 同时只进行一次连接：没有开始的连接不显示为「正在连接」。
        if let Some(busy) = &self.remote.connecting {
            let message = self.remote.connection_message(busy);
            dialog.error = Some(message);
            self.request_redraw();
            return;
        }
        dialog.running = Some(CONNECTING);
        dialog.error = None;
        // 密钥文件按主机记下：此后经最近的目录、重新连接和终端登录这台主机时都用它。
        if self.state.remote_key(target.as_str()).unwrap_or_default() != key {
            let host = target.clone();
            self.update_state(move |state| state.set_remote_key(host.as_str(), &key));
        }
        self.remote.form = Some((host, port));
        self.remote_open(target, String::new(), self.remote.dialog_after);
        self.request_redraw();
    }

    /// 在系统的面板中选好了密钥文件：填进连接对话框的密钥一行，焦点移到那里。
    pub(in crate::app) fn key_file_picked(&mut self, path: &Path) {
        let text = key_text(path, home_dir().as_deref());
        let dialog =
            (self.overlays.form_dialog.as_mut()).filter(|d| matches!(d.kind, FormKind::Connect));
        if let Some(dialog) = dialog {
            dialog.third.set_text("");
            dialog.third.insert(&text);
            dialog.focus = DialogPart::Third;
            dialog.error = None;
        }
        self.request_redraw();
    }

    /// 连接对话框即将被程序关闭（进入下一步、让位给询问）：这次关闭不算用户取消。
    pub(in crate::app) fn connect_dialog_steps_aside(&mut self) {
        let shown = self
            .overlays
            .form_dialog
            .as_ref()
            .map(|dialog| &dialog.kind);
        self.remote.stepping = matches!(shown, Some(FormKind::Connect));
    }

    /// 连接对话框关闭时调用。用户取消（关闭按钮、`Esc`、「取消」）时中止它的主机正在进行的连接，
    /// 回到主机面板。程序自己关闭时不做任何事。
    pub(in crate::app) fn connect_dialog_closed(&mut self) {
        if std::mem::take(&mut self.remote.stepping) {
            return;
        }
        if self.dialog_connecting() {
            self.cancel_remote();
        }
        self.remote.form = None;
        match self.remote.dialog_after {
            After::Terminal => self.open_terminal_host_picker(),
            _ => self.open_remote_picker(),
        }
    }

    /// 询问答复之后回到连接对话框：它的主机仍在连接时按「正在连接」显示。
    pub(in crate::app) fn restore_connect_dialog(&mut self) {
        let Some((host, port)) = self.remote.form.clone() else {
            return;
        };
        if self.remote.connecting.is_none() {
            return;
        }
        let running = self.dialog_connecting().then_some(CONNECTING);
        self.open_connect_dialog(&host, &port, false);
        if let Some(dialog) = &mut self.overlays.form_dialog {
            dialog.running = running;
        }
        self.turn_card(Card::Dialog);
    }

    /// 连接对话框填写的主机是否是 `target`。
    pub(super) fn dialog_is_for(&self, target: &Target) -> bool {
        self.remote
            .form
            .as_ref()
            .is_some_and(|(host, port)| dialog_target(host, port).as_ref() == Some(target))
    }

    /// 正在进行的连接是否是连接对话框的那一个。
    fn dialog_connecting(&self) -> bool {
        let connecting = self.remote.connecting.as_ref();
        connecting.is_some_and(|target| self.dialog_is_for(target))
    }

    /// 到 `target` 的连接结束时调用：另一台主机的连接对话框为它的询问让位后还没有恢复时，重新
    /// 显示。已有别的对话框时不再恢复。
    pub(super) fn return_connect_dialog(&mut self, target: &Target) {
        if self.dialog_is_for(target) {
            return;
        }
        let Some((host, port)) = self.remote.form.clone() else {
            return;
        };
        match &self.overlays.form_dialog {
            Some(dialog) if matches!(dialog.kind, FormKind::Connect) => {}
            Some(_) => self.remote.form = None,
            None => self.open_connect_dialog(&host, &port, false),
        }
    }

    /// 结束连接对话框，不触发用户取消时的操作。
    pub(super) fn finish_connect_dialog(&mut self) {
        self.remote.form = None;
        self.connect_dialog_steps_aside();
        if self.remote.stepping {
            self.close_form_dialog();
        }
    }
}
