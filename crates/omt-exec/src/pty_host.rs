//! KTD1/KTD2/KTD3：shim 内的 PTY 宿主。interactive spec 由 shim 在本模块
//! 承载：portable-pty 持 PTY（子进程 setsid + TIOCSCTTY，进程组号 = pid，
//! 既有按进程组 kill 的路径继续可用），harness 经登录 shell 启动（KTD10）。
//!
//! 三个线程：
//! - **reader**：无论是否有客户端都持续读 PTY；每块数据同时喂 vt100 屏幕
//!   模型、1 MiB 原始字节环形缓冲（偏移单调递增）与当前客户端的有界队列；
//!   客户端跟不上时丢弃它的积压、改发快照，从不阻塞 PTY。
//! - **wait**：子进程 wait 状态是退出的**唯一权威**（孙进程可能继续持有
//!   slave，reader EOF 不可信）。退出时写 `.screen`、给客户端发 Exit 帧、
//!   保留 socket 3 秒供重连客户端获悉终态、unlink socket。
//! - **accept**：每个 exec 一个 UDS（`<rt>/pty/<hash>.sock`，目录 0700、
//!   socket 0600、`getpeereid` 校验对端 uid）。同一时间只允许一个客户端，
//!   新连接踢掉旧连接（旧端收 Evicted），窗口大小由新客户端决定。
//!
//! 停止顺序（KTD1）：对进程组发 SIGHUP、TERM，宽限后 KILL——让 harness 有
//! 机会保存会话。时长上限（KTD5）在同一循环里驱动。

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::RawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};

use crate::executor::KillReason;
use crate::pty_proto::{
    self, decode_hello_client, decode_resize, encode_exit, encode_frame, encode_snapshot_end,
    FrameType, HelloClient, HelloServer,
};

/// KTD3：原始字节环形缓冲容量。
pub const RING_CAPACITY: usize = 1024 * 1024;
/// 单个客户端的积压上限：超过即丢弃积压改发快照（KTD3）。
const CLIENT_QUEUE_LIMIT: usize = 1024 * 1024;
/// reader 单次读取块大小（Data 帧载荷粒度）。
const READ_CHUNK: usize = 64 * 1024;
/// KTD1：TERM→KILL 升级宽限（沿用执行器 KILL_GRACE 语义）。
const KILL_GRACE: Duration = Duration::from_secs(3);
/// 子进程退出后 socket 的保留时长：重连客户端能拿到 Hello + 回放 + Exit。
const EXIT_SOCKET_GRACE: Duration = Duration::from_secs(3);
/// R31：距时长上限多久开始预警（到期前 5 分钟，一次性）。
const CAP_WARNING_LEAD: Duration = Duration::from_secs(5 * 60);
/// 客户端 Hello 的等待上限（UID 校验后）。
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Stop decisions and nonblocking child-exit observation share this cadence.
const HOST_TICK: Duration = Duration::from_millis(50);

/// `<rt>/pty/` 目录。
pub fn socket_dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("pty")
}

/// KTD2：`<rt>/pty/<execId 哈希前 12 位>.sock`——避开 macOS `sun_path`
/// 104 字节上限（runtime 目录在 `/var/folders/...` 下时会超）。
pub fn socket_path(runtime_dir: &Path, exec_id: &str) -> PathBuf {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(exec_id.as_bytes());
    let mut name = String::with_capacity(17);
    for byte in &digest[..6] {
        name.push_str(&format!("{byte:02x}"));
    }
    socket_dir(runtime_dir).join(format!("{name}.sock"))
}

/// PTY 子进程的启动描述（shim 组装：登录 shell 包 harness argv，KTD10）。
pub struct PtySpawnSpec {
    /// 登录 shell 的绝对路径（$SHELL）
    pub shell: PathBuf,
    /// harness 二进制绝对路径与其参数（不经 shell 拼接，无需转义）
    pub program: PathBuf,
    pub args: Vec<String>,
    /// 追加 env（TERM/COLORTERM/LANG、OMT_*、MCP 注入条目；值不落盘）
    pub env: std::collections::BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub cols: u16,
    pub rows: u16,
    /// A supervised provider may leave descendants when its group leader exits.
    /// Sweep that owned group before publishing the terminal outcome.
    pub cleanup_process_group: bool,
}

/// 宿主收口结果（shim 据此分类终态）。
#[derive(Debug, Clone, PartialEq)]
pub struct PtyHostOutcome {
    pub code: Option<i32>,
    /// Some = 本侧请求的停止（user / maxduration）
    pub kill_reason: Option<KillReason>,
    /// 无法归入 code/kill 的异常（如外部信号死亡）
    pub failed_detail: Option<String>,
}

// ── 环形缓冲（KTD3）───────────────────────────────────────────────────────

#[derive(Debug)]
struct RingBuf {
    buf: Vec<u8>,
    /// 已被覆盖丢弃的最早偏移（buf 存 [start, end)）
    start: u64,
    end: u64,
}

impl RingBuf {
    fn new(capacity: usize) -> Self {
        RingBuf {
            buf: vec![0; capacity],
            start: 0,
            end: 0,
        }
    }

    fn push(&mut self, data: &[u8]) {
        let cap = self.buf.len();
        if data.len() >= cap {
            // 只保留末尾 cap 字节，按 (start + i) % cap 摆放（与通用路径
            // 的「字节在 offset % cap 处」约定一致）
            self.end += data.len() as u64;
            self.start = self.end.saturating_sub(cap as u64);
            let tail = &data[data.len() - cap..];
            for (i, byte) in tail.iter().enumerate() {
                self.buf[(self.start as usize + i) % cap] = *byte;
            }
            return;
        }
        let mut remaining = data;
        while !remaining.is_empty() {
            let pos = (self.end % cap as u64) as usize;
            let n = remaining.len().min(cap - pos);
            self.buf[pos..pos + n].copy_from_slice(&remaining[..n]);
            self.end += n as u64;
            remaining = &remaining[n..];
        }
        let overflow = self.end.saturating_sub(self.start + cap as u64);
        if overflow > 0 {
            self.start += overflow;
        }
    }

    /// `[from, end)` 的字节；`from` 落在已丢弃区间或越界时 None。
    fn range(&self, from: u64) -> Option<Vec<u8>> {
        if from < self.start || from > self.end {
            return None;
        }
        let cap = self.buf.len();
        let len = (self.end - from) as usize;
        let mut out = Vec::with_capacity(len);
        let mut offset = from;
        while offset < self.end {
            let pos = (offset % cap as u64) as usize;
            let n = ((self.end - offset) as usize).min(cap - pos);
            out.extend_from_slice(&self.buf[pos..pos + n]);
            offset += n as u64;
        }
        Some(out)
    }
}

// ── 客户端（有界队列 + 专职写线程）─────────────────────────────────────────

#[derive(Default)]
struct ClientQueue {
    /// F-TERM-43：只计实时 Data。初始回放不超过一个 ring，完整快照至多
    /// 一份在排队、一份正在写。Exit / CapWarning / Evicted 等控制帧不丢。
    frames: VecDeque<QueueItem>,
    bytes: usize,
}

enum QueueItem {
    Hello(Vec<u8>),
    Control(Vec<u8>),
    Data(Vec<u8>),
    /// SnapshotBegin、分块 Data、SnapshotEnd 一起出队，不能替换半截快照。
    Snapshot(Vec<u8>),
}

impl ClientQueue {
    fn drop_live_data(&mut self) {
        self.frames
            .retain(|item| !matches!(item, QueueItem::Data(_)));
        self.bytes = 0;
    }
}

struct Client {
    stream_id: usize,
    queue: Mutex<ClientQueue>,
    notify: Condvar,
    /// socket 写失败 / 被踢：队列照收（控制帧不丢），写线程退出
    dead: AtomicBool,
    /// 写线程收尾标记（宿主退出时置位，队列排空后写线程退出）
    closing: Arc<AtomicBool>,
    /// 连接的另一份 fd：被踢时 shutdown(Both) 唤醒阻塞在读循环里的旧线程
    shutdown: Mutex<Option<UnixStream>>,
}

enum PushResult {
    Queued,
    Overflow,
}

impl Client {
    fn new(stream_id: usize, closing: Arc<AtomicBool>, shutdown: UnixStream) -> Arc<Self> {
        Arc::new(Client {
            stream_id,
            queue: Mutex::new(ClientQueue::default()),
            notify: Condvar::new(),
            dead: AtomicBool::new(false),
            closing,
            shutdown: Mutex::new(Some(shutdown)),
        })
    }

    /// 写线程可能尚未启动。Hello 必须是首帧，Evicted 抢在积压之前；
    /// 由写线程送达后关闭，不能让读线程提前 shutdown。
    fn evict(&self) {
        let mut queue = self.queue.lock().unwrap_or_else(poisoned);
        let index = usize::from(matches!(queue.frames.front(), Some(QueueItem::Hello(_))));
        queue.frames.insert(
            index,
            QueueItem::Control(encode_frame(FrameType::Evicted, b"")),
        );
        self.dead.store(true, Ordering::SeqCst);
        self.notify.notify_all();
    }

    /// 控制帧及一次性的初始增量回放不参与积压丢弃。
    fn push_control(&self, frame: Vec<u8>) {
        let mut queue = self.queue.lock().unwrap_or_else(poisoned);
        queue.frames.push_back(QueueItem::Control(frame));
        self.notify.notify_all();
    }

    /// Data 帧；积压超限时丢弃既有 Data 帧（控制帧保留）并返回 Overflow
    /// （调用方随后补快照）。
    fn push_data(&self, frame: Vec<u8>) -> PushResult {
        let mut queue = self.queue.lock().unwrap_or_else(poisoned);
        if queue.bytes + frame.len() > CLIENT_QUEUE_LIMIT {
            queue.drop_live_data();
            return PushResult::Overflow;
        }
        queue.bytes += frame.len();
        queue.frames.push_back(QueueItem::Data(frame));
        self.notify.notify_all();
        PushResult::Queued
    }

    /// 给该客户端发一份当前屏幕快照（SnapshotBegin / 内容 / SnapshotEnd）。
    /// 在持有 parser 锁的临界区内调用：快照与 offset 必须一致。
    fn send_snapshot_locked(&self, parser: &vt100::Parser, offset_after: u64) {
        let mut snapshot = String::new();
        // 备用屏模式本身不在 state_formatted 里——先让客户端切进备用屏
        if parser.screen().alternate_screen() {
            snapshot.push_str("\x1b[?1049h");
        }
        snapshot.push_str(&parser.screen().state_formatted());
        let mut frames = encode_frame(FrameType::SnapshotBegin, b"");
        for chunk in snapshot.as_bytes().chunks(READ_CHUNK) {
            frames.extend(encode_frame(FrameType::Data, chunk));
        }
        frames.extend(encode_frame(
            FrameType::SnapshotEnd,
            &encode_snapshot_end(offset_after),
        ));

        // 手动请求和溢出共用此路径。替换尚未出队的快照，并丢掉已包含在
        // 新快照里的实时字节；原地替换保证快照仍排在其后的 Exit 之前。
        let mut queue = self.queue.lock().unwrap_or_else(poisoned);
        queue.drop_live_data();
        if let Some(pending) = queue
            .frames
            .iter_mut()
            .find(|item| matches!(item, QueueItem::Snapshot(_)))
        {
            *pending = QueueItem::Snapshot(frames);
        } else {
            queue.frames.push_back(QueueItem::Snapshot(frames));
        }
        self.notify.notify_all();
    }
}

fn poisoned<T>(err: std::sync::PoisonError<T>) -> T {
    err.into_inner()
}

// ── 宿主共享状态 ──────────────────────────────────────────────────────────

/// F-TERM-28/41：屏幕模型（vt100）与环形缓冲同锁同临界区——reader 的
/// 「喂模型 / 入缓冲 / 推客户端」三步原子，attach 的「回放决策 / 安装」
/// 原子；全局锁序恒为 writer → master → screen → client_slot → queue，不存在
/// ring↔parser 的嵌套（此前 attach 快照路径 ring→parser 与
/// snapshot_to_current 的 parser→ring 互为反转，ABBA 死锁后 exec 永远
/// Running）。
struct ScreenState {
    parser: vt100::Parser,
    ring: RingBuf,
}

struct HostShared {
    screen: Mutex<ScreenState>,
    /// 当前唯一客户端；被踢/断开后清空（只清自己那一条）
    client_slot: Mutex<Option<Arc<Client>>>,
    /// 子进程终态（Exit 帧形状）——宽限期内连入的客户端补发
    exit_info: Mutex<Option<pty_proto::ExitFrame>>,
    /// 终态收口结果（wait 线程在宽限结束后发布；主循环见值即返回）
    outcome: Mutex<Option<PtyHostOutcome>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    /// PTY 输入端（KTD1：只取一次、始终持有，drop 会向 TUI 写 \n^D——宿主
    /// 状态整体 leak，不析构）
    writer: Mutex<Box<dyn Write + Send>>,
    /// Stop decisions and exit observation are serialized. Once observed,
    /// cleanup cannot change the terminal classification or accept late stops.
    lifecycle: Mutex<LifecycleState>,
    /// uid 校验（KTD2：getpeereid；测试注入模拟跨用户对端）
    uid_check: UidCheck,
    exec_id: String,
    closing: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

impl HostShared {
    fn apply_resize(&self, cols: u16, rows: u16) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        if let Err(err) = self.master.lock().unwrap_or_else(poisoned).resize(size) {
            eprintln!("pty resize 失败：{err}");
        }
        self.resize_model(cols, rows);
    }

    /// 只改屏幕模型尺寸（PTY 不动）。
    fn resize_model(&self, cols: u16, rows: u16) {
        let (rows, cols) = (
            std::num::NonZeroU16::new(rows.max(1)).expect("rows >= 1"),
            std::num::NonZeroU16::new(cols.max(1)).expect("cols >= 1"),
        );
        self.screen
            .lock()
            .unwrap_or_else(poisoned)
            .parser
            .set_size(rows, cols);
    }

    /// 只改 PTY 尺寸（屏幕模型不动——F-TERM-29：强制重绘的过渡尺寸不得进
    /// vt100，否则每行最后一列被截掉且恢复不回）。
    fn resize_pty_only(&self, cols: u16, rows: u16) {
        let size = PtySize {
            rows: rows.max(1),
            cols: cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        };
        if let Err(err) = self.master.lock().unwrap_or_else(poisoned).resize(size) {
            eprintln!("pty resize 失败：{err}");
        }
    }

    /// writer 串行化接管与输入。先排好回放再一次性替换 slot；即便两个
    /// Hello 同时到达，后一个也一定会踢掉前一个。F-TERM-28/37/41：
    /// screen 锁保证回放与实时流之间不重不漏，ReplayEnd 先于实时字节。
    fn attach(&self, client: &Arc<Client>, hello: &HelloClient) -> bool {
        let _input = self.writer.lock().unwrap_or_else(poisoned);
        self.apply_resize(hello.cols, hello.rows);
        let screen = self.screen.lock().unwrap_or_else(poisoned);
        let delta = screen.ring.range(hello.last_offset);
        let forced_redraw = delta.is_none();
        let reply = HelloServer {
            proto: pty_proto::PROTO_VERSION,
            shim_version: env!("CARGO_PKG_VERSION").to_string(),
            exec_id: self.exec_id.clone(),
            offset: if forced_redraw {
                screen.ring.end
            } else {
                hello.last_offset
            },
            generation: 0,
        };
        client
            .queue
            .lock()
            .unwrap_or_else(poisoned)
            .frames
            .push_back(QueueItem::Hello(encode_frame(
                FrameType::Hello,
                &pty_proto::encode_hello_server(&reply),
            )));
        if let Some(delta) = delta {
            for chunk in delta.chunks(READ_CHUNK) {
                client.push_control(encode_frame(FrameType::Data, chunk));
            }
            client.push_control(encode_frame(FrameType::ReplayEnd, b""));
        } else {
            client.send_snapshot_locked(&screen.parser, screen.ring.end);
        }
        {
            let mut slot = self.client_slot.lock().unwrap_or_else(poisoned);
            if let Some(old) = slot.replace(client.clone()) {
                old.evict();
            }
            // 与 wait 线程在同一 slot 锁下交接，宽限期重连只发一次 Exit。
            if let Some(exit) = self.exit_info.lock().unwrap_or_else(poisoned).as_ref() {
                client.push_control(encode_frame(FrameType::Exit, &encode_exit(exit)));
            }
        }
        drop(screen);
        if forced_redraw {
            self.resize_pty_only(hello.cols.saturating_sub(1), hello.rows);
        }
        forced_redraw
    }

    /// 持有 writer 后才检查归属，操作结束前禁止接管。实际写入时不持有
    /// screen、slot 或 queue 锁，PTY 满时释放 writer 并在重试前重新验证。
    fn input_if_current(&self, client: &Client) -> Option<MutexGuard<'_, Box<dyn Write + Send>>> {
        let writer = self.writer.lock().unwrap_or_else(poisoned);
        let current = self
            .client_slot
            .lock()
            .unwrap_or_else(poisoned)
            .as_ref()
            .is_some_and(|current| current.stream_id == client.stream_id);
        (current && !client.dead.load(Ordering::SeqCst)).then_some(writer)
    }

    fn write_input(&self, client: &Client, mut bytes: &[u8]) -> bool {
        while !bytes.is_empty() {
            let Some(mut writer) = self.input_if_current(client) else {
                return false;
            };
            match writer.write(bytes) {
                Ok(0) => return false,
                Ok(n) => bytes = &bytes[n..],
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    drop(writer);
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return false,
            }
        }
        true
    }

    fn resize_if_current(&self, client: &Client, cols: u16, rows: u16) -> bool {
        let Some(_input) = self.input_if_current(client) else {
            return false;
        };
        self.apply_resize(cols, rows);
        true
    }
}

/// 每连接的处理（在独立线程里跑：accept 线程不被慢客户端拖住）。
fn handle_client(shared: &'static HostShared, mut stream: UnixStream) {
    // KTD2：对端 uid 校验（注入缝见 run_host 的 uid_check）——与本进程属主
    // 的 uid（getuid）比对，不匹配直接关闭。
    let own_uid = unsafe { libc::getuid() };
    if (shared.uid_check)(&stream) != Some(own_uid) {
        return;
    }
    stream
        .set_read_timeout(Some(HELLO_TIMEOUT))
        .map_err(|err| eprintln!("pty socket set_read_timeout: {err}"))
        .ok();
    let Some((FrameType::Hello, payload)) = pty_proto::read_frame(&mut stream).ok().flatten()
    else {
        return;
    };
    let Some(hello) = decode_hello_client(&payload) else {
        return;
    };
    if hello.proto != pty_proto::PROTO_VERSION {
        // F-TERM-49：先回一帧带本端版本的 Hello 再关闭——客户端能区分
        // 「协议不兼容」（shim 活着）与「socket 悬空」（连不上/EOF 无应答）
        let _ = pty_proto::write_frame(
            &mut stream,
            FrameType::Hello,
            &pty_proto::encode_hello_server(&HelloServer {
                proto: pty_proto::PROTO_VERSION,
                shim_version: env!("CARGO_PKG_VERSION").to_string(),
                exec_id: shared.exec_id.clone(),
                offset: 0,
                generation: 0,
            }),
        );
        return;
    }

    // 克隆任一 fd 失败时不能影响现有客户端。
    let (Ok(shutdown_handle), Ok(writer_stream)) = (stream.try_clone(), stream.try_clone()) else {
        return;
    };
    let client = Client::new(next_stream_id(), shared.closing.clone(), shutdown_handle);
    let forced_redraw = shared.attach(&client, &hello);
    spawn_writer_thread(client.clone(), writer_stream);

    // KTD3：快照之后用 cols−1、cols 两次真实尺寸变化强制 TUI 重绘。
    // F-TERM-29：过渡尺寸只进 PTY（进 vt100 会截掉每行最后一列且恢复不
    // 回），且两次 resize 间隔 60ms——背靠背时 Node/Ink 只见到一次相同尺寸
    // 的 SIGWINCH，不触发重绘。
    if forced_redraw {
        std::thread::sleep(Duration::from_millis(60));
        // 等待期间可能已被接管，不能用旧尺寸覆盖新客户端。
        shared.resize_if_current(&client, hello.cols, hello.rows);
    }

    stream
        .set_read_timeout(None)
        .map_err(|err| eprintln!("pty socket clear read timeout: {err}"))
        .ok();
    while let Ok(Some((kind, payload))) = pty_proto::read_frame(&mut stream) {
        match kind {
            FrameType::Data if !shared.write_input(&client, &payload) => break,
            FrameType::Resize
                if decode_resize(&payload).is_some_and(|resize| {
                    !shared.resize_if_current(&client, resize.cols, resize.rows)
                }) =>
            {
                break
            }
            FrameType::SnapshotRequest => {
                let Some(_input) = shared.input_if_current(&client) else {
                    break;
                };
                let screen = shared.screen.lock().unwrap_or_else(poisoned);
                client.send_snapshot_locked(&screen.parser, screen.ring.end);
            }
            _ => {}
        }
    }
    // 被踢后即便读到了缓冲的输入，也必须由写线程先发 Evicted 再关闭。
    let mut slot = shared.client_slot.lock().unwrap_or_else(poisoned);
    if slot
        .as_ref()
        .is_none_or(|current| current.stream_id != client.stream_id)
    {
        return;
    }
    *slot = None;
    drop(slot);
    client.dead.store(true, Ordering::SeqCst);
    let shutdown = client.shutdown.lock().unwrap_or_else(poisoned).take();
    if let Some(stream) = shutdown {
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }
}

fn spawn_writer_thread(client: Arc<Client>, mut stream: UnixStream) {
    std::thread::spawn(move || {
        // 仍在使用的客户端可以暂停消费；被踢且永远不读的客户端不能
        // 永远占着写线程、socket 和队列。
        let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
        'writer: loop {
            // 下一帧（dead 置位时仍先排空队列——Evicted 必须送达）
            let frame = {
                let mut queue = client.queue.lock().unwrap_or_else(poisoned);
                loop {
                    if let Some(item) = queue.frames.pop_front() {
                        if let QueueItem::Data(bytes) = &item {
                            queue.bytes = queue.bytes.saturating_sub(bytes.len());
                        }
                        break Some(match item {
                            QueueItem::Hello(frame)
                            | QueueItem::Control(frame)
                            | QueueItem::Data(frame)
                            | QueueItem::Snapshot(frame) => frame,
                        });
                    }
                    if client.dead.load(Ordering::SeqCst) || client.closing.load(Ordering::SeqCst) {
                        break None;
                    }
                    let (guard, _) = client
                        .notify
                        .wait_timeout(queue, Duration::from_millis(200))
                        .unwrap_or_else(poisoned);
                    queue = guard;
                }
            };
            let Some(frame) = frame else {
                break;
            };
            let mut bytes = frame.as_slice();
            while !bytes.is_empty() {
                match stream.write(bytes) {
                    Ok(n) if n > 0 => bytes = &bytes[n..],
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) && !client.dead.load(Ordering::SeqCst)
                            && !client.closing.load(Ordering::SeqCst) =>
                    {
                        continue
                    }
                    _ => {
                        client.dead.store(true, Ordering::SeqCst);
                        break 'writer;
                    }
                }
            }
        }
        // 写线程收尾即关闭连接：唤醒本连接阻塞在读循环里的线程（被踢 /
        // 客户端断开两条路径都经此收口）
        let _ = stream.shutdown(std::net::Shutdown::Both);
        if let Some(handle) = client.shutdown.lock().unwrap_or_else(poisoned).take() {
            let _ = handle.shutdown(std::net::Shutdown::Both);
        }
    });
}

static STREAM_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn next_stream_id() -> usize {
    STREAM_ID.fetch_add(1, Ordering::Relaxed)
}

// ── uid 校验（KTD2）───────────────────────────────────────────────────────

/// uid 校验的可注入实现（测试里模拟跨用户对端）。返回 None = 读不出。
type UidCheck = Box<dyn Fn(&UnixStream) -> Option<u32> + Send + Sync>;

/// KTD2 生产实现：`getpeereid`。
fn getpeereid_of(stream: &UnixStream) -> Option<u32> {
    use std::os::unix::io::AsRawFd;
    let mut uid: libc::uid_t = 0;
    let mut _gid: libc::gid_t = 0;
    // SAFETY: 只读系统调用；fd 来自已 accept 的 UDS
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut _gid) };
    (rc == 0).then_some(uid)
}

/// Shared by the waiter and control loop; never held across a blocking wait.
#[derive(Default)]
struct LifecycleState {
    exit_observed: bool,
    requested_kill: Option<KillReason>,
    escalated: bool,
    requested_at: Option<Instant>,
}

struct BoundSocket(PathBuf);

impl Drop for BoundSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// portable-pty 的 Unix 读写端都是 master 的 dup，文件状态标志共享。
/// 子进程不读输入时，不能让一次阻塞写永远卡住后续接管。
fn nonblocking_master(master: &dyn MasterPty) -> Result<RawFd, String> {
    let fd = master.as_raw_fd().ok_or("pty master 无 fd")?;
    // SAFETY: fd 由仍存活的 master 持有；保留既有文件状态标志。
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(format!(
                "pty nonblocking: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(fd)
}

/// 运行 PTY 宿主直到 harness 终态 + socket 宽限结束。**阻塞**（shim 主体
/// 线程调用；停止标志与时长上限在本循环里轮询）。
///
/// - `stop`：外部停止请求（SIGTERM 处理函数置位）。
/// - `max_duration`：None = 不限时（KTD5）。
/// - `screen_path`：终态最后一屏的落盘位置（`<execId>.screen`，0600）。
/// - `on_spawned`：子进程拉起后回调（shim 落 pid + 起始身份 → Running）。
#[allow(clippy::too_many_arguments)]
pub fn run_host(
    spec: &PtySpawnSpec,
    runtime_dir: &Path,
    exec_id: &str,
    screen_path: &Path,
    stop: &AtomicBool,
    max_duration: Option<Duration>,
    uid_check: Option<UidCheck>,
    on_spawned: &dyn Fn(u32),
) -> Result<PtyHostOutcome, String> {
    // KTD2：bind 前建目录（0700）并清掉遗留 socket
    let dir = socket_dir(runtime_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create pty dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let socket = socket_path(runtime_dir, exec_id);
    let _ = std::fs::remove_file(&socket);

    let listener = UnixListener::bind(&socket).map_err(|e| format!("bind pty socket: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600));
    }
    // 启动失败也必须移除已经 bind 的 socket；成功时移交 wait 线程。
    let socket = BoundSocket(socket);

    // KTD10：登录 shell 承载，参数按位置传递。Pi 的 Node 路径在 shell
    // 初始化后加入 PATH，避免被 shell 配置覆盖。
    let mut command = CommandBuilder::new(&spec.shell);
    command.arg("-l");
    command.arg("-i");
    command.arg("-c");
    let node_bin = omt_harness::harness::pi_node_bin_dir(&spec.program);
    command.arg(if node_bin.is_some() {
        r#"node_bin=$1; shift; PATH="$node_bin:$PATH" exec "$0" "$@""#
    } else {
        r#"exec "$0" "$@""#
    });
    command.arg(&spec.program);
    command.args(node_bin);
    command.args(&spec.args);
    command.cwd(&spec.cwd);
    for (key, value) in &spec.env {
        command.env(key, value);
    }

    let pty_system = portable_pty::native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: spec.rows.max(1),
            cols: spec.cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("openpty: {e}"))?;
    // spawn 前准备好所有可能失败的 fd，避免中途返回后子进程无人收割。
    let master_fd = nonblocking_master(pair.master.as_ref())?;
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("clone pty reader: {e}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("take pty writer: {e}"))?;

    let mut child: Box<dyn Child + Send + Sync> = pair
        .slave
        .spawn_command(command)
        .map_err(|e| format!("pty spawn {}: {e}", spec.program.display()))?;
    // slave 立即 drop：master 是唯一持有者（子进程经 TIOCSCTTY 拿到控制终端）
    drop(pair.slave);
    let Some(pid) = child.process_id() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("pty child 无 pid".into());
    };
    on_spawned(pid);

    let parser = vt100::Parser::new(
        std::num::NonZeroU16::new(spec.rows.max(1)).expect("rows >= 1"),
        std::num::NonZeroU16::new(spec.cols.max(1)).expect("cols >= 1"),
        0,
    );

    // KTD1：宿主状态整体 leak——writer 绝不 drop（drop 会向 TUI 写 \n^D）；
    // 进程退出时随进程回收。
    let shared: &'static HostShared = Box::leak(Box::new(HostShared {
        screen: Mutex::new(ScreenState {
            parser,
            ring: RingBuf::new(RING_CAPACITY),
        }),
        client_slot: Mutex::new(None),
        exit_info: Mutex::new(None),
        outcome: Mutex::new(None),
        master: Mutex::new(pair.master),
        writer: Mutex::new(writer),
        lifecycle: Mutex::new(LifecycleState::default()),
        closing: Arc::new(AtomicBool::new(false)),
        done: Arc::new(AtomicBool::new(false)),
        uid_check: uid_check.unwrap_or_else(|| Box::new(getpeereid_of)),
        exec_id: exec_id.to_string(),
    }));

    // reader 线程：PTY 输出 → vt100 + 环形缓冲 + 当前客户端
    {
        let reader = std::thread::spawn(move || {
            let mut reader = reader;
            let mut buf = vec![0u8; READ_CHUNK];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break, // EOF（孙进程可能仍持有 slave——wait 线程才是权威）
                    Ok(n) => {
                        let chunk = &buf[..n];
                        // F-TERM-41：三步在同一 screen 临界区（客户端推送在内）
                        // ——attach 的回放/安装要么全在本次推送前、要么全在后，
                        // 字节 C 不会既进回放又进实时流，也不存在快照含 C 而
                        // offset 不含的错位。
                        let mut screen = shared.screen.lock().unwrap_or_else(poisoned);
                        screen.parser.process(chunk);
                        screen.ring.push(chunk);
                        if let Some(client) =
                            shared.client_slot.lock().unwrap_or_else(poisoned).clone()
                        {
                            if let PushResult::Overflow =
                                client.push_data(encode_frame(FrameType::Data, chunk))
                            {
                                client.send_snapshot_locked(&screen.parser, screen.ring.end);
                            }
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        let mut fd = libc::pollfd {
                            fd: master_fd,
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        // SAFETY: master 与宿主同寿，fd 指向单个有效 pollfd。
                        if unsafe { libc::poll(&mut fd, 1, -1) } < 0
                            && std::io::Error::last_os_error().kind()
                                != std::io::ErrorKind::Interrupted
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        let _ = reader; // JoinHandle 析构不 join：进程退出时随线程结束
    }

    // wait 线程：退出唯一权威
    {
        let cleanup_process_group = spec.cleanup_process_group;
        let screen_path = screen_path.to_path_buf();
        std::thread::spawn(move || {
            let (status, requested) = loop {
                let mut lifecycle = shared.lifecycle.lock().unwrap_or_else(poisoned);
                let status = match child.try_wait() {
                    Ok(Some(status)) => Ok(status),
                    Err(err) => Err(err),
                    Ok(None) => {
                        drop(lifecycle);
                        std::thread::sleep(HOST_TICK);
                        continue;
                    }
                };
                // The same lock guards stop/timeout signaling. Freeze the
                // classification before the post-exit process-group sweep.
                lifecycle.exit_observed = true;
                break (status, lifecycle.requested_kill);
            };
            let (code, signal) = match &status {
                Ok(status) => (
                    if status.success() {
                        Some(0)
                    } else if status.signal().is_none() {
                        Some(status.exit_code() as i32)
                    } else {
                        None
                    },
                    status.signal().map(str::to_string),
                ),
                Err(err) => (None, Some(format!("wait 失败: {err}"))),
            };
            let outcome = if let Some(reason) = requested {
                PtyHostOutcome {
                    code: None,
                    kill_reason: Some(reason),
                    failed_detail: None,
                }
            } else if let Some(signal) = &signal {
                PtyHostOutcome {
                    code: None,
                    kill_reason: None,
                    failed_detail: Some(format!("harness 被信号终止：{signal}")),
                }
            } else {
                PtyHostOutcome {
                    code,
                    kill_reason: None,
                    failed_detail: None,
                }
            };
            if cleanup_process_group {
                kill_pgroup(pid, libc::SIGTERM);
                std::thread::sleep(Duration::from_millis(500));
                kill_pgroup(pid, libc::SIGKILL);
            }

            // 最后一屏（0600，随 agent 删除；R28 只读回放）——锁内生成、锁外
            // 写盘（IO 不占 screen 临界区）
            {
                let screen_text = {
                    let screen = shared.screen.lock().unwrap_or_else(poisoned);
                    let mut text = String::new();
                    if screen.parser.screen().alternate_screen() {
                        text.push_str("\x1b[?1049h");
                    }
                    text.push_str(&screen.parser.screen().state_formatted());
                    text
                };
                if let Err(err) = write_private(&screen_path, screen_text.as_bytes()) {
                    eprintln!("写 .screen 失败：{err}");
                }
            }

            let exit_frame = pty_proto::ExitFrame {
                code: outcome.code,
                signal: None,
                kill_reason: outcome
                    .kill_reason
                    .as_ref()
                    .map(crate::executor::KillReason::key),
            };
            {
                let slot = shared.client_slot.lock().unwrap_or_else(poisoned);
                if let Some(client) = slot.as_ref() {
                    client.push_control(encode_frame(FrameType::Exit, &encode_exit(&exit_frame)));
                }
                *shared.exit_info.lock().unwrap_or_else(poisoned) = Some(exit_frame);
            }

            // KTD2：保留 socket EXIT_SOCKET_GRACE，让重连客户端拿到终态
            std::thread::sleep(EXIT_SOCKET_GRACE);
            shared.closing.store(true, Ordering::SeqCst);
            shared.done.store(true, Ordering::SeqCst);
            drop(socket);
            *shared.outcome.lock().unwrap_or_else(poisoned) = Some(outcome);
            // closing 置位后写线程自行退出；reader 可能仍阻塞在读（孙进程
            // 持有 slave）——进程退出时随之结束
        });
    }

    // accept 线程：done 后停止接收新连接
    {
        let done = shared.done.clone();
        std::thread::spawn(move || {
            // F-TERM-74：incoming() 在 Err 后继续迭代——瞬时错误（ECONNABORTED）
            // 只记日志继续；持续错误（EMFILE 等 fd 耗尽）按 50ms→1s 指数退避，
            // 不空转烧 CPU / 刷爆 shim.log，fd 恢复后自动回到满速
            let mut backoff = Duration::from_millis(0);
            for stream in listener.incoming() {
                if done.load(Ordering::SeqCst) {
                    break;
                }
                match stream {
                    Ok(stream) => {
                        backoff = Duration::from_millis(0);
                        std::thread::spawn(move || handle_client(shared, stream));
                    }
                    Err(err) => {
                        eprintln!("pty accept 失败（继续监听）：{err}");
                        backoff = if backoff.is_zero() {
                            Duration::from_millis(50)
                        } else {
                            (backoff * 2).min(Duration::from_secs(1))
                        };
                        std::thread::sleep(backoff);
                    }
                }
            }
        });
    }

    // 宿主主循环（调用线程）：停止请求 + 时长上限（R31：距上限 ≤5 分钟时
    // 一次性 CapWarning——无客户端在场不置位，面板接上后补发）+ 终态收割
    // F-TERM-46：checked_add——上游校验 notwithstanding，防御性避免超大
    // Duration 令 Instant 加法 panic（shim 直接崩、exec 永不收口）
    let deadline = max_duration.and_then(|d| Instant::now().checked_add(d));
    let mut cap_warned = false;
    loop {
        let outcome = shared.outcome.lock().unwrap_or_else(poisoned).clone();
        let mut lifecycle = shared.lifecycle.lock().unwrap_or_else(poisoned);
        if !lifecycle.exit_observed {
            if let Some(deadline) = deadline {
                let remain = deadline.saturating_duration_since(Instant::now());
                if remain <= CAP_WARNING_LEAD && !cap_warned {
                    if let Some(client) = shared.client_slot.lock().unwrap_or_else(poisoned).clone()
                    {
                        client.push_control(encode_frame(
                            FrameType::CapWarning,
                            &pty_proto::encode_cap_warning(remain.as_secs()),
                        ));
                        cap_warned = true;
                    }
                }
            }
            let reason = if stop.load(Ordering::SeqCst) {
                Some(KillReason::User)
            } else {
                deadline
                    .filter(|d| Instant::now() >= *d)
                    .map(|_| KillReason::MaxDuration)
            };
            if reason.is_some() && lifecycle.requested_kill.is_none() {
                lifecycle.requested_kill = reason;
                lifecycle.requested_at = Some(Instant::now());
                // KTD1：SIGHUP + TERM（让 harness 保存会话），宽限后 KILL
                kill_pgroup(pid, libc::SIGHUP);
                kill_pgroup(pid, libc::SIGTERM);
            }
        }
        // A stop accepted before exit still owes the existing KILL escalation
        // for unsupervised providers. Supervised providers instead finish their
        // explicit post-exit group sweep; neither path accepts a new stop.
        if lifecycle.requested_kill.is_some()
            && !lifecycle.escalated
            && (!lifecycle.exit_observed || !spec.cleanup_process_group)
            && lifecycle
                .requested_at
                .is_some_and(|at| at.elapsed() >= KILL_GRACE)
        {
            kill_pgroup(pid, libc::SIGKILL);
            lifecycle.escalated = true;
        }
        drop(lifecycle);
        // Finish any due escalation before returning the published outcome.
        if let Some(outcome) = outcome {
            return Ok(outcome);
        }
        std::thread::sleep(HOST_TICK);
    }
}

fn kill_pgroup(pid: u32, sig: i32) {
    let Ok(pgid) = i32::try_from(pid) else {
        return;
    };
    // SAFETY: 仅发送信号；pgid 来自本宿主 spawn 的子进程（setsid 后 pgid == pid）
    unsafe {
        libc::kill(-pgid, sig);
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_failure_removes_bound_socket() {
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let spec = PtySpawnSpec {
            shell: tmp.path().join("missing-shell"),
            program: "/bin/sh".into(),
            args: vec![],
            env: Default::default(),
            cwd: tmp.path().into(),
            cols: 80,
            rows: 24,
            cleanup_process_group: false,
        };
        let err = run_host(
            &spec,
            tmp.path(),
            "spawn-failure",
            &tmp.path().join("screen"),
            &AtomicBool::new(false),
            None,
            None,
            &|_| panic!("unexpected spawn"),
        )
        .unwrap_err();
        assert!(err.contains("pty spawn"), "{err}");
        assert!(!socket_path(tmp.path(), "spawn-failure").exists());
    }

    #[test]
    fn concurrent_attachments_evict_every_loser_and_reject_stale_input() {
        use std::sync::{mpsc, Barrier};

        // 模拟 PTY 已满，客户端在写入一帧的中途被接管。
        struct Input {
            stalled: mpsc::SyncSender<()>,
            blocked: Arc<AtomicBool>,
            accepted: Arc<Mutex<Vec<u8>>>,
        }
        impl Write for Input {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if self.blocked.load(Ordering::SeqCst) {
                    let _ = self.stalled.try_send(());
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }
                self.accepted.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (stalled, wait_stalled) = mpsc::sync_channel(1);
        let blocked = Arc::new(AtomicBool::new(true));
        let accepted = Arc::new(Mutex::new(Vec::new()));
        let pair = portable_pty::native_pty_system()
            .openpty(PtySize::default())
            .unwrap();
        let shared = HostShared {
            screen: Mutex::new(ScreenState {
                parser: vt100::Parser::default(),
                ring: RingBuf::new(32),
            }),
            client_slot: Mutex::new(None),
            exit_info: Mutex::new(None),
            outcome: Mutex::new(None),
            master: Mutex::new(pair.master),
            writer: Mutex::new(Box::new(Input {
                stalled,
                blocked: blocked.clone(),
                accepted: accepted.clone(),
            })),
            lifecycle: Mutex::new(LifecycleState::default()),
            closing: Arc::new(AtomicBool::new(false)),
            done: Arc::new(AtomicBool::new(false)),
            uid_check: Box::new(getpeereid_of),
            exec_id: "takeover".into(),
        };
        let make_client = || {
            Client::new(
                next_stream_id(),
                shared.closing.clone(),
                UnixStream::pair().unwrap().0,
            )
        };
        let hello = |cols, last_offset| HelloClient {
            proto: pty_proto::PROTO_VERSION,
            cols,
            rows: 24,
            last_offset,
        };
        let old = make_client();
        assert!(shared.attach(&old, &hello(80, u64::MAX)));
        let first = make_client();
        let second = make_client();
        let start = Barrier::new(2);
        let attach = |client: &Arc<Client>, cols| {
            start.wait();
            assert!(!shared.attach(client, &hello(cols, 0)));
        };
        std::thread::scope(|scope| {
            let pending = scope.spawn(|| shared.write_input(&old, b"pending"));
            wait_stalled.recv_timeout(Duration::from_secs(5)).unwrap();
            let other = scope.spawn(|| attach(&first, 100));
            attach(&second, 120);
            other.join().unwrap();
            blocked.store(false, Ordering::SeqCst);
            assert!(!pending.join().unwrap());
        });
        let current = shared.client_slot.lock().unwrap().clone().unwrap();
        let (loser, cols) = if Arc::ptr_eq(&current, &first) {
            (&second, 100)
        } else {
            (&first, 120)
        };
        for stale in [&old, loser] {
            assert!(stale.dead.load(Ordering::SeqCst));
            // 两次接管都发生在写线程启动前，Evicted 也不能越过 Hello。
            let queue = stale.queue.lock().unwrap();
            assert!(matches!(queue.frames.front(), Some(QueueItem::Hello(_))));
            assert!(
                matches!(queue.frames.get(1), Some(QueueItem::Control(frame)) if *frame == encode_frame(FrameType::Evicted, b""))
            );
            drop(queue);
            assert!(!shared.write_input(stale, b"stale"));
            // 也包括旧快照延迟 60ms 后的恢复尺寸。
            assert!(!shared.resize_if_current(stale, 80, 24));
        }
        assert_eq!(shared.master.lock().unwrap().get_size().unwrap().cols, cols);
        assert!(shared.resize_if_current(&current, 110, 30));
        assert_eq!(shared.master.lock().unwrap().get_size().unwrap().cols, 110);
        assert!(shared.write_input(&current, b"current"));
        assert_eq!(&*accepted.lock().unwrap(), b"current");
    }

    #[test]
    fn stalled_socket_keeps_one_pending_snapshot_and_preserves_controls() {
        let (mut stream, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // 填满真实 socket，确保第一份快照在写线程手中，不靠 sleep 猜调度。
        stream.set_nonblocking(true).unwrap();
        let mut filled = 0;
        loop {
            match stream.write(&[0; 8192]) {
                Ok(0) => panic!("socket closed"),
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("{e}"),
            }
        }
        stream.set_nonblocking(false).unwrap();
        let client = Client::new(
            next_stream_id(),
            Arc::new(AtomicBool::new(false)),
            stream.try_clone().unwrap(),
        );
        let mut parser = vt100::Parser::default();
        parser.process(b"first");
        client.send_snapshot_locked(&parser, 1);
        spawn_writer_thread(client.clone(), stream);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !client.queue.lock().unwrap().frames.is_empty() {
            assert!(Instant::now() < deadline, "writer did not dequeue snapshot");
            std::thread::yield_now();
        }
        client.push_control(encode_frame(FrameType::CapWarning, b"warning"));
        let big = encode_frame(FrameType::Data, &vec![b'x'; CLIENT_QUEUE_LIMIT / 2]);
        for offset in 2..=10 {
            assert!(matches!(client.push_data(big.clone()), PushResult::Queued));
            assert!(matches!(
                client.push_data(big.clone()),
                PushResult::Overflow
            ));
            parser.process(b"x");
            client.send_snapshot_locked(&parser, offset);
        }
        client.push_control(encode_frame(FrameType::Exit, b"exit"));
        // 手动快照同样必须替换旧快照，且不能越过之前已经排在其后的 Exit。
        parser.process(b"last");
        client.send_snapshot_locked(&parser, 11);
        {
            let queue = client.queue.lock().unwrap();
            assert_eq!(queue.bytes, 0);
            assert_eq!(queue.frames.len(), 3);
            assert!(matches!(queue.frames.get(1), Some(QueueItem::Snapshot(_))));
        }
        peer.read_exact(&mut vec![0; filled]).unwrap();
        let mut read = || pty_proto::read_frame(&mut peer).unwrap().unwrap();
        for (offset, marker) in [(1, "first"), (11, "last")] {
            assert_eq!(read().0, FrameType::SnapshotBegin);
            let (kind, data) = read();
            assert_eq!(kind, FrameType::Data);
            assert!(String::from_utf8_lossy(&data).contains(marker));
            let (kind, payload) = read();
            assert_eq!(kind, FrameType::SnapshotEnd);
            assert_eq!(pty_proto::decode_snapshot_end(&payload), Some(offset));
            if offset == 1 {
                assert_eq!(read().0, FrameType::CapWarning);
            }
        }
        assert_eq!(read().0, FrameType::Exit);
        client.closing.store(true, Ordering::SeqCst);
        client.notify.notify_all();
        assert_eq!(pty_proto::read_frame(&mut peer).unwrap(), None);
    }

    #[test]
    fn pty_runs_pi_with_sibling_node() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let bin = tmp.path().join("node bin");
        std::fs::create_dir(&bin).unwrap();
        symlink("/bin/sh", bin.join("node")).unwrap();
        let pi = bin.join("pi");
        std::fs::write(
            &pi,
            "#!/usr/bin/env node\n[ \"$#\" -eq 1 ] && [ \"$1\" = 'argument with spaces' ]\n",
        )
        .unwrap();
        std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o755)).unwrap();
        let spec = PtySpawnSpec {
            shell: "/bin/sh".into(),
            program: pi,
            args: vec!["argument with spaces".into()],
            env: [("PATH".into(), "/usr/bin:/bin".into())].into(),
            cwd: tmp.path().into(),
            cols: 80,
            rows: 24,
            cleanup_process_group: false,
        };
        let outcome = run_host(
            &spec,
            tmp.path(),
            "exec-pi-node",
            &tmp.path().join("screen"),
            &AtomicBool::new(false),
            Some(Duration::from_secs(10)),
            None,
            &|_| {},
        )
        .unwrap();
        assert_eq!(outcome.code, Some(0), "{outcome:?}");
    }

    fn exit_then_stop_during_group_cleanup(code: i32) -> PtyHostOutcome {
        let tmp = tempfile::Builder::new()
            .prefix("omt-pty-exit-")
            .tempdir_in("/tmp")
            .unwrap();
        let cleaning = tmp.path().join("cleaning");
        let ready = tmp.path().join("ready");
        let script = r#"
trap '' HUP
(
    trap 'echo cleanup > "$1"' TERM
    echo ready > "$2"
    while :; do sleep 0.01; done
) &
while [ ! -f "$2" ]; do sleep 0.01; done
exit "$3"
"#;
        let spec = PtySpawnSpec {
            shell: "/bin/sh".into(),
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                script.into(),
                "pty-exit-test".into(),
                cleaning.display().to_string(),
                ready.display().to_string(),
                code.to_string(),
            ],
            env: Default::default(),
            cwd: tmp.path().into(),
            cols: 80,
            rows: 24,
            cleanup_process_group: true,
        };
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let host = scope.spawn(|| {
                run_host(
                    &spec,
                    tmp.path(),
                    "exec-cleanup",
                    &tmp.path().join("screen"),
                    &stop,
                    None,
                    None,
                    &|_| {},
                )
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while !cleaning.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            // Only the host's post-exit sweep sends TERM: this marker proves
            // child exit was observed before the stop request, without sleeps
            // that guess when child.wait completed.
            let observed_cleanup = cleaning.exists();
            stop.store(true, Ordering::SeqCst);
            let outcome = host.join().unwrap().unwrap();
            assert!(observed_cleanup, "post-exit group sweep was not reached");
            outcome
        })
    }

    #[test]
    fn late_stop_during_group_cleanup_preserves_success() {
        assert_eq!(
            exit_then_stop_during_group_cleanup(0),
            PtyHostOutcome {
                code: Some(0),
                kill_reason: None,
                failed_detail: None,
            }
        );
    }

    #[test]
    fn late_stop_during_group_cleanup_preserves_failure() {
        assert_eq!(
            exit_then_stop_during_group_cleanup(7),
            PtyHostOutcome {
                code: Some(7),
                kill_reason: None,
                failed_detail: None,
            }
        );
    }

    #[test]
    fn accepted_stop_still_escalates_after_unsupervised_leader_exits() {
        use std::sync::atomic::AtomicU32;
        let tmp = tempfile::Builder::new()
            .prefix("omt-pty-stop-")
            .tempdir_in("/tmp")
            .unwrap();
        let grandchild_file = tmp.path().join("grandchild");
        let spec = PtySpawnSpec {
            shell: "/bin/sh".into(),
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                r#"
trap '' HUP
trap 'exit 0' TERM
/bin/sh -c 'trap "" HUP TERM; echo $$ > "$1"; exec sleep 30' grandchild "$1" &
while :; do sleep 0.01; done
"#
                .into(),
                "pty-stop-test".into(),
                grandchild_file.display().to_string(),
            ],
            env: Default::default(),
            cwd: tmp.path().into(),
            cols: 80,
            rows: 24,
            cleanup_process_group: false,
        };
        let stop = AtomicBool::new(false);
        let leader = AtomicU32::new(0);
        std::thread::scope(|scope| {
            let host = scope.spawn(|| {
                run_host(
                    &spec,
                    tmp.path(),
                    "exec-stop",
                    &tmp.path().join("screen"),
                    &stop,
                    None,
                    None,
                    &|pid| leader.store(pid, Ordering::SeqCst),
                )
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            let grandchild = loop {
                let pid = std::fs::read_to_string(&grandchild_file)
                    .ok()
                    .and_then(|text| text.trim().parse::<u32>().ok());
                if pid.is_some() || Instant::now() >= deadline {
                    break pid;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            let identity =
                grandchild.and_then(|pid| crate::executor::process_start_identity(pid).ok());
            stop.store(true, Ordering::SeqCst);
            let leader = leader.load(Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(2);
            while crate::executor::process_start_identity(leader).is_ok()
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            // Prove the leader has actually been reaped while the descendant
            // remains alive, before the 3-second escalation becomes due.
            let leader_exited = crate::executor::process_start_identity(leader).is_err();
            let descendant_held_on =
                crate::control::identity_alive(grandchild, identity.as_deref());
            let outcome = host.join().unwrap().unwrap();
            let deadline = Instant::now() + Duration::from_secs(1);
            while crate::control::identity_alive(grandchild, identity.as_deref())
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            let survived = crate::control::identity_alive(grandchild, identity.as_deref());
            if survived {
                // Reap only this fixture's verified survivor on an assertion
                // failure; do not leave the regression's fake process behind.
                unsafe { libc::kill(grandchild.unwrap() as i32, libc::SIGKILL) };
            }
            assert!(identity.is_some(), "fake grandchild never became ready");
            assert!(
                leader_exited && descendant_held_on,
                "post-leader-exit phase was not reached"
            );
            assert_eq!(outcome.kill_reason, Some(KillReason::User));
            assert!(!survived, "accepted stop lost its group KILL escalation");
        });
    }

    #[test]
    fn ring_buffer_keeps_tail_and_replays_ranges() {
        let mut ring = RingBuf::new(8);
        ring.push(b"0123456789"); // 10 字节 > 容量：保留末尾 8 字节 "23456789"
        assert_eq!(ring.start, 2);
        assert_eq!(ring.end, 10);
        assert_eq!(ring.range(2).unwrap(), b"23456789");
        assert_eq!(ring.range(4).unwrap(), b"456789");
        assert_eq!(ring.range(10).unwrap(), b"");
        assert!(ring.range(1).is_none(), "已覆盖的偏移不可回放");
        assert!(ring.range(11).is_none(), "越界偏移不可回放");
    }

    #[test]
    fn ring_buffer_handles_multi_chunk_wrap() {
        let mut ring = RingBuf::new(5);
        ring.push(b"abc");
        ring.push(b"defg"); // start 覆盖到 2，保留 "bcdefg" 的末 5 字节 = "cdefg"
        assert_eq!(ring.range(2).unwrap(), b"cdefg");
        ring.push(b"hij"); // 覆盖后 start=5，保留 "fghij"
        assert_eq!(ring.range(5).unwrap(), b"fghij");
        assert!(ring.range(4).is_none());
    }

    #[test]
    fn socket_path_uses_short_hashed_name() {
        let rt = Path::new("/tmp/somewhere/run");
        let path = socket_path(rt, "exec-abcdef");
        let name = path.file_name().unwrap().to_str().unwrap();
        assert_eq!(name.len(), 17, "{name}"); // 12 hex + ".sock"
        assert!(name.ends_with(".sock"));
        assert!(
            !path.display().to_string().contains("exec-abcdef"),
            "execId 本体不得进 socket 路径"
        );
        // 同一 execId 稳定；不同 execId 不同
        assert_eq!(path, socket_path(rt, "exec-abcdef"));
        assert_ne!(path, socket_path(rt, "exec-abcdef2"));
    }

    #[test]
    fn client_queue_drops_backlog_on_overflow() {
        let client = {
            let (a, _b) = UnixStream::pair().unwrap();
            Client::new(0, Arc::new(AtomicBool::new(false)), a)
        };
        let big = vec![b'x'; CLIENT_QUEUE_LIMIT / 2 + 1];
        assert!(matches!(
            client.push_data(encode_frame(FrameType::Data, &big)),
            PushResult::Queued
        ));
        // 第二块超限：积压清空、返回 Overflow
        assert!(matches!(
            client.push_data(encode_frame(FrameType::Data, &big)),
            PushResult::Overflow
        ));
        let queue = client.queue.lock().unwrap();
        assert!(queue.frames.is_empty(), "溢出后积压必须清空");
        assert_eq!(queue.bytes, 0);
    }
}
