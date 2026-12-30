//! 在真正发布后切断回环连接，分别检查丢失回执和丢失镜像时的提示、正文与重试。

use super::*;
use std::io::{self, Write};

/// 仅在目标已经换成新内容时断开应答方向。可选让发布回执先通过。
struct Disconnect {
    output: Option<io::PipeWriter>,
    file: PathBuf,
    original_len: u64,
    acknowledge: bool,
}

impl Write for Disconnect {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if !self.acknowledge && std::fs::metadata(&self.file)?.len() != self.original_len {
            self.output.take();
        }
        self.output
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .flush()?;
        if self.acknowledge && std::fs::metadata(&self.file)?.len() != self.original_len {
            self.output.take();
        }
        Ok(())
    }
}

#[test]
fn remote_save_does_not_replay_after_loss_of_acknowledgement_or_mirror() {
    let _connections = remote_test();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("notes.txt");
    for acknowledge in [false, true] {
        let lines = if acknowledge { 1 << 19 } else { 1 };
        let original = "0123456789abcdef0123456789abcdef\n".repeat(lines);
        std::fs::write(&path, &original).unwrap();
        let target = winc_backend::Target::new("save-interrupted").unwrap();
        let far = winc_backend::virtual_path(&target, path.as_os_str().as_bytes());
        let (requests, output) = io::pipe().unwrap();
        let (input, replies) = io::pipe().unwrap();
        let disconnect = Disconnect {
            output: Some(replies),
            file: path.clone(),
            original_len: original.len() as u64,
            acknowledge,
        };
        std::thread::spawn(move || {
            let _ = remote::serve(requests, disconnect);
        });
        remote::register(
            target.clone(),
            remote::Connection::over(input, output).unwrap(),
        );
        let mut app = blank_app(false);
        app.config.remote_enabled = Some(true);
        app.config.auto_save = Some(winc_config::AutoSave::OnFocusChange);
        app.open_path(&far);
        let doc = app.editor.active_mut().unwrap();
        let id = doc.id;
        assert_eq!(doc.is_large(), acknowledge);
        doc.execute(Command::Insert("one ".into()), 10, 4);
        let job = doc.begin_save().unwrap().unwrap();
        doc.execute(Command::Insert("two ".into()), 10, 4);
        app.disk.saves.again.insert(id, false);
        app.save_in_background(id, job, true);
        let notice = app.notices.take_text().unwrap();
        let expected = if acknowledge {
            "已写入远端，但无法更新本地副本"
        } else {
            "是否已写入远端"
        };
        assert!(
            notice.contains(expected) && notice.contains("notes.txt"),
            "{notice}"
        );
        assert!(!app.disk.saves.again.contains_key(&id));
        let doc = app.editor.active().unwrap();
        assert!(doc.is_dirty() && doc.in_conflict() && !doc.can_save_quietly());
        assert_eq!(doc.text_range(0, 9).unwrap(), "one two 0");
        remote::register(target.clone(), loopback_connection());
        let reconnected = remote::requests(&target);
        app.auto_save(&[id]);
        assert_eq!(remote::requests(&target), reconnected);
        let saved = std::fs::read(&path).unwrap();
        assert_eq!(&saved[..4], b"one ");
        assert_eq!(&saved[4..], original.as_bytes());
        let doc = app.editor.active_mut().unwrap();
        doc.execute(Command::Undo, 10, 4);
        assert!(doc.is_dirty());
        assert_eq!(doc.text_range(0, 5).unwrap(), "one 0");
        doc.execute(Command::Undo, 10, 4);
        assert!(doc.is_dirty());
        assert_eq!(doc.text_range(0, 5).unwrap(), "01234");
        remote::disconnect(&target);
    }
}
