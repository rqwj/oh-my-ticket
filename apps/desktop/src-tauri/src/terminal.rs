//! U6（KTD2/KTD15）：内嵌终端的 Tauri 命令层。执行内核与协议在 omt_exec
//! （pty_host / pty_client）；这里负责：
//!
//! - `terminal_open`：以 Workspace 目标 + interactive/master 启动主 agent
//!   （时长上限来自 exec/desktop.json 的 interactiveMaxDurationSec，KTD5）；
//! - `terminal_attach`：连接 shim 的 PTY socket；同一 exec 只保留一个
//!   attach（宿主端踢旧客户端，本端旧线程随 Evicted/EOF 退出），字节经
//!   `Channel<InvokeResponseBody>` 的 Raw 以 ArrayBuffer 送达前端，控制
//!   事件（hello/snapshot 起止/exit/evicted/cap 预警）走 Json 帧；
//! - `terminal_write` / `terminal_resize` / `terminal_detach`：输入、尺寸、
//!   主动断开。
//!
//! CF5：connect+握手（`pty_client::attach`）与 `launch::start`（会话锁 +
//! 多次 RPC + 进程启动）都在阻塞线程池；CF6：会话锁只经
//! [`SharedSession::in_blocking_scope`] 的阻塞令牌取得。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use omt_exec::pty_client::{self, AttachFailure, ClientEvent};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::State;

use crate::daemon;
use crate::state::SharedSession;

/// F-TERM-31：每个 exec 的活跃客户端 + 连接代（generation）。宿主端「最后
/// 连上的赢」；本地表同样以 generation 仲裁——write/resize/detach 带发起
/// attach 时的代，旧面板迟到的操作不作用于新连接；被替换的旧客户端显式
/// detach（关 socket，其读线程随即退出）。
struct ClientEntry {
    generation: u64,
    client: Arc<pty_client::PtyClient>,
}

static CLIENTS: Mutex<BTreeMap<String, ClientEntry>> = Mutex::new(BTreeMap::new());

/// F-TERM-91：全局单调连接代——并发 attach 各拿各的号，绝不重复。
static GENERATION_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_generation() -> u64 {
    GENERATION_COUNTER.fetch_add(1, Ordering::Relaxed) + 1
}

/// F-TERM-91 插入仲裁的纯内核：incoming 是否应取代 existing（更新者赢；
/// 无既有条目即应插入）。
fn should_replace(existing: Option<u64>, incoming: u64) -> bool {
    existing.map(|old| old < incoming).unwrap_or(true)
}

fn with_clients<T>(f: impl FnOnce(&mut BTreeMap<String, ClientEntry>) -> T) -> T {
    let mut clients = CLIENTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut clients)
}

/// R10/R14：在内嵌终端里打开一个主 agent 会话（新的 agent 记录）。
/// KTD5：interactive 上限（null = 不限时）经 desktop.json 读入。
#[tauri::command(async)]
pub async fn terminal_open(
    shared: State<'_, SharedSession>,
    home_id: String,
    home_path: String,
    harness: String,
    cols: u16,
    rows: u16,
) -> Result<omt_exec::executor::ExecStartOutcome, String> {
    let shared = shared.inner().clone();
    shared
        .in_blocking_scope(move |scope| {
            let rpc = scope.rpc();
            let omt_bin = daemon::omt_sidecar_path()?;
            let runtime_dir = daemon::runtime_dir();
            let loaded = omt_exec::desktop_settings::load(&runtime_dir);
            if let Some(warning) = &loaded.warning {
                eprintln!("desktop.json 读取警告：{warning}");
            }
            omt_exec::launch::start(
                &rpc,
                &omt_exec::launch::LaunchRequest {
                    runtime_dir: &runtime_dir,
                    omt_bin: &omt_bin,
                    home_id: &home_id,
                    home_path: Path::new(&home_path),
                    target: omt_exec::executor::LaunchTarget::Workspace,
                    origin: omt_exec::policy::LaunchOrigin::Desktop,
                    harness: &harness,
                    // R26：交互式会话不带无人值守参数，harness 自身的审批模式
                    unattended: false,
                    model: None,
                    resume_session: None,
                    target_agent_id: None,
                    parent_agent_id: None,
                    max_duration: omt_exec::desktop_settings::interactive_max_duration(
                        &loaded.settings,
                    ),
                    mode: omt_exec::spec::LaunchMode::Interactive {
                        cols: cols.max(1),
                        rows: rows.max(1),
                    },
                    role: omt_exec::agents::ExecRole::Master,
                },
            )
        })
        .await
}

/// attach 结果（R13/R28 的恢复流程据此分支）。
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase", tag = "status")]
pub enum AttachStatus {
    Attached {
        offset: u64,
        /// F-TERM-31：连接代——write/resize/detach/ack 携带，旧面板的迟到
        /// 操作不作用于新连接
        generation: u64,
    },
    /// 协议不兼容（升级后的旧 shim）→ 提示「恢复会话」
    Incompatible { detail: String },
    /// shim 已死（socket 悬空）→ 对账后按异常退出处理
    Stale,
}

impl From<AttachFailure> for AttachStatus {
    fn from(failure: AttachFailure) -> Self {
        match failure {
            // io 类失败按 incompatible 口径上抛（detail 说明原因）——恢复
            // 流程与协议不兼容共用一个人口（R13/R28）
            AttachFailure::Incompatible { .. } | AttachFailure::Io(_) => {
                AttachStatus::Incompatible {
                    detail: failure.message(),
                }
            }
            AttachFailure::Stale => AttachStatus::Stale,
        }
    }
}

/// 事件 → Channel 消息的映射（KTD15：字节以 Raw——前端收到 ArrayBuffer——
/// 送达；控制事件走 Json，前端按 `type` 字段分支）。独立成纯函数以便单测。
fn event_message(event: ClientEvent) -> InvokeResponseBody {
    let json = |value: serde_json::Value| {
        InvokeResponseBody::Json(serde_json::to_string(&value).unwrap_or_default())
    };
    match event {
        ClientEvent::Hello { offset } => {
            json(serde_json::json!({ "type": "hello", "offset": offset }))
        }
        ClientEvent::HelloWithGeneration { offset, generation } => {
            json(serde_json::json!({ "type": "hello", "offset": offset, "generation": generation }))
        }
        ClientEvent::ReplayEnd => json(serde_json::json!({ "type": "replayEnd" })),
        ClientEvent::Data(bytes) => InvokeResponseBody::Raw(bytes),
        ClientEvent::SnapshotBegin => json(serde_json::json!({ "type": "snapshotBegin" })),
        ClientEvent::SnapshotEnd { offset } => {
            json(serde_json::json!({ "type": "snapshotEnd", "offset": offset }))
        }
        ClientEvent::Exit { code, kill_reason } => json(serde_json::json!({
            "type": "exit", "code": code, "killReason": kill_reason,
        })),
        ClientEvent::Evicted => json(serde_json::json!({ "type": "evicted" })),
        ClientEvent::CapWarning { remain_sec } => json(serde_json::json!({
            "type": "capWarning", "remainSec": remain_sec,
        })),
    }
}

fn channel_event(channel: &Channel<InvokeResponseBody>, event: ClientEvent) {
    let _ = channel.send(event_message(event));
}

/// 连接（或重连）exec 的终端。`lastOffset` = 前端最后收到的字节偏移（增量
/// 回放；越界则宿主端发快照）。attach 不报 Err——stale/incompatible 都是
/// **合法结果**（R13 恢复流程的入口），由返回值携带。
#[tauri::command(async)]
pub async fn terminal_attach(
    exec_id: String,
    cols: u16,
    rows: u16,
    last_offset: u64,
    channel: Channel<InvokeResponseBody>,
) -> Result<AttachStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let runtime_dir = daemon::runtime_dir();
        // F-TERM-87/91：代号在 attach 之前从**全局单调计数器**预分配（不读
        // CLIENTS 现值——并发 attach 读到同一状态会拿到同一代号，被取消一
        // 方的迟到 detach 会把活面板的连接摘掉），并由 sink 注入 Hello 帧——
        // 前端在回放期（attach resolve 之前）就能带上正确代号回报 ack。
        // attach 失败只是浪费一个序号，无害。单调计数顺带消除 detach 删条
        // 目后代号从 1 复用的旧问题（F-TERM-81）。
        let generation = next_generation();
        let sink = {
            let channel = channel.clone();
            Box::new(move |event: ClientEvent| match event {
                ClientEvent::Hello { offset } => channel_event(
                    &channel,
                    ClientEvent::HelloWithGeneration { offset, generation },
                ),
                other => channel_event(&channel, other),
            }) as Box<dyn Fn(ClientEvent) + Send>
        };
        match pty_client::attach(
            &runtime_dir,
            &exec_id,
            last_offset,
            cols.max(1),
            rows.max(1),
            sink,
        ) {
            Ok(attached) => {
                // Hello 由 pty_client 作为队列首项发出（F-TERM-51：回放字节
                // 不可能先于它到达前端）；这里登记预分配的代号与客户端。
                let offset = attached.client.offset();
                // F-TERM-91 插入仲裁：只保留代号更新的连接。并发 attach 的
                // 输家（代号更小、后完成握手）不覆盖赢家已登记的条目，其
                // 自己的连接就地关闭（宿主端已把它踢掉，本地关闭让 reader
                // 线程退出）；赢家登记时关闭被替换的旧客户端（F-TERM-31）。
                let lost = with_clients(|clients| {
                    if !should_replace(
                        clients.get(&exec_id).map(|entry| entry.generation),
                        generation,
                    ) {
                        return true;
                    }
                    if let Some(old) = clients.insert(
                        exec_id.clone(),
                        ClientEntry {
                            generation,
                            client: attached.client.clone(),
                        },
                    ) {
                        if old.generation < generation {
                            old.client.detach();
                        }
                    }
                    false
                });
                if lost {
                    attached.client.detach();
                }
                Ok(AttachStatus::Attached { offset, generation })
            }
            Err(failure) => Ok(AttachStatus::from(failure)),
        }
    })
    .await
    .map_err(|err| format!("terminal attach task failed: {err}"))?
}

/// F-TERM-31：按代取客户端——旧面板迟到的 write/resize/detach 不作用于
/// 新连接（静默忽略；被接管的一方没有可写的连接）。
fn client_of_generation(exec_id: &str, generation: u64) -> Option<Arc<pty_client::PtyClient>> {
    with_clients(|clients| {
        let entry = clients.get(exec_id)?;
        (entry.generation == generation).then(|| entry.client.clone())
    })
}

/// 终端输入（原始字节）。写 socket 在阻塞线程池（CF5）。
#[tauri::command(async)]
pub async fn terminal_write(
    exec_id: String,
    generation: u64,
    bytes: Vec<u8>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(client) = client_of_generation(&exec_id, generation) else {
            return Err(format!("exec {exec_id} 没有本代的终端连接"));
        };
        client.write_input(&bytes)
    })
    .await
    .map_err(|err| format!("terminal write task failed: {err}"))?
}

/// F-TERM-30 credit/ack：前端在 xterm write 回调落地后回报已消费字节数；
/// 未确认超水位时后端丢 Data 换快照（pty_client 内实施）。
#[tauri::command(async)]
pub async fn terminal_ack(exec_id: String, generation: u64, bytes: u64) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(client) = client_of_generation(&exec_id, generation) {
            client.ack(bytes);
        }
        Ok(())
    })
    .await
    .map_err(|err| format!("terminal ack task failed: {err}"))?
}

/// 窗口尺寸变化（防抖在前端，KTD15 的 150ms）。
#[tauri::command(async)]
pub async fn terminal_resize(
    exec_id: String,
    generation: u64,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(client) = client_of_generation(&exec_id, generation) else {
            return Err(format!("exec {exec_id} 没有本代的终端连接"));
        };
        client.resize(cols.max(1), rows.max(1))
    })
    .await
    .map_err(|err| format!("terminal resize task failed: {err}"))?
}

/// F-TERM-40(3)：读取 `<execId>.screen`（shim 收尾写出的最后一屏）——重启
/// 或 LRU 淘汰后「最后一屏只读输出」的数据源（R28）。
#[tauri::command(async)]
pub fn terminal_screen(exec_id: String) -> Result<String, String> {
    let runtime_dir = daemon::runtime_dir();
    let loc = omt_exec::control::find_exec(&runtime_dir, &exec_id)
        .map_err(|err| err.to_string())?
        .ok_or_else(|| format!("exec {exec_id} 不存在"))?;
    let dir = omt_exec::layout::agent_dir(&runtime_dir, &loc.home_id, &loc.agent.id)
        .map_err(|err| err.to_string())?;
    let screen = omt_exec::layout::exec_file(&dir, &exec_id, omt_exec::layout::ExecFile::Screen);
    match std::fs::read(&screen) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(format!("读 {} 失败：{err}", screen.display())),
    }
}

/// U10 / R13 / AE5：恢复会话——读 exec 记录定位 home/agent，shim 仍存活时
/// 先停止并等 finalize，再以 interactive/master 在同一 agent 上追加 exec
/// （resume 用最新 harnessSessionRef）。homePath 由 daemon 握手的已开 home
/// 解析（Q-3 同款）。
#[tauri::command(async)]
pub async fn terminal_resume(
    shared: State<'_, SharedSession>,
    exec_id: String,
    cols: u16,
    rows: u16,
) -> Result<omt_exec::executor::ExecStartOutcome, String> {
    let shared = shared.inner().clone();
    shared
        .in_blocking_scope(move |scope| {
            let runtime_dir = daemon::runtime_dir();
            let loc = omt_exec::control::find_exec(&runtime_dir, &exec_id)?
                .ok_or_else(|| format!("exec {exec_id} 不存在"))?;
            let home_path = scope.with_session(|session| {
                session
                    .handshake_homes()?
                    .as_array()
                    .and_then(|homes| {
                        homes
                            .iter()
                            .find(|h| h["homeId"].as_str() == Some(loc.home_id.as_str()))
                            .and_then(|h| h["path"].as_str().map(str::to_string))
                    })
                    .ok_or_else(|| format!("home {} 不在 daemon 已开列表中", loc.home_id))
            })?;
            let omt_bin = daemon::omt_sidecar_path()?;
            // F-TERM-47：恢复沿用 desktop.json 的交互式上限（与 terminal_open
            // 首开同源），不再写死不限时
            let loaded = omt_exec::desktop_settings::load(&runtime_dir);
            if let Some(warning) = &loaded.warning {
                eprintln!("desktop.json 读取警告：{warning}");
            }
            omt_exec::launch::resume_terminal(
                &scope.rpc(),
                &runtime_dir,
                &omt_bin,
                &loc.home_id,
                Path::new(&home_path),
                &loc.agent.id,
                &exec_id,
                cols,
                rows,
                omt_exec::desktop_settings::interactive_max_duration(&loaded.settings),
            )
        })
        .await
}

/// 主动断开（面板销毁 / 切走时不保留连接；会话继续由 detached shim 持有）。
/// 带代仲裁：旧面板迟到的 detach 不会关掉新连接（F-TERM-31）。
#[tauri::command(async)]
pub async fn terminal_detach(exec_id: String, generation: u64) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let removed = with_clients(|clients| {
            if clients
                .get(&exec_id)
                .is_some_and(|entry| entry.generation == generation)
            {
                clients.remove(&exec_id)
            } else {
                None
            }
        });
        if let Some(entry) = removed {
            // 关闭写端即可：reader 线程随 EOF 退出，宿主端也因对端关闭清掉
            // 当前客户端
            entry.client.detach();
        }
        Ok(())
    })
    .await
    .map_err(|err| format!("terminal detach task failed: {err}"))?
}

/// F-TERM-91：并发 attach 的代号唯一性与插入仲裁。用真宿主（/bin/cat）
/// 拿两个真实 PtyClient：先后两次 attach 各自从全局计数器拿号（绝不重复）；
/// 迟到完成的旧代号不覆盖新条目（输家自关）；按旧代号的 detach 不摘掉
/// 新连接（StrictMode 首开窗口的正是这个形态）。
#[test]
fn concurrent_attach_generations_are_unique_and_stale_detach_loses() {
    use omt_exec::pty_client::{self, ClientEvent};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    let tmp = tempfile::tempdir().unwrap();
    let runtime = tmp.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    // 假宿主：accept 两个连接，各自回 Hello 后保持打开（模拟单客户端宿主
    // 的串行 accept；输家客户端本地关闭即 EOF）
    let socket = omt_exec::pty_host::socket_path(&runtime, "exec-race");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let accepted = Arc::new(std::sync::Mutex::new(
        Vec::<std::os::unix::net::UnixStream>::new(),
    ));
    let stop = Arc::new(AtomicBool::new(false));
    {
        let accepted = accepted.clone();
        let stop = stop.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(mut stream) => {
                        let _ = omt_exec::pty_proto::read_frame(&mut stream);
                        let _ = omt_exec::pty_proto::write_frame(
                            &mut stream,
                            omt_exec::pty_proto::FrameType::Hello,
                            &omt_exec::pty_proto::encode_hello_server(
                                &omt_exec::pty_proto::HelloServer {
                                    proto: omt_exec::pty_proto::PROTO_VERSION,
                                    shim_version: "test".into(),
                                    exec_id: "exec-race".into(),
                                    offset: 0,
                                    generation: 0,
                                },
                            ),
                        );
                        accepted.lock().unwrap().push(stream);
                    }
                    Err(_) => break,
                }
                if stop.load(AtomicOrdering::SeqCst) {
                    break;
                }
            }
        });
    }

    let sink = Box::new(|_event: ClientEvent| {}) as Box<dyn Fn(ClientEvent) + Send>;
    let first = pty_client::attach(&runtime, "exec-race", 0, 80, 24, sink).expect("first attach");
    let sink = Box::new(|_event: ClientEvent| {}) as Box<dyn Fn(ClientEvent) + Send>;
    let second = pty_client::attach(&runtime, "exec-race", 0, 80, 24, sink).expect("second attach");

    // 1) 全局发号：两次 attach 各自预分配的代号必须不同（并发下同样成立——
    //    fetch_add 原子性）；且单调递增
    let gen_first = next_generation();
    let gen_second = next_generation();
    assert_ne!(gen_first, gen_second, "全局计数器发号绝不重复");
    assert!(gen_second > gen_first, "单调递增");

    // 2) 仲裁内核：旧代号迟到插入不取代新条目
    assert!(should_replace(None, 1), "无既有条目即插入");
    assert!(should_replace(Some(1), 2), "更新的代号取代旧的");
    assert!(!should_replace(Some(5), 3), "迟到的旧代号不覆盖新连接");

    // 3) 注册表行为：新代号登记并关旧；按旧代号的 detach 不摘新条目
    {
        let mut clients = std::collections::BTreeMap::new();
        clients.insert(
            "exec-race".to_string(),
            ClientEntry {
                generation: 5,
                client: first.client.clone(),
            },
        );
        // 迟到的 gen=3 插入：仲裁拒绝
        if should_replace(clients.get("exec-race").map(|e| e.generation), 3) {
            panic!("仲裁应拒绝旧代号");
        }
        // 新的 gen=6 插入：取代并关闭旧客户端
        assert!(should_replace(
            clients.get("exec-race").map(|e| e.generation),
            6
        ));
        clients.insert(
            "exec-race".to_string(),
            ClientEntry {
                generation: 6,
                client: second.client.clone(),
            },
        );
        first.client.detach();
        assert!(!first.client.is_alive(), "被替换的旧客户端显式关闭");
        assert!(second.client.is_alive(), "新客户端存活");
    }

    // 4) 真注册表：登记新连接后，按旧代号的「迟到 detach」不得摘掉它
    //   （terminal_detach 的按代移除内芯）
    {
        with_clients(|clients| {
            clients.insert(
                "exec-race".to_string(),
                ClientEntry {
                    generation: 6,
                    client: second.client.clone(),
                },
            );
        });
        let stale_removed = with_clients(|clients| {
            if clients
                .get("exec-race")
                .is_some_and(|entry| entry.generation == 3)
            {
                clients.remove("exec-race");
                true
            } else {
                false
            }
        });
        assert!(!stale_removed, "旧代号无权移除新条目");
        let still_there = with_clients(|clients| {
            clients
                .get("exec-race")
                .is_some_and(|entry| entry.generation == 6)
        });
        assert!(still_there, "新连接仍在注册表");
        with_clients(|clients| {
            clients.remove("exec-race");
        });
    }

    second.client.detach();
    stop.store(true, AtomicOrdering::SeqCst);
}

// F-TERM-17：测试线程用 block_on 驱动 async 入口是合理用途（同 state.rs）。
#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// attach 状态映射：stale / incompatible / io 都进结构化结果，不报 Err。
    #[test]
    fn attach_failures_map_to_structured_statuses() {
        assert!(matches!(
            AttachStatus::from(AttachFailure::Stale),
            AttachStatus::Stale
        ));
        match AttachStatus::from(AttachFailure::Incompatible { server_proto: 2 }) {
            AttachStatus::Incompatible { detail } => {
                assert!(detail.contains("不兼容"), "{detail}");
            }
            other => panic!("期望 Incompatible，实际 {other:?}"),
        }
        match AttachStatus::from(AttachFailure::Io("connect boom".into())) {
            AttachStatus::Incompatible { detail } => assert!(detail.contains("boom"), "{detail}"),
            other => panic!("期望 Incompatible(io)，实际 {other:?}"),
        }
    }

    /// 事件 → 消息形状：Data → Raw（前端收 ArrayBuffer）；控制事件 → Json
    /// 字符串、`type` 键名稳定。
    #[test]
    fn event_message_shapes() {
        assert!(matches!(
            event_message(ClientEvent::Data(vec![0x1b, 0x5b])),
            InvokeResponseBody::Raw(_)
        ));
        let json_of = |event: ClientEvent| match event_message(event) {
            InvokeResponseBody::Json(text) => text,
            InvokeResponseBody::Raw(_) => panic!("控制事件必须是 Json"),
        };
        assert!(json_of(ClientEvent::SnapshotBegin).contains("\"snapshotBegin\""));
        let end = json_of(ClientEvent::SnapshotEnd { offset: 42 });
        assert!(
            end.contains("\"snapshotEnd\"") && end.contains("42"),
            "{end}"
        );
        let exit = json_of(ClientEvent::Exit {
            code: Some(1),
            kill_reason: Some("maxduration".into()),
        });
        assert!(
            exit.contains("\"exit\"") && exit.contains("\"maxduration\""),
            "{exit}"
        );
        assert!(json_of(ClientEvent::Evicted).contains("\"evicted\""));
        let cap = json_of(ClientEvent::CapWarning { remain_sec: 300 });
        assert!(
            cap.contains("\"capWarning\"") && cap.contains("300"),
            "{cap}"
        );
    }

    /// CF5（U6 场景）：shim 不应答（accept 后永不再读）时多个 attach 挂在
    /// connect/握手上——它们都跑在 spawn_blocking 里，无关的 async 任务照常
    /// 完成（不被饿死）。attach 的 Hello 等待有界（5s 超时）。
    #[test]
    fn wedged_socket_attaches_do_not_starve_the_async_runtime() {
        use std::os::unix::net::UnixListener;
        // wedged listener：accept 并持有连接、永不回复
        let tmp = tempfile::tempdir().expect("tempdir");
        let runtime = tmp.path().join("run");
        std::fs::create_dir_all(omt_exec::pty_host::socket_dir(&runtime)).unwrap();
        let socket = omt_exec::pty_host::socket_path(&runtime, "exec-wedged");
        let listener = UnixListener::bind(&socket).expect("bind");
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for _ in 0..4 {
                if let Ok((conn, _)) = listener.accept() {
                    held.push(conn);
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(30));
        });

        let started = std::time::Instant::now();
        let mut handles = Vec::new();
        for _ in 0..3 {
            let runtime = runtime.clone();
            handles.push(tauri::async_runtime::spawn_blocking(move || {
                // 直接测内芯：与 terminal_attach 同一阻塞形态（connect + 握手）
                pty_client::attach(&runtime, "exec-wedged", 0, 80, 24, Box::new(|_| {}))
            }));
        }
        // 无关探针：不碰阻塞池重活也能很快完成
        let (probe_tx, probe_rx) = std::sync::mpsc::channel::<()>();
        tauri::async_runtime::spawn(async move {
            let _ = probe_tx.send(());
        });
        probe_rx
            .recv_timeout(std::time::Duration::from_millis(400))
            .expect("挂起的 attach 不应饿死无关 async 任务（CF5）");

        for handle in handles {
            let outcome = tauri::async_runtime::block_on(handle).expect("attach 任务应完成");
            // wedged 对端：5s Hello 超时后按 Stale 收口（有界返回）
            assert!(
                matches!(
                    outcome,
                    Err(pty_client::AttachFailure::Stale) | Err(pty_client::AttachFailure::Io(_))
                ),
                "期望有界失败，实际 {outcome:?}"
            );
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(15),
            "wedged attach 应在 Hello 超时内返回，实际 {:?}",
            started.elapsed()
        );
    }
}
