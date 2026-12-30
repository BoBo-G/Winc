//! 由远端服务进程按工作区的忽略规则列出路径。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use winc_backend::remote::with_listing;
use winc_search::Probe;
use winc_search::host::{self, Listing};

/// 由远端的服务进程查看根目录 `root` 下的各个路径（见 [`winc_search::probe`]），一次往返；任务
/// 被取消、无法启动或连接中断时返回 `None`。
///
/// 返回各个路径的结果和收录的层数。给出 `limit` 时只查看一个目录，文件超过 `limit` 个时由远端
/// 按层截断（见 [`Listing::limit`]），层数由远端定下。
pub(super) fn probe_remote(
    root: &Path,
    paths: &[String],
    layers: Option<usize>,
    limit: Option<usize>,
    cancel: &AtomicBool,
) -> Option<(Vec<Probe>, Option<usize>)> {
    let at = winc_backend::locate(root)?;
    let listing = Listing {
        root: at.path,
        paths: paths.to_vec(),
        layers,
        limit,
        exclude: host::Exclusion::of(root),
    };
    run_listing(root, listing, cancel)
}

/// 完整枚举与增量探测共用协议。提交时的规则快照随请求发送，读到大目录的首条结果前也能终止。
pub(super) fn run_listing(
    root: &Path,
    listing: Listing,
    cancel: &AtomicBool,
) -> Option<(Vec<Probe>, Option<usize>)> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let full = listing.limit.is_some() || listing.paths.iter().any(String::is_empty);
    with_listing(root, listing.encode(), full, cancel, |reader| {
        let mut input = std::io::BufReader::new(reader);
        let mut found = Vec::with_capacity(listing.paths.len());
        while found.len() < listing.paths.len() {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            found.push(host::read_probe(&mut input).ok()??);
        }
        let layers = match listing.limit {
            Some(_) => host::read_layers(&mut input).ok()?,
            None => listing.layers,
        };
        Some((found, layers))
    })
    .ok()?
}
