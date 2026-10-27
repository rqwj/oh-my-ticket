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

/// 测试用哨兵：远大于正常计数值，用于判定发号不回读 CLIENTS 现值。
#[cfg(test)]
const GENERATION_MAX_SENTINEL: u64 = u64::MAX - 10;

/// F-TERM-91/95：attach 前的代号预分配——terminal_attach 与测试共用的
/// 同一路径（变异在命令里改回读 CLIENTS 现值时，测试在此处咬住）。
fn next_generation() -> u64 {
    GENERATION_COUNTER.fetch_add(1, Ordering::Relaxed) + 1
}

/// F-TERM-91 插入仲裁的纯内核：incoming 是否应取代 existing（更新者赢；
/// 无既有条目即应插入）。同代不算更新——两连接拿到同一代号（发号回归
/// CLIENTS+1 的形态）时不互相覆盖，避免互踢。
fn should_replace(existing: Option<u64>, incoming: u64) -> bool {
    existing.map(|old| old < incoming).unwrap_or(true)
}

/// F-TERM-91/95 插入仲裁的共用内核（terminal_attach 与测试同一条路径）：
/// 只保留代号更新的连接——输家（迟到完成、代号不更新）就地 detach 自己
/// 的连接（宿主端已把它踢掉，本地关闭让 reader 线程退出）；赢家登记时
/// 关闭被替换的旧客户端（F-TERM-31）。
fn register_attached(exec_id: &str, generation: u64, client: Arc<pty_client::PtyClient>) {
    let client_for_map = client.clone();
    let lost = with_clients(|clients| {
        if !should_replace(
            clients.get(exec_id).map(|entry| entry.generation),
            generation,
        ) {
            return true;
        }
        if let Some(old) = clients.insert(
            exec_id.to_string(),
            ClientEntry {
                generation,
                client: client_for_map,
            },
        ) {
            if old.generation < generation {
                old.client.detach();
            }
        }
        false
    });
    if lost {
        client.detach();
    }
}

/// F-TERM-31/91/95 按代移除的共用内核（terminal_detach 与测试同一条
/// 路径）：只有条目代号与传入一致才移除并关闭——旧面板迟到的 detach
/// 摘不掉新连接。
fn remove_if_generation(exec_id: &str, generation: u64) {
    let removed = with_clients(|clients| {
        if clients
            .get(exec_id)
            .is_some_and(|entry| entry.generation == generation)
        {
            clients.remove(exec_id)
        } else {
            None
        }
    });
    if let Some(entry) = removed {
        // 关闭写端即可：reader 线程随 EOF 退出，宿主端也因对端关闭清掉
        // 当前客户端
        entry.client.detach();
    }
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
    // 旧调用方兼容参数：服务端按 homeId 解析路径（F-TERM-50），不再使用
    _home_path: String,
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
            // F-TERM-50/KTD19：home 归属在服务端解析——按 homeId 从握手
            // homes 取 kind/path（不信任前端传来的路径），命中 scope denial
            //（全局 home / 非 `.omt` 的 OMT_HOME）则拒绝。前端仍传
            // home_path 兼容旧调用，但其值不再被使用。
            let (kind, resolved_path) = resolve_home_for_terminal(scope, &home_id)?;
            if let Some(denial) = omt_exec::local::workspace_scope_denial(
                &kind,
                Path::new(&resolved_path),
                std::env::var_os("HOME")
                    .map(std::path::PathBuf::from)
                    .as_deref(),
            ) {
                return Err(format!("该工作区不能打开终端：{}", denial.reason));
            }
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
                    home_path: Path::new(&resolved_path),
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
        let channel_sink = {
            let channel = channel.clone();
            Box::new(move |event: ClientEvent| channel_event(&channel, event))
                as Box<dyn Fn(ClientEvent) + Send>
        };
        Ok(attach_via_kernel(
            &runtime_dir,
            &exec_id,
            last_offset,
            cols,
            rows,
            channel_sink,
        ))
    })
    .await
    .map_err(|err| format!("terminal attach task failed: {err}"))?
}

/// F-TERM-87/91/100：attach 的完整内核——发号（全局单调计数器，不读
/// CLIENTS 现值）、sink 内注入代号（Hello 改写为 HelloWithGeneration，
/// 前端在 attach resolve 之前就能带正确代号回报 ack）、握手、
/// `register_attached` 仲裁。`terminal_attach` 命令与测试**同一条路径**：
/// 命令调用点的回退（改回 CLIENTS+1、绕过仲裁）在测试里同样被咬。
fn attach_via_kernel(
    runtime_dir: &Path,
    exec_id: &str,
    last_offset: u64,
    cols: u16,
    rows: u16,
    downstream: Box<dyn Fn(ClientEvent) + Send>,
) -> AttachStatus {
    let generation = next_generation();
    let sink = Box::new(move |event: ClientEvent| match event {
        ClientEvent::Hello { offset } => {
            downstream(ClientEvent::HelloWithGeneration { offset, generation })
        }
        other => downstream(other),
    }) as Box<dyn Fn(ClientEvent) + Send>;
    match pty_client::attach(
        runtime_dir,
        exec_id,
        last_offset,
        cols.max(1),
        rows.max(1),
        sink,
    ) {
        Ok(attached) => {
            // Hello 由 pty_client 作为队列首项发出（F-TERM-51：回放字节不可
            // 能先于它到达前端）；这里登记预分配的代号与客户端。
            let offset = attached.client.offset();
            register_attached(exec_id, generation, attached.client.clone());
            AttachStatus::Attached { offset, generation }
        }
        Err(failure) => AttachStatus::from(failure),
    }
}

/// F-TERM-50：按 homeId 从握手 homes 解析 `(kind, path)`——服务端权威，
/// 不信任 renderer 传来的路径。找不到（未声明 / id 轮换）如实报错。
fn resolve_home_for_terminal(
    scope: &crate::state::BlockingScope,
    home_id: &str,
) -> Result<(String, String), String> {
    let homes = scope.with_session(|session| session.handshake_homes())?;
    resolve_home_from_handshake(&homes, home_id)
}

/// 解析内核（terminal_open / terminal_resume / 测试共用同一路径）。
fn resolve_home_from_handshake(
    homes: &serde_json::Value,
    home_id: &str,
) -> Result<(String, String), String> {
    homes
        .as_array()
        .and_then(|list| {
            list.iter().find_map(|h| {
                let id = h["homeId"].as_str()?;
                if id != home_id {
                    return None;
                }
                let kind = h["kind"].as_str()?.to_string();
                let path = h["path"].as_str()?.to_string();
                Some((kind, path))
            })
        })
        .ok_or_else(|| format!("home {home_id} 不在 daemon 已开列表中"))
}

/// F-TERM-101(3) 测试缝：走真 `attach_via_kernel`，sink 捕获
/// HelloWithGeneration 的代号（内核不做改写时 sink 收到裸 Hello、捕获为
/// None）。返回 (客户端, 捕获到的代号)。
#[cfg(test)]
fn attach_via_kernel_and_capture(
    runtime: &Path,
    exec_id: &str,
) -> (Arc<pty_client::PtyClient>, Arc<Mutex<Option<u64>>>) {
    let captured: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));
    let mirror = captured.clone();
    let sink = Box::new(move |event: ClientEvent| {
        if let ClientEvent::HelloWithGeneration { generation, .. } = event {
            *mirror.lock().unwrap() = Some(generation);
        }
    }) as Box<dyn Fn(ClientEvent) + Send>;
    match attach_via_kernel(runtime, exec_id, 0, 80, 24, sink) {
        AttachStatus::Attached { .. } => {
            let client =
                with_clients(|clients| clients.get(exec_id).map(|entry| entry.client.clone()))
                    .expect("注册后可取");
            // Hello 由 sender 线程异步投递——返回共享句柄，调用方等待 Some
            (client, captured)
        }
        other => panic!("attach 内核应成功：{other:?}"),
    }
}

/// F-TERM-99：ack 的内芯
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
            // F-TERM-50：与 terminal_open 同一解析路径
            let (_kind, home_path) = resolve_home_for_terminal(scope, &loc.home_id)?;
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
        remove_if_generation(&exec_id, generation);
        Ok(())
    })
    .await
    .map_err(|err| format!("terminal detach task failed: {err}"))?
}

/// F-TERM-91/95：并发 attach 的代号唯一性与插入仲裁——**直调命令层共用的
/// 内核**（register_attached / remove_if_generation，变异在命令里改、测试
/// 就咬）：两线程真并发、同代不互踢、迟到 detach 输家自关。
#[test]
fn concurrent_attach_generations_are_unique_and_stale_detach_loses() {
    use omt_exec::pty_client::{self, ClientEvent};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    let tmp = tempfile::tempdir().unwrap();
    let runtime = tmp.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    *CONCURRENT_TEST_RUNTIME.lock().unwrap() = Some(runtime.clone());

    // 并发线程共享同一 runtime（假宿主 socket 在其中）
    fn runtime_concurrent() -> std::path::PathBuf {
        CONCURRENT_TEST_RUNTIME.lock().unwrap().clone().unwrap()
    }

    // 假宿主：串行 accept、各自回 Hello 后保持打开（输家本地关闭即 EOF）
    let socket = omt_exec::pty_host::socket_path(&runtime, "exec-race");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let accepted: Arc<Mutex<Vec<std::os::unix::net::UnixStream>>> =
        Arc::new(Mutex::new(Vec::new()));
    {
        let stop = stop.clone();
        let accepted = accepted.clone();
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
                        // 保活：流被 drop 即 FIN，客户端 reader 会立刻 EOF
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

    // F-TERM-101(3)：sink 捕获 Hello 改写——attach_one 返回内核发来的
    // HelloWithGeneration 代号，供断言
    let attach_one = || {
        let hello_gen: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));
        let captured = hello_gen.clone();
        let sink = Box::new(move |event: ClientEvent| {
            if let ClientEvent::HelloWithGeneration { generation, .. } = event {
                *captured.lock().unwrap() = Some(generation);
            }
        }) as Box<dyn Fn(ClientEvent) + Send>;
        let attached = pty_client::attach(&runtime, "exec-race", 0, 80, 24, sink).expect("attach");
        (attached, hello_gen)
    };
    // ── 1) 两线程并发跑命令层内核（attach_via_kernel：发号 → 握手 →
    // register_attached 仲裁，全程真路径、真并发）──
    let mut joins = Vec::new();
    for _ in 0..2 {
        joins.push(std::thread::spawn(move || {
            // F-TERM-100：真命令路径整段并发——发号 → attach（握手乱序完成）
            // → register_attached 仲裁，全部在 attach_via_kernel 里
            let sink = Box::new(|_event: ClientEvent| {}) as Box<dyn Fn(ClientEvent) + Send>;
            match attach_via_kernel(&runtime_concurrent(), "exec-race", 0, 80, 24, sink) {
                AttachStatus::Attached { generation, .. } => generation,
                other => panic!("attach 内核应成功：{other:?}"),
            }
        }));
    }
    let mut generations: Vec<u64> = joins.into_iter().map(|join| join.join().unwrap()).collect();
    generations.sort_unstable();
    let (old_gen, new_gen) = (generations[0], generations[1]);
    assert_ne!(old_gen, new_gen, "全局计数器发号绝不重复");
    assert!(new_gen > old_gen, "单调递增");

    // 赢家注册：表中是较大代号（输家要么 lost 自关、要么被替换——两种
    // 交错的终态一致；具体的关闭行为由下方串行小节用真实句柄逐路径断言）
    let registered = with_clients(|clients| clients.get("exec-race").map(|entry| entry.generation));
    assert_eq!(registered, Some(new_gen), "表中是赢家的代号");

    // ── 2) 迟到 detach（旧代号）不摘新条目——真 remove_if_generation ──
    let winner_client =
        with_clients(|clients| clients.get("exec-race").map(|entry| entry.client.clone()))
            .expect("赢家已注册");
    remove_if_generation("exec-race", old_gen);
    let still = with_clients(|clients| {
        clients
            .get("exec-race")
            .is_some_and(|entry| entry.generation == new_gen)
    });
    assert!(still, "旧代号的迟到 detach 不得摘掉新连接");
    assert!(winner_client.is_alive(), "新连接仍存活");

    // ── 2b) 发号不读 CLIENTS 现值（D1：改回 entry.generation+1 的形态）──
    // 表里已是 new_gen；若发号读现值，下一次应得 new_gen+1 且随表变化，
    // 而全局计数器与表内容无关、只单调前进
    let before = with_clients(|clients| clients.get("exec-race").map(|e| e.generation));
    let g_next = next_generation();
    let after = next_generation();
    assert_ne!(g_next, after, "发号唯一");
    assert!(after > g_next, "发号单调");
    let still = with_clients(|clients| clients.get("exec-race").map(|e| e.generation));
    assert_eq!(before, still, "发号不得读写 CLIENTS（副作用为零）");
    // 若实现是「现值+1」：向表里塞一个远大于计数器的值，下一个号应当仍按
    // 计数器前进（而不是表值+1）——这是 D1 的行为学判定
    with_clients(|clients| {
        clients.insert(
            "exec-race".to_string(),
            ClientEntry {
                generation: GENERATION_MAX_SENTINEL,
                client: winner_client.clone(),
            },
        );
    });
    let g_after_big = next_generation();
    assert!(
        g_after_big < GENERATION_MAX_SENTINEL,
        "发号与表值无关（D1：不得回读 CLIENTS 现值）"
    );
    // 还原表
    with_clients(|clients| {
        clients.insert(
            "exec-race".to_string(),
            ClientEntry {
                generation: new_gen,
                client: winner_client.clone(),
            },
        );
    });

    // ── 2c) 替换关闭旧客户端 + Hello 改写（D6 的另一半 / 101(3)）——
    // 串行确定序、**全走真内核**：先小代号、再大代号，旧客户端必须被
    // 显式关闭；两次 attach 的 sink 都必须收到带匹配代号的
    // HelloWithGeneration（内核不做改写时 10/10 存活——现在在此咬住）
    {
        let (client_small, _) = attach_one();
        let (client_big, _) = attach_one();
        let gen_small = next_generation();
        let gen_big = next_generation();
        assert!(gen_big > gen_small, "串行发号递增");
        assert!(client_small.client.is_alive(), "小代号先注册时存活");
        register_attached("exec-race", gen_small, client_small.client.clone());
        assert!(client_big.client.is_alive(), "大代号待注册时存活");
        register_attached("exec-race", gen_big, client_big.client.clone());
        assert!(
            !client_small.client.is_alive(),
            "被替换的旧客户端必须关闭（D6：不得只插入不关闭）"
        );
        // Hello 改写经真内核验证：sink 必须收到 HelloWithGeneration（内核
        // 不做改写时收到裸 Hello、捕获为 None——F-TERM-101(3) 的回退在此
        // 咬住），代号互不相同且单调
        let (client_c, gen_c) = attach_via_kernel_and_capture(&runtime, "exec-race");
        let (client_d, gen_d) = attach_via_kernel_and_capture(&runtime, "exec-race");
        // Hello 由 sender 线程异步投递——等待捕获生效（有界 2s；内核不做
        // 改写时永远等不到，expect 超时即败——F-TERM-101(3) 的回退咬点）
        let wait_capture = |handle: &Arc<Mutex<Option<u64>>>| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                if let Some(g) = *handle.lock().unwrap() {
                    return g;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "sink 必须收到 HelloWithGeneration（101(3)：内核不做改写时捕获恒为 None）"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let gen_c = wait_capture(&gen_c);
        let gen_d = wait_capture(&gen_d);
        assert_ne!(gen_c, gen_d, "Hello 注入的代号互不相同");
        assert!(gen_d > gen_c, "Hello 注入的代号单调");
        // 捕获值即内核发号——绕过改写的形态（sink 收到裸 Hello）在此为 None
        drop(client_c);
        drop(client_d);
    }

    // ── 3) 同代不互踢（D5：<= 仲裁的回归形态）──
    let gen = next_generation();
    let (client_a, _) = attach_one();
    register_attached("exec-race", gen, client_a.client.clone());
    // 同代号再注册：should_replace 为假 → 后来者输、自关，先注册者不动
    let (client_b, _) = attach_one();
    register_attached("exec-race", gen, client_b.client.clone());
    assert!(
        !client_b.client.is_alive(),
        "同代号后来者按输家自关（不得互相覆盖）"
    );
    let winner_alive = with_clients(|clients| {
        clients
            .get("exec-race")
            .is_some_and(|entry| entry.generation == gen)
    });
    assert!(winner_alive, "先注册者保留");

    // ── 4) 按代移除真路径：同代移除成功并关闭 ──
    remove_if_generation("exec-race", gen);
    let gone = with_clients(|clients| clients.get("exec-race").is_none());
    assert!(gone, "同代 detach 正常移除");
    assert!(!client_a.client.is_alive(), "移除即关闭");

    stop.store(true, AtomicOrdering::SeqCst);
}

/// 并发用例的 runtime 目录：两线程共享同一个假宿主 socket（顶层 cfg(test)，
/// concurrent_attach 测试与模块内 tests 共用）。
#[cfg(test)]
static CONCURRENT_TEST_RUNTIME: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

// F-TERM-17：测试线程用 block_on 驱动 async 入口是合理用途（同 state.rs）。
#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// F-TERM-50：home 归属服务端解析——握手 homes 是唯一来源，前端路径
    /// 不再被信任；全局 home（kind=global）命中 KTD19 拒绝。
    #[test]
    fn terminal_home_resolves_from_handshake_and_rejects_global() {
        let homes = serde_json::json!([
            { "homeId": "h_ws", "kind": "workspace", "path": "/tmp/ws/.omt" },
            { "homeId": "h_g", "kind": "global", "path": "/Users/tester/.omt" },
        ]);
        assert_eq!(
            resolve_home_from_handshake(&homes, "h_ws").unwrap(),
            ("workspace".to_string(), "/tmp/ws/.omt".to_string())
        );
        assert!(resolve_home_from_handshake(&homes, "h_x").is_err());
        let (kind, path) = resolve_home_from_handshake(&homes, "h_g").unwrap();
        let denial = omt_exec::local::workspace_scope_denial(
            &kind,
            Path::new(&path),
            Some(std::path::Path::new("/Users/tester")),
        );
        assert!(denial.is_some(), "全局 home 不得开终端");
    }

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
