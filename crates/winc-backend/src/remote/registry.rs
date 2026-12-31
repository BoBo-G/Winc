//! 按目标登记远端连接、登录密钥路径和环境变量，跟踪连接状态并处理断开。

use super::*;

pub(super) static CONNECTION_EPOCH: AtomicU64 = AtomicU64::new(0);

/// 连接登记或状态变化的序号。
pub fn connection_epoch() -> u64 {
    CONNECTION_EPOCH.load(Ordering::Acquire)
}

/// 返回有效连接的序号及是否停滞。
pub fn connection_state(target: &Target) -> Option<(u64, bool)> {
    let all = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    let link = &all.as_ref()?.get(target)?.link;
    (!link.closed()).then(|| (link.serial, link.stalled.load(Ordering::Relaxed)))
}

/// 进程中已建立的连接，按连接目标登记。
pub(super) static CONNECTIONS: Mutex<Option<HashMap<Target, Arc<Connection>>>> = Mutex::new(None);

/// 正在建立的连接所用的 `ssh` 主机，每个 [`Connecting`] 一项。
static CONNECTING: Mutex<Vec<Target>> = Mutex::new(Vec::new());

/// 一次正在建立的连接，从登录之前持有到 [`register`] 之后：其间不结束它可能复用的 `ssh`。
#[derive(Debug)]
pub struct Connecting(Option<Target>);

impl Connecting {
    /// 记下开始建立到 `target` 的连接。
    pub fn begin(target: &Target) -> Self {
        let host = target.ssh_target();
        let mut all = CONNECTING.lock().unwrap_or_else(PoisonError::into_inner);
        all.extend(host.clone());
        Self(host)
    }
}

impl Drop for Connecting {
    fn drop(&mut self) {
        let mut all = CONNECTING.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = all.iter().position(|host| Some(host) == self.0.as_ref()) {
            all.swap_remove(at);
        }
    }
}

/// 是否正在建立经 `ssh` 主机 `host` 的连接。
pub(super) fn connecting_to(host: &Target) -> bool {
    let all = CONNECTING.lock().unwrap_or_else(PoisonError::into_inner);
    all.contains(host)
}

/// 登记到 `target` 的连接，此后该目标的虚拟路径经它访问；已有的连接被替换并断开，经它的
/// 端口转发随之停止。
/// 返回弱引用，供只属于这条连接的后台任务使用，不延长连接的寿命。
pub fn register(target: Target, connection: Connection) -> std::sync::Weak<Connection> {
    if let Some(host) = target.ssh_target() {
        let _ = connection.link.ssh_host.set(host);
    }
    let connection = Arc::new(connection);
    let registered = Arc::downgrade(&connection);
    let mut connections = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    // Unix 上同一 SSH 主机及其容器可能共用一条底层连接。只在登记时归组，
    // 读取时无需查表。断开的旧连接不能耗尽重连后的预算。
    if cfg!(unix)
        && let Some(host) = connection.link.ssh_host.get()
        && let Some(peer) = connections.iter().flatten().find_map(|(other, peer)| {
            (other != &target
                && peer.link.ssh_host.get() == Some(host)
                && !peer.link.closed()
                && !peer.link.stalled.load(Ordering::Relaxed))
            .then_some(peer)
        })
    {
        let _ = connection
            .link
            .reads
            .set(Arc::clone(peer.link.reads.get_or_init(Default::default)));
    }
    forward::stop_forwards(Some(&target));
    let replaced = connections
        .get_or_insert_with(HashMap::new)
        .insert(target, connection);
    CONNECTION_EPOCH.fetch_add(1, Ordering::Release);
    drop(connections);
    if let Some(replaced) = replaced {
        replaced.shutdown_in_background();
    }
    registered
}

/// 断开到 `target` 的连接并停止它的端口转发；没有连接时没有效果。
///
/// 不等待断开完成。正在进行的请求随后以 [`io::ErrorKind::BrokenPipe`] 结束，远端仍在运行的
/// 命令被强制结束。
pub fn disconnect(target: &Target) {
    disconnect_if(target, None);
}

/// 唤醒探测超时时，只断开仍登记在原处、且没有收到任何新帧的那条连接。
fn disconnect_if(target: &Target, timeout: Option<(&Arc<Connection>, Instant)>) {
    let mut connections = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((expected, heard)) = timeout {
        let current = connections.as_ref().and_then(|all| all.get(target));
        if current.is_none_or(|c| !Arc::ptr_eq(c, expected)) || *expected.link.lock_heard() != heard
        {
            return;
        }
    }
    forward::stop_forwards(Some(target));
    let removed = connections.as_mut().and_then(|all| all.remove(target));
    CONNECTION_EPOCH.fetch_add(1, Ordering::Release);
    drop(connections);
    if let Some(removed) = removed {
        removed.shutdown_in_background();
        if let Some((connection, _)) = timeout {
            connection.link.notify_closed();
        }
    }
}

/// 系统唤醒后在后台探测各个 SSH 连接，可在界面线程调用。多个窗口收到同一广播只探测一轮。
pub fn probe_after_resume() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if last.is_some_and(|start| start.elapsed() < PROBE) {
        return;
    }
    if thread::Builder::new().spawn(probe_ssh).is_ok() {
        *last = Some(Instant::now());
    }
}

/// 先向所有主机发出探测，共用一次等待，避免前一台主机无响应时耽误其他连接。
fn probe_ssh() {
    let hosts: Vec<_> = {
        let connections = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
        connections
            .iter()
            .flatten()
            .filter(|(target, _)| target.is_ssh())
            .map(|(target, connection)| (target.clone(), Arc::clone(connection)))
            .collect()
    };
    probe_hosts(hosts);
}

fn probe_hosts(hosts: Vec<(Target, Arc<Connection>)>) {
    let deadline = Instant::now() + PROBE;
    let probes: Vec<_> = hosts
        .into_iter()
        .filter_map(|(target, connection)| {
            let sent = Arc::new(std::sync::OnceLock::new());
            let (id, heard) = connection
                .link
                .ping_observed(deadline, Some(Arc::clone(&sent)))?;
            Some((target, connection, id, heard, sent))
        })
        .collect();
    if probes.is_empty() {
        return;
    }
    thread::sleep(deadline.saturating_duration_since(Instant::now()));
    // 在同一截止时间采样。队列阻塞、写失败或截止时间后才刷出的帧不能判定网络中断。
    let mut sent: Vec<_> = probes
        .into_iter()
        .filter_map(|(target, connection, id, heard, sent)| {
            let at = sent.get().copied().filter(|&at| at <= deadline);
            if let Some(at) = at {
                Some((at, target, connection, id, heard))
            } else {
                connection.link.forget(id);
                None
            }
        })
        .collect();
    // 每台主机从真正发出时起获得完整的应答时间，较早发出的不用等最后一台。
    sent.sort_by_key(|probe| probe.0);
    for (at, target, connection, id, heard) in sent {
        thread::sleep((at + PROBE).saturating_duration_since(Instant::now()));
        if connection.link.forget(id) {
            disconnect_if(&target, Some((&connection, heard)));
        }
    }
}

/// 断开全部连接；其余同 [`disconnect`]。
pub fn disconnect_all() {
    let mut connections = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    forward::stop_forwards(None);
    let removed = connections.take();
    CONNECTION_EPOCH.fetch_add(1, Ordering::Release);
    drop(connections);
    for connection in removed.into_iter().flat_map(HashMap::into_values) {
        connection.shutdown_in_background();
    }
}

/// 是否有到 `target` 的可用连接：已登记，且没有中断。
pub fn is_connected(target: &Target) -> bool {
    connection_to(target).is_some()
}

/// 返回到 `target` 的可用连接的弱引用，没有时返回 `None`。重新连接后得到的是另一个连接，记下的
/// 主机信息可以据此判断是否过期。
pub fn connection_to(target: &Target) -> Option<std::sync::Weak<Connection>> {
    let connections = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    (connections.as_ref())
        .and_then(|all| all.get(target))
        .filter(|connection| !connection.link.closed())
        .map(Arc::downgrade)
}

/// 是否到 `target` 的连接上有请求在等待，而对端已有 20 秒没有任何动静：网络多半已经
/// 停滞，`ssh` 还没有判定连接中断。连接仍然保留，对端恢复应答后随即为假。
pub fn is_stalled(target: &Target) -> bool {
    let connections = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    (connections.as_ref())
        .and_then(|all| all.get(target))
        .is_some_and(|connection| {
            !connection.link.closed() && connection.link.stalled.load(Ordering::Relaxed)
        })
}

/// 是否有保存已把内容全部发给 `target`，而 20 秒后仍没有结果：对端的磁盘多半没有响应。连接本身
/// 可能仍在应答其他请求，[`is_stalled`] 此时为假。保存有了结果后随即为假。
pub fn is_save_overdue(target: &Target) -> bool {
    let connections = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    (connections.as_ref())
        .and_then(|all| all.get(target))
        .is_some_and(|connection| {
            let waiting = connection.link.waiting.lock();
            waiting.unwrap_or_else(PoisonError::into_inner).overdue > 0
        })
}

/// 返回到 `target` 的连接至今发出的请求数；没有连接时为 0。
///
/// 每个请求要等一次网络往返，往返次数决定了延迟较高的连接上各项操作的快慢；用于测量和测试。
pub fn requests(target: &Target) -> u64 {
    let connections = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    (connections.as_ref())
        .and_then(|all| all.get(target))
        .map_or(0, |connection| connection.link.sent.load(Ordering::Relaxed))
}

/// 返回有可用连接的各个目标，按名字排序。
pub fn connected() -> Vec<Target> {
    let connections = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut targets: Vec<Target> = (connections.iter().flatten())
        .filter(|(_, connection)| !connection.link.closed())
        .map(|(target, _)| target.clone())
        .collect();
    targets.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    targets
}

/// 返回到 `target` 的连接。
///
/// # Errors
///
/// 当前线程不允许等待（见 [`forbid_blocking`]）时返回 [`io::ErrorKind::WouldBlock`]；没有到
/// 该目标的连接时返回 [`io::ErrorKind::NotConnected`]。
pub(crate) fn connection(target: &Target) -> io::Result<Arc<Connection>> {
    if BLOCKING_FORBIDDEN.get() {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    let connections = CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    (connections.as_ref())
        .and_then(|all| all.get(target))
        .cloned()
        .ok_or_else(|| unavailable(Unavailable::NotConnected))
}

/// 各个目标登录时使用的密钥文件，由 [`set_identity`] 登记。
static IDENTITIES: Mutex<Option<HashMap<Target, String>>> = Mutex::new(None);

/// 登记连接 `target` 时使用的密钥文件 `key`（`ssh -i`）；`None` 或空的路径去掉登记，由用户的
/// `ssh` 配置和 agent 决定。此后为该目标构造的 `ssh` 命令都带上它。
///
/// 路径原样交给 `ssh`，其中开头的 `~` 由 `ssh` 展开；这里不读取文件。
pub fn set_identity(target: &Target, key: Option<&str>) {
    let mut keys = IDENTITIES.lock().unwrap_or_else(PoisonError::into_inner);
    let keys = keys.get_or_insert_default();
    match key.filter(|key| !key.is_empty()) {
        Some(key) => keys.insert(target.clone(), key.to_owned()),
        None => keys.remove(target),
    };
}

/// 返回为 `target` 登记的密钥文件（见 [`set_identity`]）。
pub fn identity(target: &Target) -> Option<String> {
    let keys = IDENTITIES.lock().unwrap_or_else(PoisonError::into_inner);
    keys.as_ref()?.get(target).cloned()
}

/// 各个目标上用户设置的环境变量（变量名和值）。
type Envs = HashMap<Target, Vec<(String, String)>>;

/// 远端环境变量登记表：所有主机共享的默认变量，以及按主机覆盖的变量。
#[derive(Default)]
struct EnvRegistry {
    default: Vec<(String, String)>,
    hosts: Envs,
}

/// 远端环境变量，由 [`set_default_env`] 和 [`set_envs`] 登记。
static ENVS: Mutex<Option<EnvRegistry>> = Mutex::new(None);

/// [`env()`] 给出的 `PATH` 的值中代表那台主机上原有 `PATH` 的写法，由使用的一方展开。
pub const PATH_REFERENCE: &str = "$PATH";

/// 改为登记所有远端主机共享的默认环境变量（变量名和值），此前的默认登记全部去掉。
pub fn set_default_env(env: impl IntoIterator<Item = (String, String)>) {
    let mut guard = ENVS.lock().unwrap_or_else(PoisonError::into_inner);
    guard.get_or_insert_with(EnvRegistry::default).default = env.into_iter().collect();
}

/// 改为登记 `envs` 中各个目标的环境变量（变量名和值），此前的按主机登记全部去掉。
///
/// 这里只保存，不加到命令上：启动用户工具（语言服务器、格式化工具、`git`、终端）的一方取得
/// 它们（见 [`env()`]）再设置，本程序自己在远端运行的命令不受影响。
pub fn set_envs(envs: impl IntoIterator<Item = (Target, Vec<(String, String)>)>) {
    let envs: HashMap<_, _> = envs
        .into_iter()
        .filter(|(_, env)| !env.is_empty())
        .collect();
    let mut guard = ENVS.lock().unwrap_or_else(PoisonError::into_inner);
    guard.get_or_insert_with(EnvRegistry::default).hosts = envs;
}

/// 返回为 `target` 生效的环境变量（全局默认与单主机覆盖合并，同名以单主机为准），没有登记时为空。
/// 值原样返回，`PATH` 中的 [`PATH_REFERENCE`] 没有展开。
pub fn env(target: &Target) -> Vec<(String, String)> {
    let guard = ENVS.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(reg) = guard.as_ref() else {
        return Vec::new();
    };
    let mut out = reg.default.clone();
    if let Some(host) = reg.hosts.get(target) {
        for (key, value) in host {
            if let Some(existing) = out.iter_mut().find(|(k, _)| k == key) {
                existing.1.clone_from(value);
            } else {
                out.push((key.clone(), value.clone()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
