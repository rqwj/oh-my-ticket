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

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::pty_proto::{
    self, decode_hello_server, encode_hello_client, encode_resize, FrameType, HelloClient, Resize,
};

/// 前向队列的积压上限（KTD15：超过即丢弃积压、请求快照）。
pub const FORWARD_QUEUE_LIMIT: usize = 1024 * 1024;
/// F-TERM-30：credit/ack 水位——未确认字节超过 1 MiB 即丢 Data 换快照。
pub const ACK_WATERMARK: u64 = 1024 * 1024;
/// 服务端 Hello 的等待上限。
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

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
pub enum ClientEvent {
    /// 连接建立、回放起点确定——**恒为第一个事件**（F-TERM-51：此前桌面层
    /// 在 attach 返回后才补发 hello，回放字节可能已先行）。
    Hello {
        offset: u64,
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
    overflow: AtomicBool,
}

impl PtyClient {
    pub fn offset(&self) -> u64 {
        self.offset.load(Ordering::Relaxed)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// 前端在 xterm write 回调落地后回报已消费字节数（F-TERM-30）。
    pub fn ack(&self, bytes: u64) {
        self.acked.fetch_add(bytes, Ordering::Relaxed);
    }

    /// 未确认（在途）字节数——背压判定与诊断共用。
    pub fn in_flight(&self) -> u64 {
        self.sent
            .load(Ordering::Relaxed)
            .saturating_sub(self.acked.load(Ordering::Relaxed))
    }

    /// 终端输入（原始字节直写 PTY）。
    pub fn write_input(&self, bytes: &[u8]) -> Result<(), String> {
        let mut guard = self.writer.lock().unwrap_or_else(poisoned);
        let stream = guard.as_mut().ok_or("连接已关闭")?;
        pty_proto::write_frame(stream, FrameType::Data, bytes).map_err(|e| e.to_string())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        let mut guard = self.writer.lock().unwrap_or_else(poisoned);
        let stream = guard.as_mut().ok_or("连接已关闭")?;
        pty_proto::write_frame(
            stream,
            FrameType::Resize,
            &encode_resize(Resize { cols, rows }),
        )
        .map_err(|e| e.to_string())
    }

    /// 前向积压溢出后请求快照（宿主端给当前客户端补一份屏幕状态）。
    fn request_snapshot(&self) {
        let mut guard = self.writer.lock().unwrap_or_else(poisoned);
        if let Some(stream) = guard.as_mut() {
            let _ = pty_proto::write_frame(stream, FrameType::SnapshotRequest, b"{}");
        }
    }

    /// 主动断开（面板销毁等）：关闭写端，reader 线程随 EOF 退出。
    pub fn detach(&self) {
        self.close();
    }

    fn close(&self) {
        if let Some(stream) = self.writer.lock().unwrap_or_else(poisoned).take() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        self.alive.store(false, Ordering::Relaxed);
    }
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
    pty_proto::write_frame(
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
        overflow: AtomicBool::new(false),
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
                        if let OutItem::Event(ClientEvent::Data(bytes)) = &item {
                            guard.bytes = guard.bytes.saturating_sub(bytes.len());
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
            let Some(OutItem::Event(event)) = item else {
                break;
            };
            match &event {
                ClientEvent::Hello { .. } | ClientEvent::ReplayEnd => {}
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
                        // F-TERM-30 credit/ack：sent−acked 超水位即进入溢出——
                        // 丢弃 Data 帧直到快照重对齐（快照内容在 Begin/End 间
                        // 恒转发）；本地 ForwardQueue 的溢出（前端 sink 卡死）
                        // 同样请求快照兜底。
                        if client.overflow.load(Ordering::Relaxed) && !in_snapshot {
                            client.request_snapshot();
                            continue;
                        }
                        let sent = client
                            .sent
                            .fetch_add(payload.len() as u64, Ordering::Relaxed)
                            + payload.len() as u64;
                        if sent.saturating_sub(client.acked.load(Ordering::Relaxed)) > ACK_WATERMARK
                        {
                            client.overflow.store(true, Ordering::Relaxed);
                            client.request_snapshot();
                            continue;
                        }
                        if queue.push_data_overflowing(payload) {
                            // 积压溢出：丢弃后向宿主端请求快照；快照内容会以
                            // SnapshotBegin/End 包裹重新送来
                            client.request_snapshot();
                        }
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
                        // 快照重对齐：信用账本清零、溢出解除
                        client.sent.store(0, Ordering::Relaxed);
                        client.acked.store(0, Ordering::Relaxed);
                        client.overflow.store(false, Ordering::Relaxed);
                        queue.push_event(ClientEvent::SnapshotEnd { offset });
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
            let stop = Arc::new(AtomicBool::new(false));
            let pid = Arc::new(Mutex::new(None));
            let outcome = Arc::new(Mutex::new(None));
            let spec = crate::pty_host::PtySpawnSpec {
                shell: "/bin/sh".into(),
                program: program.into(),
                args: vec![],
                env: BTreeMap::new(),
                cwd: std::env::temp_dir(),
                cols: 80,
                rows: 24,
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

    /// KTD15：webview 消费停滞（sink 阻塞）+ yes 洪泛 → 前向队列溢出、清空
    /// 积压并向宿主端请求快照；恢复后快照序列完整送达。阻塞期间事件到不了
    /// 观察者，溢出与否由 reader 线程独立推进的 offset 判定。
    #[test]
    fn forward_overflow_drops_backlog_and_requests_a_snapshot() {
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
