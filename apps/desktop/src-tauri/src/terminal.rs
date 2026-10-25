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
use std::sync::{Arc, Mutex};

use omt_exec::pty_client::{self, AttachFailure, ClientEvent};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::State;

use crate::daemon;
use crate::state::SharedSession;

/// 每个 exec 的活跃客户端（输入 / resize / detach 用）。attach 被接管时
/// 覆盖旧条目——旧客户端的读线程由宿主端 Evicted 或 EOF 收尾。
static CLIENTS: Mutex<BTreeMap<String, Arc<pty_client::PtyClient>>> = Mutex::new(BTreeMap::new());

fn with_clients<T>(f: impl FnOnce(&mut BTreeMap<String, Arc<pty_client::PtyClient>>) -> T) -> T {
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
    },
    /// 协议不兼容（升级后的旧 shim）→ 提示「恢复会话」
    Incompatible {
        detail: String,
    },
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
        let sink = {
            let channel = channel.clone();
            Box::new(move |event: ClientEvent| channel_event(&channel, event))
                as Box<dyn Fn(ClientEvent) + Send>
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
                // 首条 Json 消息：起始偏移（前端据此初始化 offset 跟踪）
                let _ = channel.send(InvokeResponseBody::Json(
                    serde_json::to_string(&serde_json::json!({
                        "type": "hello", "offset": attached.initial_offset,
                    }))
                    .unwrap_or_default(),
                ));
                let offset = attached.client.offset();
                with_clients(|clients| {
                    clients.insert(exec_id.clone(), attached.client.clone());
                });
                Ok(AttachStatus::Attached { offset })
            }
            Err(failure) => Ok(AttachStatus::from(failure)),
        }
    })
    .await
    .map_err(|err| format!("terminal attach task failed: {err}"))?
}

/// 终端输入（原始字节）。写 socket 在阻塞线程池（CF5）。
#[tauri::command(async)]
pub async fn terminal_write(exec_id: String, bytes: Vec<u8>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let client = with_clients(|clients| clients.get(&exec_id).cloned());
        let Some(client) = client else {
            return Err(format!("exec {exec_id} 没有活跃的终端连接"));
        };
        client.write_input(&bytes)
    })
    .await
    .map_err(|err| format!("terminal write task failed: {err}"))?
}

/// 窗口尺寸变化（防抖在前端，KTD15 的 150ms）。
#[tauri::command(async)]
pub async fn terminal_resize(exec_id: String, cols: u16, rows: u16) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let client = with_clients(|clients| clients.get(&exec_id).cloned());
        let Some(client) = client else {
            return Err(format!("exec {exec_id} 没有活跃的终端连接"));
        };
        client.resize(cols.max(1), rows.max(1))
    })
    .await
    .map_err(|err| format!("terminal resize task failed: {err}"))?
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
            )
        })
        .await
}

/// 主动断开（面板销毁 / 切走时不保留连接；会话继续由 detached shim 持有）。
#[tauri::command(async)]
pub async fn terminal_detach(exec_id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let client = with_clients(|clients| clients.remove(&exec_id));
        if let Some(client) = client {
            // 关闭写端即可：reader 线程随 EOF 退出，宿主端也因对端关闭清掉
            // 当前客户端
            client.detach();
        }
        Ok(())
    })
    .await
    .map_err(|err| format!("terminal detach task failed: {err}"))?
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
