//! 连接的读取预算与逐帧写入次序。调用线程自己等待，不增加调度线程，不改变协议。

use std::collections::VecDeque;
use std::sync::Condvar;

use super::*;

thread_local! {
    static WINDOW: Cell<Option<u32>> = const { Cell::new(None) };
}

/// 当前任务所属的窗口。把同一次读取分给其他线程时，显式把这个编号带给它们。
pub fn read_window() -> Option<u32> {
    WINDOW.get()
}

/// 在任务期间按进程内的窗口编号排队读取。任务结束或展开栈后恢复，线程池复用时不串到下一项。
/// 不属于某个窗口的读取按连接归组。编号只用于客户端调度，不传给服务端。
pub fn with_read_window<R>(window: Option<u32>, work: impl FnOnce() -> R) -> R {
    struct Restore(Option<u32>);
    impl Drop for Restore {
        fn drop(&mut self) {
            WINDOW.set(self.0);
        }
    }
    let _restore = Restore(WINDOW.replace(window));
    work()
}

/// 短页与普通首段各有独立的空间，避免镜像连续预读时点开的文件和可见页排在它后面。
pub(super) const SHORT: u32 = 64 << 10;

/// 只对成功应答预留封装空间，与 OPEN 和 BATCH 给路径、两次元数据和字段长度
/// 预留的 4 KiB 一致。分段传输按来源归类，即使最后一段很短也不挤占交互队列。
pub(super) fn bulk_frame(code: u8, len: usize) -> bool {
    match code {
        kind::SAVE_DATA | kind::PART => true,
        kind::OK => len > SHORT as usize + (4 << 10),
        _ => len > SHORT as usize,
    }
}

#[derive(Default)]
pub(super) struct Reads {
    pages: Lane,
    opens: Lane,
    body: Lane,
    listings: Lane,
    probes: Lane,
}

#[derive(Default)]
struct Lane {
    state: Mutex<Budget>,
    changed: Condvar,
}

#[derive(Default)]
struct Budget {
    used: u32,
    next: u64,
    last: Option<Owner>,
    queue: VecDeque<Group>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Window(u32),
    Connection(u64),
}

struct Group {
    owner: Owner,
    tickets: VecDeque<u64>,
}

impl Budget {
    fn enqueue(&mut self, owner: Owner) -> u64 {
        let ticket = self.next;
        self.next = ticket.wrapping_add(1);
        if let Some(group) = self.queue.iter_mut().find(|g| g.owner == owner) {
            group.tickets.push_back(ticket);
        } else {
            let group = Group {
                owner,
                tickets: VecDeque::from([ticket]),
            };
            // 上一窗口独占了额度又在等下一块时，把下一次机会让给刚加入的窗口。
            if self.queue.len() == 1 && self.last == Some(self.queue[0].owner) {
                self.queue.push_front(group);
            } else {
                self.queue.push_back(group);
            }
        }
        ticket
    }

    /// 同一窗口按提交次序，每次准入一项后把尚有等待的窗口转到队尾。
    /// 队首的额度不足时为它等齐，避免小请求不断插队。无竞争时不分配队列。
    fn take(&mut self, owner: Owner, ticket: Option<u64>, charge: u32, limit: u32) -> bool {
        if self.used + charge > limit
            || self.queue.front().and_then(|g| g.tickets.front().copied()) != ticket
        {
            return false;
        }
        if let Some(mut group) = self.queue.pop_front() {
            group.tickets.pop_front();
            if !group.tickets.is_empty() {
                self.queue.push_back(group);
            }
        }
        self.last = Some(owner);
        self.used += charge;
        true
    }

    fn cancel(&mut self, owner: Owner, ticket: u64) {
        if let Some(i) = self.queue.iter().position(|g| g.owner == owner) {
            let tickets = &mut self.queue[i].tickets;
            tickets.retain(|&t| t != ticket);
            if tickets.is_empty() {
                self.queue.remove(i);
            }
        }
    }

    #[cfg(test)]
    fn pending(&self) -> usize {
        self.queue.iter().map(|g| g.tickets.len()).sum()
    }
}

pub(super) struct Slot<'a> {
    lane: &'a Lane,
    charge: u32,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut state = self
            .lane
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.used -= self.charge;
        if !state.queue.is_empty() {
            self.lane.changed.notify_all();
        }
    }
}

impl Reads {
    /// 断连的请求要退出，但共用 SSH 的其他连接仍能读取。与等待使用同一把锁以免漏唤醒。
    pub(super) fn wake(&self) {
        for lane in [
            &self.pages,
            &self.opens,
            &self.body,
            &self.listings,
            &self.probes,
        ] {
            let _guard = lane.state.lock().unwrap_or_else(PoisonError::into_inner);
            lane.changed.notify_all();
        }
    }

    /// 同时枚举不同根时平分一个命令的预读量。正文或可见页尚未取回时，每条流
    /// 留一页继续前进。只在归还输出额度时查看，普通读取不增加加锁开销。
    pub(super) fn listing_window(&self) -> usize {
        let busy = |lane: &Lane| {
            let state = lane.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.used != 0 || !state.queue.is_empty()
        };
        if [&self.pages, &self.opens, &self.body].into_iter().any(busy) {
            return SHORT as usize;
        }
        let count = |lane: &Lane| {
            lane.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .used
        };
        let streams = count(&self.listings) + count(&self.probes);
        wire::WINDOW / streams.max(1) as usize
    }
}

impl Link {
    /// 按请求的最大回包正文计费，持有到调用方消费完或放弃应答。正文沿用单文件
    /// 四个 1 MiB 预读的窗口，中等请求至少占 256 KiB，防止小请求堆出过多并发。
    /// 先排队再登记请求，等待额度不会误触发无响应探测。
    pub(super) fn admit_read(
        &self,
        len: u32,
        open: bool,
        deadline: Option<Instant>,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> io::Result<Slot<'_>> {
        let reads = self.reads.get_or_init(Default::default);
        let len = len.min(MAX_READ);
        let (lane, charge, limit) = if len <= SHORT {
            (&reads.pages, SHORT, 4 * SHORT)
        } else if open {
            (&reads.opens, len.max(MAX_READ / 2), 2 * MAX_READ)
        } else {
            (&reads.body, len.max(MAX_READ / 4), 4 * MAX_READ)
        };
        self.admit_lane(lane, charge, limit, deadline, cancelled)
    }

    /// 两个独立根可并行扫描，另留两个名额处理增量。排队发生在发出 EXEC 之前，
    /// 不在远端堆积待运行的进程。四条流各一页时合计仍为一个普通命令的额度。
    pub(super) fn admit_listing(
        &self,
        full: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Slot<'_>> {
        let reads = self.reads.get_or_init(Default::default);
        let lane = if full { &reads.listings } else { &reads.probes };
        self.admit_lane(lane, 1, 2, None, Some(cancelled))
    }

    fn admit_lane<'a>(
        &self,
        lane: &'a Lane,
        charge: u32,
        limit: u32,
        deadline: Option<Instant>,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> io::Result<Slot<'a>> {
        let owner = read_window().map_or(Owner::Connection(self.serial), Owner::Window);
        let mut ticket = None;
        loop {
            // 取消回调由调用方提供，不带着共享锁执行。
            let stopped = cancelled.is_some_and(|check| check());
            let mut state = lane.state.lock().unwrap_or_else(PoisonError::into_inner);
            let left = deadline.map(|until| until.saturating_duration_since(Instant::now()));
            let error = if self.closed() {
                Some(unavailable(Unavailable::Lost))
            } else if stopped {
                Some(io::ErrorKind::Interrupted.into())
            } else if left == Some(Duration::ZERO) {
                Some(io::ErrorKind::TimedOut.into())
            } else {
                None
            };
            if let Some(error) = error {
                if let Some(id) = ticket {
                    state.cancel(owner, id);
                    lane.changed.notify_all();
                }
                return Err(error);
            }
            if state.take(owner, ticket, charge, limit) {
                if !state.queue.is_empty() {
                    lane.changed.notify_all();
                }
                return Ok(Slot { lane, charge });
            }
            if ticket.is_none() {
                // 新窗口可能排到刚刚独占额度的窗口之前，先重新检查再休眠。
                ticket = Some(state.enqueue(owner));
                continue;
            }
            if cancelled.is_some() || left.is_some() {
                let poll = Duration::from_millis(25);
                drop(
                    lane.changed
                        .wait_timeout(state, left.unwrap_or(poll).min(poll))
                        .unwrap_or_else(PoisonError::into_inner),
                );
            } else {
                drop(
                    lane.changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner),
                );
            }
        }
    }
}

/// 有批量数据排队时，连续写出至多八个交互帧就让出一帧。两队内部各自按到达顺序。
const BURST: u8 = 8;

#[derive(Default)]
pub(super) struct Turns {
    state: Mutex<Order>,
    changed: Condvar,
}

#[derive(Default)]
struct Order {
    next: [u64; 2],
    head: [u64; 2],
    busy: bool,
    burst: u8,
}

pub(super) struct Turn<'a>(&'a Turns);

impl Turns {
    pub(super) fn acquire(&self, bulk: bool) -> Turn<'_> {
        let lane = usize::from(bulk);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let ticket = state.next[lane];
        state.next[lane] = ticket.wrapping_add(1);
        let mut state = self
            .changed
            .wait_while(state, |s| {
                let other = s.next[1 - lane] != s.head[1 - lane];
                s.busy || s.head[lane] != ticket || (other && bulk != (s.burst == BURST))
            })
            .unwrap_or_else(PoisonError::into_inner);
        state.busy = true;
        state.head[lane] = ticket.wrapping_add(1);
        state.burst = if !bulk && state.next[1] != state.head[1] {
            state.burst + 1
        } else {
            0
        };
        Turn(self)
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.busy = false;
        if state.head != state.next {
            self.0.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests;
