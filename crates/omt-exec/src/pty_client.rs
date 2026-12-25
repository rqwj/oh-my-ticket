//! KTD2/KTD15：桌面端的 PTY 协议客户端。`omt_exec::pty_host`（shim 内）是
//! 服务端；本模块连接 `<rt>/pty/<hash>.sock`，完成 Hello 握手后把 PTY 字节
//! 与控制事件经回调上抛（桌面端再转成 Tauri Channel 消息），输入与 resize
//! 经共享写端下发。
//!
//! 语义对齐 R13/R28：
//! - socket 存在但连不上（ECONNREFUSED）= **stale**（shim 已死）；
//! - 服务端 Hello 的 proto 版本不匹配 = **incompatible**（升级后）——两者都
//!   结构化上抛，供前端进入恢复流程；
//! - 前向队列有界（1 MiB）：webview 消费停滞时丢弃积压、向 shim 发
//!   SnapshotRequest 改走快照，内存不持续增长（KTD15）。

use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::pty_proto::{
    self, decode_hello_server, encode_hello_client, encode_resize, FrameType, HelloClient, Resize,
};

/// 前向队列的积压上限（KTD15：超过即丢弃积压、请求快照）。
pub const FORWARD_QUEUE_LIMIT: usize = 1024 * 1024;
/// F-TERM-30：credit/ack 水位——未确认字节超过 1 MiB 即丢 Data 换快照。
pub const ACK_WATERMARK: u64 = 1024 * 1024;
/// F-TERM-71：低水位——溢出只在 ack 把在途压到低水位以下才解除（不在
/// SnapshotEnd 清零账本：那会让每个「溢出→快照」周期重新放行 1 MiB，
/// 前端卡死时内存仍无界）。
pub const ACK_LOW_WATERMARK: u64 = ACK_WATERMARK / 2;
/// 服务端 Hello 的等待上限。
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// 输入、控制和快照请求共享写端；宿主不再读时不能卡住后续停止请求。
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachFailure {
    /// 协议不兼容（升级后旧 shim）——R13 恢复流程入口之一。
    Incompatible {
        server_proto: u32,
    },
    /// socket 在但 shim 已死（connect ECONNREFUSED / 文件悬空）。
    Stale,
    Io(String),
}

impl AttachFailure {
    pub fn message(&self) -> String {
        match self {
            AttachFailure::Incompatible { server_proto } => format!(
                "exec-shim 协议版本不兼容（服务端 v{server_proto}，本端 v{}）",
                pty_proto::PROTO_VERSION
            ),
            AttachFailure::Stale => "exec-shim 已不在运行（socket 悬空）".into(),
            AttachFailure::Io(detail) => format!("attach 失败：{detail}"),
        }
    }
}

/// 上抛给宿主面（桌面端命令层）的事件。
#[derive(Debug)]
pub enum ClientEvent {
    /// 连接建立、回放起点确定——**恒为第一个事件**（F-TERM-51：此前桌面层
    /// 在 attach 返回后才补发 hello，回放字节可能已先行）。
    Hello {
        offset: u64,
    },
    /// 桌面 sink 注入代号后的 Hello（F-TERM-87：协议层透传，pty_client
    /// 自身不产生——terminal.rs 把 Hello 换写成这个形态）。
    HelloWithGeneration {
        offset: u64,
        generation: u64,
    },
    /// PTY 字节（含快照内容——快照边界由 SnapshotBegin/End 事件包裹）。
    Data(Vec<u8>),
    /// 增量回放结束、实时流开始（F-TERM-37：回放期间前端暂停输入转发）。
    ReplayEnd,
    SnapshotBegin,
    SnapshotEnd {
        offset: u64,
    },
    /// harness 终态。
    Exit {
        code: Option<i32>,
        kill_reason: Option<String>,
    },
    /// 另一客户端接管了连接（不自动重连）。
    Evicted,
    /// 距时长上限的预警（R31；宿主端 U10 发出）。
    CapWarning {
        remain_sec: u64,
    },
}

/// 连接建立后持有的共享写端（输入 / resize / 快照请求）。
#[derive(Debug)]
pub struct PtyClient {
    writer: Mutex<Option<UnixStream>>,
    /// 宿主端宣布的最新偏移（Hello / SnapshotEnd 更新；Data 前进）——重连时
    /// 作为 lastOffset 带回。
    offset: AtomicU64,
    alive: AtomicBool,
    /// F-TERM-30 credit/ack 背压：Tauri Channel 非阻塞，后端队列在生产线程
    /// 即刻排干——`sent - acked` 超过水位（1 MiB）时丢弃 Data 帧并向宿主
    /// 请求快照，快照结束后重新对齐。
    sent: AtomicU64,
    acked: AtomicU64,
    /// F-TERM-99：背压相位合成的**单状态原子**——三个独立布尔（overflow /
    /// resync / snapshot_requested）的任何交错组合都有非法窗口（先置后清
    /// 的两相窗口、跨快照往返的迟到置位会让实时流永久卡死）。相位机：
    /// `Normal`（正常转发）→ `Overflow`（丢 Data；进入时请求一次快照）→
    /// ack 低水位时 CAS `Overflow→Resync`（赢家请求重对齐快照）→ 收到
    /// 重对齐快照的 End 时 CAS `Resync→Normal`。所有迁移都 CAS——并发
    /// ack / 迟到 End 至多让某次请求白做，不会停在无快照将来清的相位。
    phase: AtomicBackpressurePhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackpressurePhase {
    /// 正常转发。
    Normal,
    /// 在途超水位：丢弃实时 Data。进入时请求一份溢出快照（只此一次）。
    Overflow,
    /// 溢出已由 ack 解除、等待重对齐快照落地：仍丢弃实时 Data，直到收到
    /// 重对齐快照的 End（F-TERM-86：屏幕状态由新快照补齐，不留缺口）。
    Resync,
}

impl BackpressurePhase {
    fn as_u8(self) -> u8 {
        match self {
            BackpressurePhase::Normal => 0,
            BackpressurePhase::Overflow => 1,
            BackpressurePhase::Resync => 2,
        }
    }
    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => BackpressurePhase::Overflow,
            2 => BackpressurePhase::Resync,
            _ => BackpressurePhase::Normal,
        }
    }
}

/// 相位原语：u8 打包 + compare_exchange（AcqRel——相位迁移与 sent/acked
/// 的 Release/Acquire 序对齐）。
#[derive(Debug, Default)]
struct AtomicBackpressurePhase {
    raw: AtomicU8,
}

// F-TERM-102(1) 强制交错位：本线程下一次相位访问（load 读到值之后 / cas
// 交换之前）先跑这个钩子——模拟「读到相位后被挂起，别的线程跑完整个快照
// 往返」。只对设置它的线程生效；钩子取出后才调用，钩子内的相位访问不重入。
#[cfg(test)]
type PhaseStallHook = Box<dyn FnOnce(&AtomicBackpressurePhase)>;
#[cfg(test)]
thread_local! {
    static PHASE_STALL_HOOK: std::cell::RefCell<Option<PhaseStallHook>> =
        const { std::cell::RefCell::new(None) };
}

impl AtomicBackpressurePhase {
    fn new() -> Self {
        AtomicBackpressurePhase::default()
    }
    #[cfg(test)]
    fn stall_point(&self) {
        if let Some(hook) = PHASE_STALL_HOOK.with(|slot| slot.borrow_mut().take()) {
            hook(self);
        }
    }
    #[cfg(not(test))]
    #[inline(always)]
    fn stall_point(&self) {}
    fn load(&self) -> BackpressurePhase {
        let phase = BackpressurePhase::from_u8(self.raw.load(Ordering::Acquire));
        self.stall_point();
        phase
    }
    /// CAS 迁移；成功返回 true（失败时调用方需要的话自行重读）。
    fn cas(&self, from: BackpressurePhase, to: BackpressurePhase) -> bool {
        self.stall_point();
        self.raw
            .compare_exchange(
                from.as_u8(),
                to.as_u8(),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

impl PtyClient {
    pub fn offset(&self) -> u64 {
        self.offset.load(Ordering::Relaxed)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// 前端在 xterm write 回调落地后回报已消费字节数（F-TERM-30）。在途压
    /// 回低水位以下时解除溢出（F-TERM-71：账本累计、从不清零——被丢弃的
    /// 帧不计入 sent，前端恢复消费后 ack 追平，溢出才解除）。
    ///
    /// F-TERM-86：解除时**重对齐**——请求一份新快照并丢弃实时数据直到其
    /// End（直接恢复会留下「上次快照末尾 → 恢复点」的永久缺口）。请求
    /// 直接发出、不经 snapshot_requested 门（该门只约束溢出周期内的重复
    /// 请求）。
    pub fn ack(&self, bytes: u64) {
        self.acked.fetch_add(bytes, Ordering::Release);
        if self.in_flight() < ACK_LOW_WATERMARK {
            // F-TERM-99：CAS `Overflow→Resync`——只有赢家请求重对齐快照。
            // 并发 ack 的输家 CAS 失败即返回，不会在跨快照往返后迟到置位
            // （旧三布尔形态会让 resync=true 却无快照将来清，实时流永久
            // 卡死）；迟到的 End 也 CAS 不动 Normal。
            if self
                .phase
                .cas(BackpressurePhase::Overflow, BackpressurePhase::Resync)
            {
                self.request_snapshot();
            }
        }
    }

    /// 累计已转发字节（含快照内容）——测试与诊断用（F-TERM-93 的 M5 守护）。
    pub fn sent_bytes(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// 未确认（在途）字节数——背压判定与诊断共用。
    pub fn in_flight(&self) -> u64 {
        self.sent
            .load(Ordering::Relaxed)
            .saturating_sub(self.acked.load(Ordering::Relaxed))
    }

    /// 终端输入（原始字节直写 PTY）。
    pub fn write_input(&self, bytes: &[u8]) -> Result<(), String> {
        self.send_frame(FrameType::Data, bytes)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.send_frame(FrameType::Resize, &encode_resize(Resize { cols, rows }))
    }

    /// 前向积压溢出后请求快照（宿主端给当前客户端补一份屏幕状态）。
    fn request_snapshot(&self) {
        // ack 和 reader 都没有同步错误通道；写失败由连接关闭上报。
        let _ = self.send_frame(FrameType::SnapshotRequest, b"{}");
    }

    fn send_frame(&self, kind: FrameType, payload: &[u8]) -> Result<(), String> {
        let mut guard = self.writer.lock().unwrap_or_else(poisoned);
        let stream = guard.as_mut().ok_or("连接已关闭")?;
        if let Err(err) = write_frame_bounded(stream, kind, payload) {
            // 对端可能已收到半帧。释放写锁之前销毁连接，禁止重发或追加下一帧。
            self.close_locked(&mut guard);
            return Err(format!("终端写入失败，连接已关闭：{err}"));
        }
        Ok(())
    }

    /// 主动断开（面板销毁等）：关闭写端，reader 线程随 EOF 退出。
    pub fn detach(&self) {
        self.close();
    }

    fn close(&self) {
        self.close_locked(&mut self.writer.lock().unwrap_or_else(poisoned));
    }

    fn close_locked(&self, writer: &mut Option<UnixStream>) {
        self.alive.store(false, Ordering::Relaxed);
        if let Some(stream) = writer.take() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// SO_SNDTIMEO 按单次 write 计时。短写后只发送余下字节，整帧共享同一截止时间。
fn write_frame_bounded(stream: &mut UnixStream, kind: FrameType, payload: &[u8]) -> io::Result<()> {
    let frame = pty_proto::encode_frame(kind, payload);
    let mut pending = frame.as_slice();
    let deadline = Instant::now() + WRITE_TIMEOUT;
    while !pending.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_write_timeout(Some(remaining))?;
        match stream.write(pending) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => pending = &pending[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                return Err(io::ErrorKind::TimedOut.into());
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn poisoned<T>(err: std::sync::PoisonError<T>) -> T {
    err.into_inner()
}

/// 前向队列：reader → sender；有界（Raw 字节计），溢出清空 + 快照请求。
struct ForwardQueue {
    items: Mutex<VecDequeLike>,
    notify: Condvar,
    /// sender 结束标记（连接关闭且排空）
    closing: Arc<AtomicBool>,
}

enum OutItem {
    Event(ClientEvent),
    /// 快照内容（Begin/End 之间）：恢复路径，单屏有界——不受积压上限约束，
    /// 否则满队列的清空会把刚入队的 SnapshotBegin 一起丢掉（客户端收到孤
    /// 立的 End，暂停状态错乱）。
    SnapshotData(Vec<u8>),
}

struct VecDequeLike {
    items: std::collections::VecDeque<OutItem>,
    bytes: usize,
}

impl ForwardQueue {
    fn push_event(&self, event: ClientEvent) {
        let mut queue = self.items.lock().unwrap_or_else(poisoned);
        queue.items.push_back(OutItem::Event(event));
        self.notify.notify_all();
    }

    /// 快照内容直通（不进水位、不受上限）。
    fn push_snapshot_data(&self, bytes: Vec<u8>) {
        let mut queue = self.items.lock().unwrap_or_else(poisoned);
        queue.items.push_back(OutItem::SnapshotData(bytes));
        self.notify.notify_all();
    }

    /// Data 帧入队；积压超限时清空并提示调用方请求快照。
    fn push_data_overflowing(&self, bytes: Vec<u8>) -> bool {
        let mut queue = self.items.lock().unwrap_or_else(poisoned);
        if queue.bytes + bytes.len() > FORWARD_QUEUE_LIMIT {
            queue.items.clear();
            queue.bytes = 0;
            return true;
        }
        queue.bytes += bytes.len();
        queue
            .items
            .push_back(OutItem::Event(ClientEvent::Data(bytes)));
        self.notify.notify_all();
        false
    }
}

/// attach 的产物。
#[derive(Debug)]
pub struct Attached {
    pub client: Arc<PtyClient>,
    /// 服务端 Hello 宣布的起始偏移（前端据此初始化 offset 跟踪）。
    pub initial_offset: u64,
}

/// 连接并开始泵送。`on_event` 在专用 sender 线程上回调（阻塞回调会触发
/// 有界队列的溢出路径——宿主面应尽快转发，不做重活）。
pub fn attach(
    runtime_dir: &Path,
    exec_id: &str,
    last_offset: u64,
    cols: u16,
    rows: u16,
    on_event: Box<dyn Fn(ClientEvent) + Send>,
) -> Result<Attached, AttachFailure> {
    let socket = crate::pty_host::socket_path(runtime_dir, exec_id);
    let mut stream = UnixStream::connect(&socket).map_err(|err| match err.kind() {
        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound => {
            AttachFailure::Stale
        }
        _ => AttachFailure::Io(format!("connect {}: {err}", socket.display())),
    })?;
    stream
        .set_read_timeout(Some(HELLO_TIMEOUT))
        .map_err(|e| AttachFailure::Io(e.to_string()))?;
    write_frame_bounded(
        &mut stream,
        FrameType::Hello,
        &encode_hello_client(&HelloClient {
            proto: pty_proto::PROTO_VERSION,
            last_offset,
            cols,
            rows,
        }),
    )
    .map_err(|e| AttachFailure::Io(e.to_string()))?;

    let (kind, payload) = pty_proto::read_frame(&mut stream)
        .ok()
        .flatten()
        .ok_or(AttachFailure::Stale)?;
    if kind != FrameType::Hello {
        return Err(AttachFailure::Io("首帧不是 Hello".into()));
    }
    let server =
        decode_hello_server(&payload).ok_or(AttachFailure::Incompatible { server_proto: 0 })?;
    if server.proto != pty_proto::PROTO_VERSION {
        return Err(AttachFailure::Incompatible {
            server_proto: server.proto,
        });
    }
    if server.exec_id != exec_id {
        return Err(AttachFailure::Io(format!(
            "socket 属于别的 exec（{}）",
            server.exec_id
        )));
    }
    // 增量路径 = 客户端 last_offset；快照路径 = 快照时刻的写入位（随后由
    // SnapshotEnd 权威给出）；全新连接 = 当前末尾
    let initial_offset = server.offset;
    stream
        .set_read_timeout(None)
        .map_err(|e| AttachFailure::Io(e.to_string()))?;

    // sender：有界队列 → on_event
    let queue = Arc::new(ForwardQueue {
        items: Mutex::new(VecDequeLike {
            items: std::collections::VecDeque::new(),
            bytes: 0,
        }),
        notify: Condvar::new(),
        closing: Arc::new(AtomicBool::new(false)),
    });
    let client = Arc::new(PtyClient {
        writer: Mutex::new(Some(
            stream
                .try_clone()
                .map_err(|e| AttachFailure::Io(e.to_string()))?,
        )),
        offset: AtomicU64::new(initial_offset),
        alive: AtomicBool::new(true),
        sent: AtomicU64::new(0),
        acked: AtomicU64::new(0),
        phase: AtomicBackpressurePhase::new(),
    });

    // F-TERM-51：Hello 恒为队列首项——reader 尚未启动，回放字节不可能
    // 抢在前面；桌面层不再自行补发。
    queue.push_event(ClientEvent::Hello {
        offset: initial_offset,
    });

    {
        let queue = queue.clone();
        let on_event = on_event;
        std::thread::spawn(move || loop {
            let item = {
                let mut guard = queue.items.lock().unwrap_or_else(poisoned);
                loop {
                    if let Some(item) = guard.items.pop_front() {
                        let size = match &item {
                            OutItem::Event(ClientEvent::Data(bytes))
                            | OutItem::SnapshotData(bytes) => bytes.len(),
                            OutItem::Event(_) => 0,
                        };
                        if size > 0 {
                            guard.bytes = guard.bytes.saturating_sub(size);
                        }
                        break Some(item);
                    }
                    if queue.closing.load(Ordering::Relaxed) {
                        break None;
                    }
                    let (guard_again, _) = queue
                        .notify
                        .wait_timeout(guard, Duration::from_millis(100))
                        .unwrap_or_else(poisoned);
                    guard = guard_again;
                }
            };
            let Some(item) = item else {
                break;
            };
            let event = match item {
                OutItem::Event(event) => event,
                OutItem::SnapshotData(bytes) => ClientEvent::Data(bytes),
            };
            match &event {
                ClientEvent::Hello { .. }
                | ClientEvent::HelloWithGeneration { .. }
                | ClientEvent::ReplayEnd => {}
                ClientEvent::Data(_)
                | ClientEvent::SnapshotBegin
                | ClientEvent::SnapshotEnd { .. } => {}
                ClientEvent::Exit { .. } | ClientEvent::Evicted => {
                    queue.closing.store(true, Ordering::Relaxed)
                }
                ClientEvent::CapWarning { .. } => {}
            }
            on_event(event);
        });
    }

    // reader：socket 帧 → 队列 / 偏移跟踪 / 背压（F-TERM-30）
    {
        let queue = queue.clone();
        let client = client.clone();
        let mut reader = stream;
        std::thread::spawn(move || {
            let mut in_snapshot = false;
            let mut pending_offset = client.offset.load(Ordering::Relaxed);
            loop {
                match pty_proto::read_frame(&mut reader) {
                    Ok(Some((FrameType::Data, payload))) => {
                        if !in_snapshot {
                            pending_offset += payload.len() as u64;
                            client.offset.store(pending_offset, Ordering::Relaxed);
                        }
                        // F-TERM-30/71/72/73/86 credit/ack 背压：
                        // - 快照内容（Begin/End 之间）恒转发（72：否则快照
                        //   被丢成空屏）且计入 sent（87：前端对它也 ack，
                        //   不入账会让 acked 超过 sent、水位随时间变松）；
                        // - 溢出 / 重对齐期丢弃 Data；溢出周期内只请求一次
                        //   快照（73），重对齐的请求由 ack 解除路径直接发出；
                        // - 账本累计从不清零，ack 压回低水位才解除（71），
                        //   解除时置 resync 重对齐（86）。
                        if in_snapshot {
                            client
                                .sent
                                .fetch_add(payload.len() as u64, Ordering::Relaxed);
                            queue.push_snapshot_data(payload);
                            continue;
                        }
                        match client.phase.load() {
                            BackpressurePhase::Normal => {}
                            // 溢出期丢 Data；只在 Normal→Overflow 的迁移者
                            // 请求快照（F-TERM-73：每周期一次）
                            _ => continue,
                        }
                        let prospective =
                            client.sent.load(Ordering::Relaxed) + payload.len() as u64;
                        if prospective.saturating_sub(client.acked.load(Ordering::Relaxed))
                            > ACK_WATERMARK
                        {
                            if client
                                .phase
                                .cas(BackpressurePhase::Normal, BackpressurePhase::Overflow)
                            {
                                client.request_snapshot();
                            }
                            continue;
                        }
                        client
                            .sent
                            .fetch_add(payload.len() as u64, Ordering::Relaxed);
                        // F-TERM-101(4)：入队照旧（队列字节计入上限），但不再
                        // 处理返回值——FORWARD_QUEUE_LIMIT == ACK_WATERMARK，
                        // 排队字节恒 ≤ 在途，相位水位判断总先触发，本地的
                        // 溢出分支实际不可达（F-TERM-94 记录的死路径）
                        let _ = queue.push_data_overflowing(payload);
                    }
                    Ok(Some((FrameType::ReplayEnd, _))) => {
                        queue.push_event(ClientEvent::ReplayEnd);
                    }
                    Ok(Some((FrameType::SnapshotBegin, _))) => {
                        in_snapshot = true;
                        queue.push_event(ClientEvent::SnapshotBegin);
                    }
                    Ok(Some((FrameType::SnapshotEnd, payload))) => {
                        in_snapshot = false;
                        let offset = pty_proto::decode_snapshot_end(&payload)
                            .unwrap_or_else(|| client.offset.load(Ordering::Relaxed));
                        client.offset.store(offset, Ordering::Relaxed);
                        pending_offset = offset;
                        // F-TERM-71：快照结束只对齐偏移——账本保持（解除只经
                        // ack 的低水位路径），否则每个溢出周期重新放行 1 MiB，
                        // 前端卡死时内存仍无界。F-TERM-86/99：重对齐快照落地，
                        // CAS `Resync→Normal` 恢复实时流——迟到的溢出期快照
                        // End（状态是 Overflow）清不动它，也不会把 Normal 错拉
                        queue.push_event(ClientEvent::SnapshotEnd { offset });
                        let _ = client
                            .phase
                            .cas(BackpressurePhase::Resync, BackpressurePhase::Normal);
                    }
                    Ok(Some((FrameType::Exit, payload))) => {
                        let exit: Option<pty_proto::ExitFrame> =
                            serde_json::from_slice(&payload).ok();
                        queue.push_event(ClientEvent::Exit {
                            code: exit.as_ref().and_then(|e| e.code),
                            kill_reason: exit.as_ref().and_then(|e| e.kill_reason.clone()),
                        });
                        break;
                    }
                    Ok(Some((FrameType::Evicted, _))) => {
                        queue.push_event(ClientEvent::Evicted);
                        break;
                    }
                    Ok(Some((FrameType::CapWarning, payload))) => {
                        let remain = serde_json::from_slice::<serde_json::Value>(&payload)
                            .ok()
                            .and_then(|v| v.get("remainSec").and_then(|s| s.as_u64()))
                            .unwrap_or(0);
                        queue.push_event(ClientEvent::CapWarning { remain_sec: remain });
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
            client.close();
            queue.closing.store(true, Ordering::Relaxed);
            queue.notify.notify_all();
        });
    }

    Ok(Attached {
        client,
        initial_offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    type EventSinkPair = (
        Arc<Mutex<Vec<ClientEvent>>>,
        Box<dyn Fn(ClientEvent) + Send>,
    );

    fn events_sink() -> EventSinkPair {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = {
            let seen = seen.clone();
            Box::new(move |event: ClientEvent| {
                seen.lock().unwrap().push(event);
            }) as Box<dyn Fn(ClientEvent) + Send>
        };
        (seen, sink)
    }

    fn wait_for<T>(mut probe: impl FnMut() -> Option<T>, what: &str) -> T {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(value) = probe() {
                return value;
            }
            assert!(std::time::Instant::now() < deadline, "等待 {what} 超时");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// stale：socket 文件在、无人 listen（shim 死后留下的悬空 socket）；文件
    /// 不存在同样是 stale。
    #[test]
    fn dead_socket_reports_stale() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = crate::pty_host::socket_path(tmp.path(), "exec-stale");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        drop(listener); // 只留悬空 socket 文件
        assert_stale(attach(
            tmp.path(),
            "exec-stale",
            0,
            80,
            24,
            Box::new(|_| {}),
        ));
        std::fs::remove_file(&socket).unwrap();
        assert_stale(attach(
            tmp.path(),
            "exec-stale",
            0,
            80,
            24,
            Box::new(|_| {}),
        ));
    }

    /// incompatible：服务端 Hello 宣布更高的 proto。
    #[test]
    fn higher_server_proto_reports_incompatible() {
        use std::os::unix::net::UnixListener;
        let tmp = tempfile::tempdir().unwrap();
        let socket = crate::pty_host::socket_path(tmp.path(), "exec-old");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            if let Ok((mut conn, _)) = listener.accept() {
                // 读客户端 Hello，答一个 proto=99 的 Hello
                let _ = pty_proto::read_frame(&mut conn);
                let hello = serde_json::json!({
                    "proto": 99, "shimVersion": "9.9.9", "execId": "exec-old", "offset": 0
                });
                let _ = pty_proto::write_frame(
                    &mut conn,
                    FrameType::Hello,
                    serde_json::to_vec(&hello).unwrap().as_slice(),
                );
                std::thread::sleep(Duration::from_secs(2));
            }
        });
        match attach(tmp.path(), "exec-old", 0, 80, 24, Box::new(|_| {})) {
            Err(AttachFailure::Incompatible { server_proto: 99 }) => {}
            Err(other) => panic!("期望 Incompatible，实际 {other:?}"),
            Ok(_) => panic!("期望 Incompatible，实际 attach 成功"),
        }
    }

    fn assert_stale(result: Result<Attached, AttachFailure>) {
        match result {
            Err(AttachFailure::Stale) => {}
            Err(other) => panic!("期望 Stale，实际 {other:?}"),
            Ok(_) => panic!("期望 Stale，实际 attach 成功"),
        }
    }

    /// 测试宿主：Drop 守卫保证收口——断言失败（unwind）时也会停止并回收，
    /// 否则 host 线程随 harness 永远活着、测试进程挂死。join 超时兜底按
    /// 记录的 pid 杀进程组。
    struct HostGuard {
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
        pid: Arc<Mutex<Option<u32>>>,
        outcome: Arc<Mutex<Option<crate::pty_host::PtyHostOutcome>>>,
    }

    impl HostGuard {
        fn spawn(runtime: &Path, exec_id: &str, program: &str) -> Self {
            Self::spawn_with_args(runtime, exec_id, program, vec![])
        }

        fn spawn_with_args(
            runtime: &Path,
            exec_id: &str,
            program: &str,
            args: Vec<String>,
        ) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let pid = Arc::new(Mutex::new(None));
            let outcome = Arc::new(Mutex::new(None));
            let spec = crate::pty_host::PtySpawnSpec {
                shell: "/bin/sh".into(),
                program: program.into(),
                args,
                env: BTreeMap::new(),
                cwd: std::env::temp_dir(),
                cols: 80,
                rows: 24,
                cleanup_process_group: false,
            };
            let screen = runtime.join(format!("{exec_id}.screen"));
            let runtime = runtime.to_path_buf();
            let exec_id = exec_id.to_string();
            let (thread_stop, thread_pid, thread_outcome) =
                (stop.clone(), pid.clone(), outcome.clone());
            let handle = std::thread::spawn(move || {
                let result = crate::pty_host::run_host(
                    &spec,
                    &runtime,
                    &exec_id,
                    &screen,
                    &thread_stop,
                    None,
                    None,
                    &|spawned| *thread_pid.lock().unwrap() = Some(spawned),
                );
                *thread_outcome.lock().unwrap() = result.ok();
            });
            Self {
                stop,
                handle: Some(handle),
                pid,
                outcome,
            }
        }

        fn stop_and_join(&mut self) -> Option<crate::pty_host::PtyHostOutcome> {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                if !join_bounded(handle, Duration::from_secs(15)) {
                    if let Some(pid) = *self.pid.lock().unwrap() {
                        // SAFETY: 测试收尾清理自己拉起的进程组
                        unsafe {
                            libc::kill(-(pid as i32), libc::SIGKILL);
                        }
                    }
                }
            }
            self.outcome.lock().unwrap().take()
        }
    }

    impl Drop for HostGuard {
        fn drop(&mut self) {
            if self.handle.is_some() {
                self.stop_and_join();
            }
        }
    }

    fn join_bounded(handle: std::thread::JoinHandle<()>, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while !handle.is_finished() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        handle.join().is_ok()
    }

    #[test]
    fn blocked_input_disconnects_and_allows_stop_of_a_nonreading_pty() {
        let tmp = tempfile::tempdir().unwrap();
        let ready = tmp.path().join("ready");
        let mut host = HostGuard::spawn_with_args(
            tmp.path(),
            "exec-blocked",
            "/bin/sh",
            vec![
                "-c".into(),
                r#"stty raw -echo && : > "$1" && exec sleep 60"#.into(),
                "sh".into(),
                ready.to_str().unwrap().into(),
            ],
        );
        wait_for(|| ready.exists().then_some(()), "PTY 进入 raw 模式");
        let attached = attach(tmp.path(), "exec-blocked", 0, 80, 24, Box::new(|_| {})).unwrap();
        let writer = std::thread::spawn(move || {
            // 第一帧让宿主卡在写 PTY，下一帧只能部分写入 socket。
            let client = attached.client;
            client.write_input(&vec![b'x'; 128 * 1024]).unwrap();
            client
                .write_input(&vec![b'y'; pty_proto::MAX_FRAME_PAYLOAD])
                .unwrap_err();
            assert!(!client.is_alive());
            assert!(client.writer.lock().unwrap().is_none());
            assert!(client.resize(90, 30).is_err());
            client.detach();
        });
        assert!(join_bounded(writer, Duration::from_secs(5)));
        let outcome = host.stop_and_join().expect("outcome");
        assert_eq!(outcome.kill_reason, Some(crate::executor::KillReason::User));
    }

    #[test]
    fn reader_snapshot_request_disconnects_when_the_peer_stops_reading() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = crate::pty_host::socket_path(tmp.path(), "exec-stalled-snapshot");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            pty_proto::read_frame(&mut stream).unwrap().unwrap();
            let hello = pty_proto::encode_hello_server(&pty_proto::HelloServer {
                proto: pty_proto::PROTO_VERSION,
                shim_version: "test".into(),
                exec_id: "exec-stalled-snapshot".into(),
                offset: 0,
                generation: 0,
            });
            pty_proto::write_frame(&mut stream, FrameType::Hello, &hello).unwrap();
            stream
        });
        let client = attach(
            tmp.path(),
            "exec-stalled-snapshot",
            0,
            80,
            24,
            Box::new(|_| {}),
        )
        .unwrap()
        .client;
        let mut peer = server.join().unwrap();
        {
            // 填满 socket，不能切换 nonblocking（与阻塞中的 reader 共享 fd 状态）。
            let mut writer = client.writer.lock().unwrap();
            let stream = writer.as_mut().unwrap();
            let timeout = stream.write_timeout().unwrap();
            stream
                .set_write_timeout(Some(Duration::from_millis(20)))
                .unwrap();
            loop {
                match stream.write(&[0; 8192]) {
                    Ok(0) => panic!("socket closed"),
                    Ok(_) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        break
                    }
                    Err(err) => panic!("{err}"),
                }
            }
            stream.set_write_timeout(timeout).unwrap();
        }
        client.sent.store(ACK_WATERMARK, Ordering::Relaxed);
        pty_proto::write_frame(&mut peer, FrameType::Data, b"x").unwrap();
        wait_for(
            || (!client.is_alive()).then_some(()),
            "快照请求超时关闭连接",
        );
        assert_eq!(client.phase.load(), BackpressurePhase::Overflow);
        assert!(client.write_input(b"ignored").is_err());
    }

    /// 回环：pty_client 连接 U5 的宿主，write 后读到回显。
    #[test]
    fn client_roundtrips_input_through_the_host() {
        let tmp = tempfile::tempdir().unwrap();
        let mut host = HostGuard::spawn(tmp.path(), "exec-loop", "/bin/cat");
        wait_for(
            || {
                crate::pty_host::socket_path(tmp.path(), "exec-loop")
                    .exists()
                    .then_some(())
            },
            "socket 出现",
        );
        let (seen, sink) = events_sink();
        let attached = attach(tmp.path(), "exec-loop", 0, 80, 24, sink).expect("attach");
        // F-TERM-51/88：Hello 恒为首条事件——由 sender 线程异步投递，先等
        // 到达再断言（此前立即读 events.first()，单跑约半数失败）
        wait_for(
            || (!seen.lock().unwrap().is_empty()).then_some(()),
            "Hello 事件投递",
        );
        {
            let events = seen.lock().unwrap();
            assert!(
                matches!(events.first(), Some(ClientEvent::Hello { .. })),
                "首事件必须是 Hello：{:?}",
                events.first()
            );
        }
        attached.client.write_input(b"ping\r").unwrap();
        wait_for(
            || {
                let text = seen
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|e| match e {
                        ClientEvent::Data(d) => Some(String::from_utf8_lossy(d).into_owned()),
                        _ => None,
                    })
                    .collect::<String>();
                text.contains("ping").then_some(())
            },
            "回显 ping",
        );
        assert!(attached.initial_offset <= attached.client.offset());
        let outcome = host.stop_and_join().expect("outcome");
        assert_eq!(outcome.kill_reason, Some(crate::executor::KillReason::User));
    }

    /// U6：同一 exec 的第二个 attach 接管——第一个客户端收到 Evicted 后
    /// 收口（is_alive 变 false），新客户端照常工作。
    #[test]
    fn second_attach_takes_over_and_the_first_winds_down() {
        let tmp = tempfile::tempdir().unwrap();
        let mut host = HostGuard::spawn(tmp.path(), "exec-takeover", "/bin/cat");
        wait_for(
            || {
                crate::pty_host::socket_path(tmp.path(), "exec-takeover")
                    .exists()
                    .then_some(())
            },
            "socket 出现",
        );
        let (first_seen, first_sink) = events_sink();
        let first = attach(tmp.path(), "exec-takeover", 0, 80, 24, first_sink).expect("first");
        first.client.write_input(b"one\n").unwrap();
        wait_for(
            || {
                first_seen
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, ClientEvent::Data(_)))
                    .then_some(())
            },
            "第一个客户端收到数据",
        );

        let (second_seen, second_sink) = events_sink();
        let second = attach(tmp.path(), "exec-takeover", 0, 80, 24, second_sink).expect("second");
        assert!(second.client.is_alive());
        wait_for(
            || (!first.client.is_alive()).then_some(()),
            "第一个客户端应因 Evicted 收口",
        );
        wait_for(
            || {
                first_seen
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, ClientEvent::Evicted))
                    .then_some(())
            },
            "Evicted 事件上抛",
        );
        // 新客户端照常输入
        second.client.write_input(b"two\n").unwrap();
        wait_for(
            || {
                second_seen
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, ClientEvent::Data(_)))
                    .then_some(())
            },
            "新客户端收到数据",
        );
        host.stop_and_join();
    }

    /// F-TERM-71/72/73/30 守护：永不 ack 的快 sink + yes 洪泛——
    /// · 转发的 Data 字节有界（≤ 水位 + 一个快照周期；回退「SnapshotEnd
    ///   清零账本」后每个周期再放行 1 MiB，2 秒内远超界）；
    /// · 收到至少一份**非空**快照（回退「水位检查不看 in_snapshot」后快照
    ///   内容被丢成空屏）；
    /// · 快照 Begin 只出现一次（回退「逐帧请求快照」后每秒数十次）。
    #[test]
    fn never_acking_sink_stays_bounded_with_one_nonempty_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let mut host = HostGuard::spawn(tmp.path(), "exec-bounded", "/usr/bin/yes");
        wait_for(
            || {
                crate::pty_host::socket_path(tmp.path(), "exec-bounded")
                    .exists()
                    .then_some(())
            },
            "socket 出现",
        );
        // 快 sink、从不 ack（前端不存在的极端形态）
        let events: Arc<Mutex<Vec<ClientEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let sink = Box::new(move |event: ClientEvent| {
            seen.lock().unwrap().push(event);
        }) as Box<dyn Fn(ClientEvent) + Send>;
        let _attached = attach(tmp.path(), "exec-bounded", 0, 80, 24, sink).expect("attach");
        std::thread::sleep(Duration::from_secs(2));

        let (begins, snapshot_content, data_bytes) = {
            let events = events.lock().unwrap();
            let begins = events
                .iter()
                .filter(|e| matches!(e, ClientEvent::SnapshotBegin))
                .count();
            let mut content = 0usize;
            let mut in_snapshot = false;
            for event in events.iter() {
                match event {
                    ClientEvent::SnapshotBegin => in_snapshot = true,
                    ClientEvent::SnapshotEnd { .. } => in_snapshot = false,
                    ClientEvent::Data(bytes) if in_snapshot => content += bytes.len(),
                    _ => {}
                }
            }
            let data_bytes = events
                .iter()
                .filter_map(|e| match e {
                    ClientEvent::Data(bytes) => Some(bytes.len()),
                    _ => None,
                })
                .sum::<usize>();
            (begins, content, data_bytes)
        };
        host.stop_and_join();
        assert!(
            data_bytes <= ACK_WATERMARK as usize + 128 * 1024,
            "转发的 Data 字节必须有界（F-TERM-71）：{data_bytes}"
        );
        assert!(snapshot_content > 0, "快照内容必须非空（F-TERM-72）");
        assert!(
            begins <= 1,
            "每个溢出周期只请求一次快照（F-TERM-73）：{begins} 次"
        );
    }

    /// F-TERM-93：剧本化假宿主——确定性驱动背压状态机，守护三个回退形态：
    /// M1「解除时不置 resync」/ M4「reader 不看 resync」（重对齐窗口内的
    /// 实时 Data 必须被丢弃）、M5「快照字节不计 sent」（in_flight 必须包含
    /// 快照内容）。假宿主精确控制每一帧，不依赖洪泛时序。
    #[test]
    fn scripted_resync_window_drops_live_and_snapshot_counts_into_sent() {
        use std::os::unix::net::UnixListener;
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run");
        std::fs::create_dir_all(&runtime).unwrap();
        let socket = crate::pty_host::socket_path(&runtime, "exec-scripted");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();

        // 假宿主线程：读 Hello → 回 Hello → 进入剧本循环（读客户端帧，
        // 按需发 Begin..End；剧本由通道指令驱动）
        enum Script {
            SendData(Vec<u8>),
            SendSnapshot { content: Vec<u8>, end_offset: u64 },
            Finish,
        }
        let (script_tx, script_rx) = std::sync::mpsc::channel::<Script>();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = pty_proto::read_frame(&mut stream); // 客户端 Hello
            let _ = pty_proto::write_frame(
                &mut stream,
                FrameType::Hello,
                &pty_proto::encode_hello_server(&pty_proto::HelloServer {
                    proto: pty_proto::PROTO_VERSION,
                    shim_version: "test".into(),
                    exec_id: "exec-scripted".into(),
                    offset: 0,
                    generation: 0,
                }),
            );
            // 后台读客户端帧（SnapshotRequest 到达时通知）
            let (req_tx, req_rx) = std::sync::mpsc::channel::<()>();
            let mut reader = stream.try_clone().unwrap();
            std::thread::spawn(move || loop {
                match pty_proto::read_frame(&mut reader) {
                    Ok(Some((FrameType::SnapshotRequest, _))) => {
                        let _ = req_tx.send(());
                    }
                    Ok(Some(_)) => {}
                    _ => break,
                }
            });
            while let Ok(cmd) = script_rx.recv() {
                match cmd {
                    Script::SendData(bytes) => {
                        let _ = pty_proto::write_frame(&mut stream, FrameType::Data, &bytes);
                    }
                    Script::SendSnapshot {
                        content,
                        end_offset,
                    } => {
                        // 等 SnapshotRequest 到达（至多 2s）再发，模拟真实宿主
                        let _ = req_rx.recv_timeout(Duration::from_secs(2));
                        let _ = pty_proto::write_frame(&mut stream, FrameType::SnapshotBegin, b"");
                        for chunk in content.chunks(64 * 1024) {
                            let _ = pty_proto::write_frame(&mut stream, FrameType::Data, chunk);
                        }
                        let _ = pty_proto::write_frame(
                            &mut stream,
                            FrameType::SnapshotEnd,
                            &pty_proto::encode_snapshot_end(end_offset),
                        );
                    }
                    Script::Finish => break,
                }
            }
        });

        let events: Arc<Mutex<Vec<ClientEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let sink = Box::new(move |event: ClientEvent| {
            seen.lock().unwrap().push(event);
        }) as Box<dyn Fn(ClientEvent) + Send>;
        let attached = attach(&runtime, "exec-scripted", 0, 80, 24, sink).expect("attach");
        wait_for(
            || {
                matches!(
                    events.lock().unwrap().first(),
                    Some(ClientEvent::Hello { .. })
                )
                .then_some(())
            },
            "Hello 事件",
        );

        // ── 阶段 1：分帧推送直到越过水位 → 溢出置位（越界帧被丢，其余入账）
        let chunk = vec![b'x'; 64 * 1024];
        let total_push = ACK_WATERMARK + 4 * 64 * 1024; // 越界后仍多推几帧
        let mut pushed: u64 = 0;
        while pushed < total_push {
            let _ = script_tx.send(Script::SendData(chunk.clone()));
            pushed += chunk.len() as u64;
        }
        wait_for(
            || (attached.client.sent_bytes() == ACK_WATERMARK).then_some(()),
            "水位以下的帧全部入账（溢出置位）",
        );
        let sent_before_snapshot = attached.client.sent_bytes();
        // 水位以下的帧全部入账（越界的那一帧被丢，sent 停在水位附近）
        assert!(
            sent_before_snapshot + 64 * 1024 >= ACK_WATERMARK,
            "实时字节入 sent（{sent_before_snapshot}）"
        );

        // ── 阶段 2：溢出触发的快照（宿主按请求发）——快照字节也须入 sent（M5）──
        let snapshot_content = vec![b's'; 64 * 1024];
        let _ = script_tx.send(Script::SendSnapshot {
            content: snapshot_content.clone(),
            end_offset: pushed,
        });
        wait_for(
            || {
                events
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, ClientEvent::SnapshotEnd { .. }))
                    .then_some(())
            },
            "第一份快照 End",
        );
        let sent_after_snapshot = attached.client.sent_bytes();
        assert!(
            sent_after_snapshot >= sent_before_snapshot + snapshot_content.len() as u64,
            "F-TERM-93/M5：快照内容字节计入 sent（前 {sent_before_snapshot} 后 {sent_after_snapshot}）"
        );

        // ── 阶段 3：ack 追平 → 溢出解除 + resync 置位 + 请求新快照 ──
        attached
            .client
            .ack(attached.client.sent_bytes() + 4 * ACK_WATERMARK);

        // ── 阶段 4：resync 窗口内发实时 Data——必须被丢弃（M1/M4）──
        let data_bytes_at_release: usize = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                ClientEvent::Data(bytes) => Some(bytes.len()),
                _ => None,
            })
            .sum();
        let leaked = vec![b'L'; 8192];
        let _ = script_tx.send(Script::SendData(leaked.clone()));
        std::thread::sleep(Duration::from_millis(200));
        let data_bytes_in_window: usize = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                ClientEvent::Data(bytes) => Some(bytes.len()),
                _ => None,
            })
            .sum();
        assert_eq!(
            data_bytes_in_window, data_bytes_at_release,
            "F-TERM-93/M1/M4：resync 窗口内的实时 Data 必须被丢弃"
        );

        // ── 阶段 5：重对齐快照 End 落地 → 实时恢复 ──
        let _ = script_tx.send(Script::SendSnapshot {
            content: snapshot_content.clone(),
            end_offset: pushed + leaked.len() as u64,
        });
        // End 落地后再推实时帧——恢复转发
        let _ = script_tx.send(Script::SendData(vec![b'R'; 4096]));
        wait_for(
            || {
                let events = events.lock().unwrap();
                if let Some(pos) = events
                    .iter()
                    .rposition(|e| matches!(e, ClientEvent::SnapshotEnd { .. }))
                {
                    events[pos + 1..]
                        .iter()
                        .any(|e| matches!(e, ClientEvent::Data(_)))
                        .then_some(())
                } else {
                    None
                }
            },
            "重对齐 End 后实时恢复",
        );

        attached.client.detach();
        let _ = script_tx.send(Script::Finish);
        let _ = handle.join();
    }

    /// F-TERM-86/M4/M5 守护：溢出（第一份快照）→ ack 追平解除 → **重对齐**
    /// 第二份快照 → 实时数据恢复。回退形态：不置 resync / 解除时不请求
    /// 新快照（86：无第二份快照、恢复点留缺口）；去掉低水位判断（M4：溢出
    /// 永不解除、ack 后无任何恢复）；snapshot_requested 永不复位（M5）。
    #[test]
    fn ack_release_triggers_resync_snapshot_and_live_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let mut host = HostGuard::spawn(tmp.path(), "exec-resync", "/usr/bin/yes");
        wait_for(
            || {
                crate::pty_host::socket_path(tmp.path(), "exec-resync")
                    .exists()
                    .then_some(())
            },
            "socket 出现",
        );
        let events: Arc<Mutex<Vec<ClientEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let sink = Box::new(move |event: ClientEvent| {
            seen.lock().unwrap().push(event);
        }) as Box<dyn Fn(ClientEvent) + Send>;
        let attached = attach(tmp.path(), "exec-resync", 0, 80, 24, sink).expect("attach");

        // 阶段 1：不 ack——溢出触发，第一份快照到达（Begin..End）
        wait_for(
            || {
                events
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, ClientEvent::SnapshotBegin))
                    .then_some(())
            },
            "第一份快照（溢出触发）",
        );
        wait_for(
            || {
                events
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, ClientEvent::SnapshotEnd { .. }))
                    .then_some(())
            },
            "第一份快照结束",
        );
        let begins_before = events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ClientEvent::SnapshotBegin))
            .count();

        // 阶段 2：ack 全部已发送字节 + 余量 → 溢出解除并重对齐
        let sent_now = attached.client.sent.load(Ordering::Relaxed);
        attached.client.ack(sent_now + 4 * ACK_WATERMARK);

        // 阶段 3：第二份快照（重对齐）到达且 End 之后实时数据恢复
        wait_for(
            || {
                (events
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|e| matches!(e, ClientEvent::SnapshotBegin))
                    .count()
                    > begins_before)
                    .then_some(())
            },
            "重对齐快照（F-TERM-86：解除时请求新快照）",
        );
        wait_for(
            || {
                let events = events.lock().unwrap();
                if let Some(pos) = events
                    .iter()
                    .rposition(|e| matches!(e, ClientEvent::SnapshotEnd { .. }))
                {
                    events[pos + 1..]
                        .iter()
                        .any(|e| matches!(e, ClientEvent::Data(_)))
                        .then_some(())
                } else {
                    None
                }
            },
            "重对齐后实时数据恢复",
        );
        host.stop_and_join();
    }

    /// F-TERM-99 守护：相位机在并发交错下不卡死。三个形态：
    /// 1) 双 ack 并发 CAS Overflow→Resync——只有一个请求快照、相位单步迁移；
    /// 2) 模拟「输家迟到」：快照往返完成（Resync→Normal）后，迟到的第二个
    ///    ack 再跑一遍——旧三布尔形态会在此置 resync=true 且无快照将来清
    ///    （实时流永久卡死），相位机 CAS 失败即无操作；
    /// 3) 迟到的溢出期快照 End（相位已是 Resync/Normal）不产生非法迁移。
    ///    全程用真 PtyClient（假宿主）驱动真实 reader 线程。
    #[test]
    fn concurrent_ack_interleave_never_wedges_live_output() {
        use std::os::unix::net::UnixListener;
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run");
        std::fs::create_dir_all(&runtime).unwrap();
        let socket = crate::pty_host::socket_path(&runtime, "exec-scripted2");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();

        enum Script {
            Data(Vec<u8>),
            Snapshot,
            Finish,
        }
        let (script_tx, script_rx) = std::sync::mpsc::channel::<Script>();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = pty_proto::read_frame(&mut stream);
            let _ = pty_proto::write_frame(
                &mut stream,
                FrameType::Hello,
                &pty_proto::encode_hello_server(&pty_proto::HelloServer {
                    proto: pty_proto::PROTO_VERSION,
                    shim_version: "test".into(),
                    exec_id: "exec-scripted2".into(),
                    offset: 0,
                    generation: 0,
                }),
            );
            let (req_tx, req_rx) = std::sync::mpsc::channel::<()>();
            let mut reader = stream.try_clone().unwrap();
            std::thread::spawn(move || loop {
                match pty_proto::read_frame(&mut reader) {
                    Ok(Some((FrameType::SnapshotRequest, _))) => {
                        let _ = req_tx.send(());
                    }
                    Ok(Some(_)) => {}
                    _ => break,
                }
            });
            while let Ok(cmd) = script_rx.recv() {
                match cmd {
                    Script::Data(bytes) => {
                        let _ = pty_proto::write_frame(&mut stream, FrameType::Data, &bytes);
                    }
                    Script::Snapshot => {
                        let _ = req_rx.recv_timeout(Duration::from_secs(2));
                        let _ = pty_proto::write_frame(&mut stream, FrameType::SnapshotBegin, b"");
                        let content = vec![b's'; 4096];
                        let _ = pty_proto::write_frame(&mut stream, FrameType::Data, &content);
                        let _ = pty_proto::write_frame(
                            &mut stream,
                            FrameType::SnapshotEnd,
                            &pty_proto::encode_snapshot_end(4096),
                        );
                    }
                    Script::Finish => break,
                }
            }
        });

        let events: Arc<Mutex<Vec<ClientEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let sink = Box::new(move |event: ClientEvent| {
            seen.lock().unwrap().push(event);
        }) as Box<dyn Fn(ClientEvent) + Send>;
        let attached = attach(&runtime, "exec-scripted2", 0, 80, 24, sink).expect("attach");
        wait_for(
            || {
                matches!(
                    events.lock().unwrap().first(),
                    Some(ClientEvent::Hello { .. })
                )
                .then_some(())
            },
            "Hello 事件",
        );

        // 推过水位 → Overflow（快照到达、End 不动相位——溢出期 End 不迁移）
        let chunk = vec![b'x'; 64 * 1024];
        let mut pushed = 0u64;
        while pushed < ACK_WATERMARK + 4 * 64 * 1024 {
            let _ = script_tx.send(Script::Data(chunk.clone()));
            pushed += chunk.len() as u64;
        }
        wait_for(
            || (attached.client.sent_bytes() == ACK_WATERMARK).then_some(()),
            "水位以下的帧入账（Overflow 置位）",
        );
        let _ = script_tx.send(Script::Snapshot);
        wait_for(
            || {
                events
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, ClientEvent::SnapshotEnd { .. }))
                    .then_some(())
            },
            "溢出期快照 End（相位仍是 Overflow）",
        );

        // 并发双 ack（乱序完成）+ 模拟输家迟到一整个快照往返
        let ack_amount = attached.client.sent_bytes() + 4 * ACK_WATERMARK;
        let c1 = attached.client.clone();
        let c2 = attached.client.clone();
        let t1 = std::thread::spawn(move || c1.ack(ack_amount));
        let t2 = std::thread::spawn(move || c2.ack(ack_amount));
        t1.join().unwrap();
        t2.join().unwrap();
        // 赢家请求的重对齐快照落地（Resync→Normal）
        let _ = script_tx.send(Script::Snapshot);
        wait_for(
            || {
                let events = events.lock().unwrap();
                (events
                    .iter()
                    .filter(|e| matches!(e, ClientEvent::SnapshotEnd { .. }))
                    .count()
                    >= 2)
                    .then_some(())
            },
            "重对齐快照 End（Resync→Normal）",
        );
        // 输家迟到：跨整个快照往返后再跑一遍 ack——相位机必须无操作，不得
        // 回到「丢弃实时」的相位（F-TERM-99 的卡死形态：resync=true 却无
        // 快照将来清）。此刻**没有**在途快照——实时帧到达与否就是判据，
        // 不能再靠后续快照救场。
        attached.client.ack(0);
        let live = vec![b'L'; 8192];
        let _ = script_tx.send(Script::Data(live.clone()));
        wait_for(
            || {
                events
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|e| match e {
                        ClientEvent::Data(bytes) if bytes.as_slice() == live.as_slice() => Some(()),
                        _ => None,
                    })
                    .next()
            },
            "迟到 ack 后实时 Data 恢复到达（F-TERM-99：不得永久卡死）",
        );

        attached.client.detach();
        let _ = script_tx.send(Script::Finish);
        let _ = handle.join();
    }

    /// F-TERM-101(1)/F-TERM-102(1)：ack 读到 Overflow 后被挂起、别处跑完
    /// 整个快照往返（Overflow→Resync→Normal）再继续——必须无操作：相位保持
    /// Normal、不发快照请求。挂起点设在相位原子内部（load 读到值之后 / cas
    /// 交换之前），所以「load 后 store」、CAS 前先读旧值、无条件写入、CAS
    /// 输家照发快照这几种回退形态都会在此失败。
    #[test]
    fn ack_stalled_between_check_and_cas_is_a_noop() {
        use std::os::unix::net::UnixListener;
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run");
        std::fs::create_dir_all(&runtime).unwrap();
        let socket = crate::pty_host::socket_path(&runtime, "exec-stall");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        // 假宿主：回 Hello 后按序读帧，数 SnapshotRequest；每收到一个
        // `marker` Data 帧就回报当前计数（同一条流按序到达，计数确定）
        let (count_tx, count_rx) = std::sync::mpsc::channel::<usize>();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = pty_proto::read_frame(&mut stream);
            let _ = pty_proto::write_frame(
                &mut stream,
                FrameType::Hello,
                &pty_proto::encode_hello_server(&pty_proto::HelloServer {
                    proto: pty_proto::PROTO_VERSION,
                    shim_version: "test".into(),
                    exec_id: "exec-stall".into(),
                    offset: 0,
                    generation: 0,
                }),
            );
            let mut requests = 0usize;
            loop {
                match pty_proto::read_frame(&mut stream) {
                    Ok(Some((FrameType::SnapshotRequest, _))) => requests += 1,
                    Ok(Some((FrameType::Data, payload))) if payload == b"marker" => {
                        let _ = count_tx.send(requests);
                    }
                    Ok(Some(_)) => {}
                    _ => break,
                }
            }
        });
        let sink = Box::new(|_event: ClientEvent| {}) as Box<dyn Fn(ClientEvent) + Send>;
        let attached = attach(&runtime, "exec-stall", 0, 80, 24, sink).expect("attach");
        let client = attached.client.clone();
        let requests_so_far = || {
            client.write_input(b"marker").expect("写 marker");
            count_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("假宿主回报计数")
        };

        // 相位直接置 Overflow（不依赖宿主数据），记下基线请求数
        assert!(client
            .phase
            .cas(BackpressurePhase::Normal, BackpressurePhase::Overflow));
        let baseline = requests_so_far();
        // 挂起钩子：本线程下一次相位访问时，先把整个快照往返跑完
        PHASE_STALL_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|phase: &AtomicBackpressurePhase| {
                assert!(phase.cas(BackpressurePhase::Overflow, BackpressurePhase::Resync));
                assert!(phase.cas(BackpressurePhase::Resync, BackpressurePhase::Normal));
            }));
        });
        client.ack(u64::MAX / 2);
        // 钩子没被消耗（实现不读相位就写）也要清掉，免得污染下面的断言
        PHASE_STALL_HOOK.with(|slot| slot.borrow_mut().take());
        assert_eq!(
            client.phase.load(),
            BackpressurePhase::Normal,
            "挂起后的 ack 不得把相位拉回丢弃态（无快照将来清 → 实时永久停止）"
        );
        assert_eq!(requests_so_far(), baseline, "CAS 失败的 ack 不得再请求快照");

        attached.client.detach();
    }

    /// KTD15 / F-TERM-101(4)：webview 消费停滞（sink 阻塞）+ yes 洪泛 →
    /// 相位水位越界、丢弃实时并请求快照（本地队列的溢出分支不可达——
    /// 水位恒先触发；本测试实际驱动的是水位路径）。恢复后快照序列完整
    /// 送达；阻塞期间事件到不了观察者，溢出与否由 reader 线程独立推进
    /// 的 offset 判定。
    #[test]
    fn sink_stall_flood_trips_watermark_and_resyncs() {
        let tmp = tempfile::tempdir().unwrap();
        let mut host = HostGuard::spawn(tmp.path(), "exec-flood", "/usr/bin/yes");
        wait_for(
            || {
                crate::pty_host::socket_path(tmp.path(), "exec-flood")
                    .exists()
                    .then_some(())
            },
            "socket 出现",
        );

        // 门控 sink：只放行第一个事件，其后堵住（模拟 webview 消费停滞）
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let delivered_first = Arc::new(AtomicBool::new(false));
        let sink = {
            let seen = seen.clone();
            let gate = gate.clone();
            let first = delivered_first.clone();
            Box::new(move |event: ClientEvent| {
                match &event {
                    ClientEvent::Data(bytes) => {
                        seen.lock().unwrap().push(format!("data:{}", bytes.len()));
                    }
                    ClientEvent::SnapshotBegin => seen.lock().unwrap().push("begin".into()),
                    ClientEvent::SnapshotEnd { offset } => {
                        seen.lock().unwrap().push(format!("end:{offset}"))
                    }
                    _ => {}
                }
                if first.swap(true, Ordering::Relaxed) {
                    let (lock, cvar) = &*gate;
                    let mut open = lock.lock().unwrap();
                    while !*open {
                        open = cvar.wait(open).unwrap();
                    }
                }
            }) as Box<dyn Fn(ClientEvent) + Send>
        };
        let attached = attach(tmp.path(), "exec-flood", 0, 80, 24, sink).expect("attach");
        // 溢出证据：offset 越过前向队列上限
        wait_for(
            || (attached.client.offset() as usize > FORWARD_QUEUE_LIMIT).then_some(()),
            "前向队列溢出（offset 越过 1 MiB）",
        );
        // 放行 sink：队列里必有一段完整的快照序列
        {
            let (lock, cvar) = &*gate;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        wait_for(
            || {
                let seen = seen.lock().unwrap();
                (seen.iter().any(|e| e == "begin") && seen.iter().any(|e| e.starts_with("end:")))
                    .then_some(())
            },
            "快照序列送达（begin + end）",
        );
        assert!(attached.client.offset() > 0);
        host.stop_and_join();
    }
}
