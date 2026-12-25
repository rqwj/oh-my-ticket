//! `omt mcp` (U14/R18, KD5): MCP server over stdio exposing the
//! agent-available action subset to external harnesses. One MCP process
//! connects to the RUNNING daemon (installed CLI → shared runtime, never
//! an embedded copy) and enrolls as kind:"mcp" with a deliberately
//! RESTRICTED credential: operations exclude the home and ui families
//! (R7 — no home administration, no adapter UI bags through MCP).
//!
//! Secrets hygiene (KTD8-adjacent): the credential token lives only in
//! process memory and on the wire to the local daemon — never in argv,
//! never on stderr, never in logs. stderr carries lifecycle log lines
//! only; every protocol error maps onto an MCP structured error.
//!
//! Transport: JSON-RPC 2.0 over stdio, **newline-delimited JSON** (the MCP
//! stdio transport contract — one message per line; F-ACC-9: the earlier
//! LSP-style `Content-Length` framing parsed nothing from real SDK
//! clients). Tools are generated from the SAME parity matrix the coverage
//! suite enforces (agent_available ∩ non-human_administrative), and each
//! tool's `inputSchema` is projected from `schema/commands.schema.json`
//! (F-ACC-10: an empty schema once left the model with no way to pass
//! `runId`), so tools/list can never drift from the protocol contract.
//!
//! 子项目 2（A6 / Q-5）：顶层会话在 daemon 工具之外**始终列出全部本地工具**
//! （`local_tools::LOCAL_TOOLS`——harness / exec 族）；`exec__start` 的 policy
//! 在调用时检查。注入桥（`--actor exec:*`）与带 `OMT_EXEC_ID` 的进程（被
//! 派发的 harness 自己起的 `omt mcp`）不暴露任何本地工具（Q-12 权限放大闸门）。
//! U11（KTD6）：终端主 agent 桥（环境 `OMT_MASTER_EXEC` + `--actor
//! master:<execId>`）经服务端校验后**例外放行**本地工具；伪造 / 已死 / 错配
//! 的标记与无标记的 master actor 声明一律按嵌套处理。校验经
//! `LocalTools::master_gate` 缝进行——本模块被 daemon 链接，不得直接引用
//! omt_exec（KD-E9）。
//! KTD12：daemon 调用经 `DaemonLink` 有界重连（daemon 重启 / 升级后重读
//! descriptor、重新握手），不重放结果未知的写请求。

use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use omt_domain::error::Problem;

use crate::cli::GlobalArgs;

/// Agent-available, MCP-exposed actions. MUST stay in lockstep with
/// schema/parity.schema.json (agent_available ∩ non-human_administrative)
/// — mcp_spec.rs asserts exact equality against the matrix file itself.
pub const MCP_TOOLS: &[&str] = &[
    "node/create",
    "node/get",
    "node/list",
    "node/tree",
    "node/search",
    "node/update",
    "node/move",
    "node/archive",
    "run/create",
    "run/get",
    "run/list",
    "run/control",
    "run/claim",
    "run/report",
    "run/add-members",
    "run/nudge-record",
    "run/interrupt",
    "events/resume",
    // home/declare is agent_available in the matrix but excluded here: the
    // mcp credential lacks the home operation family (R7), so the tool
    // would be dead weight — and omitting it keeps home administration
    // visibly out of the agent surface.
];

/// MCP tool name mapping: wire names replace '/' with '__' (MCP tool
/// names match [a-zA-Z0-9_-] in common client implementations).
fn wire_name(action: &str) -> String {
    action.replace('/', "__")
}

fn action_of(wire: &str) -> Option<&'static str> {
    MCP_TOOLS.iter().copied().find(|a| wire_name(a) == wire)
}

/// A6 / Q-5：本地工具的 tools/list 描述符。顶层会话始终列出全部本地工具
/// （`omt mcp` 不声明 listChanged，按 policy 隐藏会让中途开启派发后主控
/// 仍看不到 `exec__start`，必须重启 MCP）；policy 在调用时检查。
fn local_descriptors(local: Option<&dyn crate::local_tools::LocalTools>) -> Vec<serde_json::Value> {
    if local.is_none() {
        return Vec::new();
    }
    crate::local_tools::LOCAL_TOOLS
        .iter()
        .map(|t| {
            serde_json::json!({
                "name": wire_name(t.action),
                "description": t.description,
                "inputSchema": (t.input_schema)(),
            })
        })
        .collect()
}

/// daemon 工具 ∪ 本地工具（按注入身份过滤后的全集）。
fn all_tool_descriptors(
    local: Option<&dyn crate::local_tools::LocalTools>,
) -> Vec<serde_json::Value> {
    let mut tools = tool_descriptors();
    tools.extend(local_descriptors(local));
    tools
}

/// MCP wire 名（`exec__start`）→ 本地工具 action（`exec/start`）。
fn local_action_of(wire: &str) -> Option<&'static str> {
    crate::local_tools::LOCAL_TOOLS
        .iter()
        .map(|t| t.action)
        .find(|a| wire_name(a) == wire)
}

const PROTOCOL_VERSION: &str = "2024-11-05";

/// Run the stdio MCP server loop until stdin closes.
///
/// `local`（子项目 2 A5 引入的形参）：本地工具族实现，A6 起按 Q-5 暴露与
/// 路由；`omt` 二进制传入 `LocalImpl`，lib 侧调用方（如有）传 None。
/// 注入桥（actor `exec:*`）与带 `OMT_EXEC_ID` 的进程拿不到本地工具（Q-12）。
pub fn serve(
    globals: &GlobalArgs,
    local: Option<&dyn crate::local_tools::LocalTools>,
) -> Result<i32, Problem> {
    let runtime_dir = crate::paths::resolve(globals.runtime_dir.as_deref());
    // Bounded readiness wait: harnesses legitimately launch the mcp
    // process immediately after daemon-start, while the winner may still
    // be inside its boot window (descriptor written, listener not yet
    // accepting). Retry the live probe for up to 5s before refusing.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let descriptor = loop {
        let candidate = omt_client::read_descriptor(&runtime_dir).filter(|d| {
            crate::descriptor::pid_live(d.pid) && omt_client::endpoint_live(&d.endpoint)
        });
        if let Some(descriptor) = candidate {
            break descriptor;
        }
        if std::time::Instant::now() >= deadline {
            return Err(Problem::new(
                "NOT_FOUND",
                format!(
                    "no live daemon under {}; start one with `omt daemon-start`",
                    runtime_dir.display()
                ),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    // Restricted enrollment: node/run/events only — home administration
    // and adapter UI bags stay outside the agent surface (R7).
    let (actor, name) = enroll_identity(globals);
    // KTD6：master actor 受 daemon 64 字符 actorNamespace 上限约束——超限会被
    // Registry::issue 静默降级成 mcp:<pid>，主 agent 的 daemon 身份就再也对
    // 不上号。与其静默，启动时显式拒绝（execId 由执行面生成、长度可控，
    // 这条断言只在生成规则漂移时触发）。
    if actor.contains("/master:") && actor.chars().count() > 64 {
        return Err(Problem::new(
            "INVALID_INPUT",
            format!("master MCP actor 超过 daemon 的 64 字符上限（{actor}）——execId 过长"),
        ));
    }
    let requested_actor = actor.clone();
    let options = omt_client::EnrollOptions {
        kind: "mcp".into(),
        name: Some(name),
        actor_namespace: Some(actor),
        operations: Some(vec!["node".into(), "run".into(), "events".into()]),
        credential_path: None,
    };
    let enrollment = omt_client::Client::connect_and_enroll(&descriptor, &options)?;

    // F-U3-14: `Registry::issue` (auth.rs) downgrades an out-of-policy
    // actorNamespace request SILENTLY (never errors) — a length overflow
    // past its 64-char cap looks identical to a successful enroll from
    // here. Detect the mismatch so it is at least visible in the log
    // instead of only manifesting later as an unmatchable
    // executor_session_id.
    let granted = enrollment.handshake["credential"]["actorNamespace"].as_str();
    if identity_downgraded(&requested_actor, granted) {
        log_line("warning: daemon granted a narrower actor namespace than requested (see auth.rs Registry::issue)");
    }

    // Q-5 / Q-12：注入给 harness 的桥（actor exec:*），或被派发 harness 自己起的
    // omt mcp（进程环境带 OMT_EXEC_ID）都不暴露本地工具——被派发的 agent 不能再派发。
    // KTD6：master 桥（环境 OMT_MASTER_EXEC + actor master:<execId>）经服务端
    // 校验（agent 记录坐实 interactive+master、shim 存活、actor 同指）后暴露；
    // 伪造 / 已死 / 错配的标记，以及没有环境标记的 master actor 声明，一律按
    // 嵌套处理。校验经 LocalTools::master_gate 缝进行（实现只在 omt 二进制——
    // 本文件被 daemon 链接，不得直接引用 omt_exec，KD-E9）。调用时
    // （exec/start、exec/stop）LocalImpl 还会逐次重校验。
    let nested = globals
        .actor
        .as_deref()
        .is_some_and(|a| a.starts_with("exec:"))
        || std::env::var("OMT_EXEC_ID").is_ok_and(|v| !v.is_empty());
    let claimed_master_actor = globals
        .actor
        .as_deref()
        .is_some_and(|a| a.starts_with("master:"));
    let local_tools_allowed = !nested
        && match local {
            None => false,
            Some(tools) => match tools.master_gate() {
                Ok(validated) => validated || !claimed_master_actor,
                Err(reason) => {
                    log_line("warning: master 标记校验失败，本地工具不暴露（按嵌套处理）");
                    eprintln!("[omt-mcp] {reason}");
                    false
                }
            },
        };
    let local = local.filter(|_| local_tools_allowed);

    log_line("mcp server ready (scoped grant: node/run/events)");

    // KTD12：daemon 连接的有界重连壳。daemon 重启 / 升级会掐断 socket——
    // 长时间运行的主 agent 桥在下一次调用时重读 descriptor、重新握手；
    // 写操作仅在确认未执行时重试，结果未知则交还给调用方。
    let mut link = DaemonLink {
        runtime_dir: runtime_dir.clone(),
        original_homes: enrollment.handshake["credential"]["homes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|home| home.as_str().map(str::to_string))
            .collect(),
        options,
        client: enrollment.client,
    };

    // §49 mcp-stdio-worker：本地工具调用（exec__start 最长 60s 锁等待 + 30s
    // 就绪握手、harness__list ~14s 探测）放到**单个工作线程**上顺序执行——
    // serve 循环保持响应（ping / tools/list 立即应答），客户端超时放弃后仍
    // 可用 exec__list 凭 id 找回 execId。并发上界 = 1（本地工具共享同一把
    // 跨进程派发锁，并发跑也只会排队；daemon 工具仍在 serve 线程内联执行
    // ——它们只是 socket 往返）。本地调用的响应由工作线程乱序写出：JSON-RPC
    // 按 id 配对，乱序合法。`thread::scope` 让工作线程借用非 'static 的
    // `&dyn LocalTools`，serve 返回前 join（在途调用收尾完才退出，与旧实现
    // 的内联阻塞等价）。
    std::thread::scope(|scope| -> Result<i32, Problem> {
        let local_worker = local.map(|local| {
            let (tx, rx) = std::sync::mpsc::channel::<LocalCall>();
            scope.spawn(move || {
                for call in rx {
                    // §51 P3：通知形式（无 id）的 tools/call 不回包——JSON-RPC
                    // 通知没有响应；旧实现无条件写出 {"id":null,…} 违反协议。
                    if call.is_notification {
                        continue;
                    }
                    let response = call_local_tool(local, call.action, call.arguments, &call.id);
                    // 写失败（stdout 已关）时继续排空队列后退出
                    let _ = write_stdout_line(&response.to_string());
                }
            });
            tx
        });

        let stdin = std::io::stdin();
        let mut reader = BufReader::new(stdin.lock());

        while let Some(message) = read_frame(&mut reader)? {
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&message) else {
                continue;
            };
            let method = request["method"].as_str().unwrap_or_default();
            let id = request["id"].clone();

            // Notifications (no id) need no response.
            let is_notification = id.is_null();

            let response = match method {
                "initialize" => Some(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": PROTOCOL_VERSION,
                        "capabilities": { "tools": {} },
                        "serverInfo": {
                            "name": "omt-mcp",
                            "version": env!("CARGO_PKG_VERSION"),
                        },
                    },
                })),
                "notifications/initialized" | "notifications/cancelled" => None,
                "ping" => Some(serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
                "tools/list" => Some(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "tools": all_tool_descriptors(local) },
                })),
                "tools/call" => {
                    let name = request["params"]["name"].as_str().unwrap_or_default();
                    let arguments = request["params"]["arguments"].clone();
                    match action_of(name) {
                        Some(action) => Some(call_tool(&mut link, action, arguments, &id)),
                        None => match (&local_worker, local_action_of(name)) {
                            // §49：派给工作线程——本线程立刻回到读循环（ping
                            // 不被本地调用阻塞）；响应由工作线程按 id 写出。
                            // §51 P3：通知（无 id）不回包——is_notification
                            // 随派发传递，工作线程据此抑制响应写出。
                            (Some(tx), Some(action)) => {
                                match tx.send(LocalCall {
                                    action,
                                    arguments,
                                    id: id.clone(),
                                    is_notification,
                                }) {
                                    Ok(()) => None,
                                    Err(_) if is_notification => None,
                                    Err(_) => Some(error_reply(
                                        &id,
                                        -32603,
                                        "local tool worker unavailable",
                                    )),
                                }
                            }
                            _ => Some(error_reply(&id, -32602, &format!("unknown tool: {name}"))),
                        },
                    }
                }
                _ => {
                    if is_notification {
                        None
                    } else {
                        Some(error_reply(
                            &id,
                            -32601,
                            &format!("method not found: {method}"),
                        ))
                    }
                }
            };

            if let Some(response) = response {
                if !is_notification {
                    write_stdout_line(&response.to_string())
                        .map_err(|err| Problem::new("IO", format!("stdout write: {err}")))?;
                }
            }
        }
        Ok(0)
    })?;
    log_line("mcp server exiting (stdin closed)");
    Ok(0)
}

/// §49 mcp-stdio-worker：本地工具调用的一次派发（serve 线程 → 工作线程）。
/// §51 P3：`is_notification` = 请求无 id——JSON-RPC 通知不得有响应，工作
/// 线程据此跳过写出（此前无条件回包，输出 `{"id":null,…}`）。
struct LocalCall {
    action: &'static str,
    arguments: serde_json::Value,
    id: serde_json::Value,
    is_notification: bool,
}

/// KTD12：daemon 调用经此壳进行。传输层失败（omt_client 标记
/// `details.transport` 的 IO——daemon 业务层的 IO 不算）的处置见
/// [`TransportRoute`]（§97 F-TERM-133 决策：只读动词**不论失败阶段**都走
/// 全退避重连 + 重试——读幂等，且要等出 daemon 的重启窗口；写动词按阶段
/// 分流——写入阶段失败（请求未送达）立即重连一次并重放，响应阶段失败
/// 只立即重连修通道、不重放，原始错误交还调用方）。
struct DaemonLink {
    runtime_dir: std::path::PathBuf,
    options: omt_client::EnrollOptions,
    client: omt_client::Client,
    /// Preserve the initial grant across reconnects; newly declared workspaces
    /// must not become readable as a side effect of recovering the connection.
    original_homes: Vec<String>,
}

/// 重连尝试的退避间隔（总计 ≤ ~3s；成功即返回）。pub 供集成测试按总和
/// 推导耗时阈值（§95 F-TERM-131(2)）。
pub const RECONNECT_BACKOFF_MS: &[u64] = &[200, 700, 2000];
/// Backoff and all enrollment attempts share a single recovery window.
const RECONNECT_BUDGET: Duration = Duration::from_secs(3);

/// 重连后即使响应丢失也可安全重放的只读动词。
const READ_ONLY_ACTIONS: &[&str] = &[
    "node/get",
    "node/list",
    "node/tree",
    "node/search",
    "run/get",
    "run/list",
    "events/resume",
];

/// §97 F-TERM-133：传输层失败后的处置路由（纯函数——决策表由单测锁定，
/// e2e 只守行为）。只读动词幂等：不论失败阶段都全退避重连后重试（等出
/// daemon 重启窗口）；写动词按失败阶段分流。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransportRoute {
    /// 全退避重连后重试一次（只读动词——写入或响应阶段失败都适用）
    BoundedRetry,
    /// 立即重连一次（daemon 不在时不吃退避），连上**即重放**——写入阶段
    /// 失败意味着请求未送达，对端不可能执行过，重放安全
    ImmediateReplay,
    /// 立即重连一次修好通道，**不重放**（响应阶段失败 = 请求可能已执行），
    /// 原始错误交还调用方
    ReconnectOnly,
    /// 非传输层失败（含 daemon 业务层 IO——不带 transport 标记）——原样交还
    PassThrough,
}

fn route_transport(problem: &Problem, action: &str) -> TransportRoute {
    if problem.code != "IO" {
        return TransportRoute::PassThrough;
    }
    let Some(details) = problem.details.as_ref() else {
        return TransportRoute::PassThrough;
    };
    if details["transport"] != serde_json::json!(true) {
        return TransportRoute::PassThrough;
    }
    let read_only = READ_ONLY_ACTIONS.contains(&action);
    match (details["phase"].as_str(), read_only) {
        (Some("write"), true) | (Some("read"), true) => TransportRoute::BoundedRetry,
        (Some("write"), false) => TransportRoute::ImmediateReplay,
        (Some("read"), false) => TransportRoute::ReconnectOnly,
        _ => TransportRoute::PassThrough,
    }
}

impl DaemonLink {
    fn call(
        &mut self,
        action: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, Problem> {
        let problem = match self.client.call(action, params.clone()) {
            Ok(value) => return Ok(value),
            Err(problem) => problem,
        };
        let deadline = Instant::now() + RECONNECT_BUDGET;
        match route_transport(&problem, action) {
            TransportRoute::BoundedRetry => self.reconnect_bounded(deadline)?,
            TransportRoute::ImmediateReplay => {
                self.reconnect_once(deadline).map_err(|_| problem)?;
            }
            TransportRoute::ReconnectOnly => {
                let _ = self.reconnect_once(deadline);
                return Err(problem);
            }
            TransportRoute::PassThrough
                if omt_client::is_unknown_credential(&problem)
                    || self.can_refresh_home_scope(&problem, &params) =>
            {
                self.reconnect_once(deadline)?;
            }
            TransportRoute::PassThrough => return Err(problem),
        }
        // Never feed the retry back through recovery, even if the failure
        // changes from an authorization denial to a lost write response.
        self.client.call(action, params)
    }

    fn can_refresh_home_scope(&self, problem: &Problem, params: &serde_json::Value) -> bool {
        // Authorization rejects before execution, so a single retry is safe
        // even for writes. Never retry operation denials or unknown homes.
        crate::cli::home_scope_rehandshake_hint(problem)
            && params["homeId"]
                .as_str()
                .is_some_and(|home| self.original_homes.iter().any(|h| h == home))
    }

    /// 有界退避重连：重读存活 descriptor（daemon 重启后 endpoint / 令牌注册表
    /// 都是新的，旧连接与旧 token 都不可用），重新握手成功后替换客户端。
    fn reconnect_bounded(&mut self, deadline: Instant) -> Result<(), Problem> {
        let mut attempts = 0;
        for backoff in RECONNECT_BACKOFF_MS {
            let delay = Duration::from_millis(*backoff);
            if delay >= deadline.saturating_duration_since(Instant::now()) {
                break;
            }
            std::thread::sleep(delay);
            attempts += 1;
            if self.reconnect_once(deadline).is_ok() {
                return Ok(());
            }
        }
        Err(Problem::new(
            "IO",
            format!("daemon 连接断开且重连失败（已重试 {attempts} 次）"),
        ))
    }

    /// 单次立即重连（不睡）：descriptor 存活 + enroll 成功即替换客户端。
    fn reconnect_once(&mut self, deadline: Instant) -> Result<(), Problem> {
        if Instant::now() >= deadline {
            return Err(Problem::new("IO", "daemon 重连超时"));
        }
        // The enrollment connection itself is the endpoint liveness probe.
        let descriptor = omt_client::read_descriptor(&self.runtime_dir)
            .filter(|d| crate::descriptor::pid_live(d.pid))
            .ok_or_else(|| Problem::new("IO", "daemon descriptor 不可用"))?;
        let stream = std::os::unix::net::UnixStream::connect(&descriptor.endpoint)
            .map_err(|err| Problem::new("IO", format!("endpoint connect: {err}")))?;
        // Interrupt both reads and writes at the absolute deadline. A per-read
        // timeout would restart on every partial line or notification. Keep
        // this guard local to enrollment so it cannot interrupt a later write.
        let interrupt = stream
            .try_clone()
            .map_err(|err| Problem::new("IO", format!("stream clone: {err}")))?;
        let mut client = omt_client::Client::from_stream(stream);
        let enrollment = std::thread::scope(|scope| {
            let (done, wait) = std::sync::mpsc::channel::<()>();
            std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                        wait.recv_timeout(remaining)
                    {
                        let _ = interrupt.shutdown(std::net::Shutdown::Both);
                    }
                })
                .map_err(|err| Problem::new("IO", format!("enrollment timer: {err}")))?;
            let result = client.enroll_with_homes(&self.options, &self.original_homes);
            drop(done);
            result.map_err(|err| Problem::new("IO", format!("重连失败: {err}")))
        });
        if Instant::now() >= deadline {
            return Err(Problem::new("IO", "daemon 重连超时"));
        }
        enrollment?;
        self.client = client;
        log_line("daemon 连接已重连（KTD12）");
        Ok(())
    }
}

/// 单行写 stdout 并 flush——serve 线程与本地工具工作线程共用（各自的锁在
/// write 期间互斥；锁随写结束释放，读 stdin 期间不持锁，工作线程不会被
/// 挡死）。
fn write_stdout_line(body: &str) -> std::io::Result<()> {
    let stdout = std::io::stdout();
    let mut writer = stdout.lock();
    writeln!(writer, "{body}")?;
    writer.flush()
}

/// tools/list descriptors: one MCP tool per exposed action, named with
/// the '__' mapping, carrying a permissive object input schema (params
/// pass through to the daemon verbatim — the daemon's own schema
/// validation remains the authority).
fn tool_descriptors() -> Vec<serde_json::Value> {
    let (commands, common) = schemas();
    MCP_TOOLS
        .iter()
        .map(|action| {
            let params = params_def_of(action)
                .and_then(|name| commands.pointer(&format!("/$defs/{name}")))
                .cloned()
                // 双定义源（F-EXPOSE-2）：common（跨文件引用）+ commands
                // 文档自身（同文件 $defs 引用）一次递归扫净
                .map(|def| resolve_refs_in(def, &[common, commands], &[]))
                .unwrap_or_else(|| serde_json::json!({ "type": "object" }));
            let description = params
                .get("description")
                .and_then(|d| d.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!("OMT daemon action {action} (agent-available subset, parity-matrix governed)")
                });
            serde_json::json!({
                "name": wire_name(action),
                "description": description,
                "inputSchema": params,
            })
        })
        .collect()
}

/// action → `commands.schema.json` `$defs` 中的 params 定义名。
/// schema 文件本身没有机器可读的 method→def 映射（描述前缀只有部分带
/// `Method` 标记），映射表与 MCP_TOOLS 同级维护——单元测试强制每个
/// MCP 工具都解析出定义，缺项即红（防漂移）。
fn params_def_of(action: &str) -> Option<&'static str> {
    Some(match action {
        "node/create" => "CreateNodeParams",
        "node/get" => "GetNodeParams",
        "node/list" => "ListNodeParams",
        "node/tree" => "TreeParams",
        "node/search" => "SearchNodesParams",
        "node/update" => "UpdateNodeParams",
        "node/move" => "MoveNodeParams",
        "node/archive" => "ArchiveNodeParams",
        "run/create" => "RunCreateParams",
        "run/get" => "RunGetParams",
        "run/list" => "RunListParams",
        "run/control" => "RunControlParams",
        "run/claim" => "ClaimRunParams",
        "run/report" => "ReportRunParams",
        "run/add-members" => "RunAddMembersParams",
        "run/nudge-record" => "RunNudgeRecordParams",
        "run/interrupt" => "RunInterruptParams",
        "events/resume" => "EventsResumeParams",
        _ => return None,
    })
}

const COMMANDS_SCHEMA: &str = include_str!("../../../schema/commands.schema.json");
const COMMON_SCHEMA: &str = include_str!("../../../schema/common.schema.json");

fn schemas() -> &'static (serde_json::Value, serde_json::Value) {
    static SCHEMAS: std::sync::OnceLock<(serde_json::Value, serde_json::Value)> =
        std::sync::OnceLock::new();
    SCHEMAS.get_or_init(|| {
        (
            serde_json::from_str(COMMANDS_SCHEMA).expect("commands.schema.json parses"),
            serde_json::from_str(COMMON_SCHEMA).expect("common.schema.json parses"),
        )
    })
}

/// 递归内联 `$ref`（跨文件引用只指向 common.schema.json 的 `$defs`；
/// 解析失败原样保留——仍是合法 JSON Schema，但单元测试会拦住新增引用形状）。
/// 递归内联**全部** `$ref`（F-EXPOSE-2）：跨文件（common.schema.json）与
/// 同文件 `$defs` 一视同仁——`exposure: direct` 会把工具 schema 原样送进
/// 模型 API 请求，moonshot 等严格校验器不认保留 `$ref/$defs` 的形状
/// （Agent 28 实测 400：`$defs not found for reference: #/$defs/NodeFilter`）。
/// `defs_sources` 按序查找 `/$defs/{name}`（前查前得）；引用环守卫——
/// 展开链上出现同名定义即原样保留（病态 schema 不死循环）。
fn resolve_refs_in(
    value: serde_json::Value,
    defs_sources: &[&serde_json::Value],
    expanding: &[String],
) -> serde_json::Value {
    match value {
        serde_json::Value::Object(mut map) => {
            if let Some(reference) = map.get("$ref").and_then(|v| v.as_str()) {
                let name = reference.rsplit('/').next().unwrap_or(reference);
                if expanding.iter().any(|n| n == name) {
                    return serde_json::Value::Object(map); // 引用环
                }
                for source in defs_sources {
                    if let Some(def) = source.pointer(&format!("/$defs/{name}")) {
                        let mut next = expanding.to_vec();
                        next.push(name.to_string());
                        return resolve_refs_in(def.clone(), defs_sources, &next);
                    }
                }
                return serde_json::Value::Object(map);
            }
            for v in map.values_mut() {
                *v = resolve_refs_in(v.take(), defs_sources, expanding);
            }
            serde_json::Value::Object(map)
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .into_iter()
                .map(|v| resolve_refs_in(v, defs_sources, expanding))
                .collect(),
        ),
        other => other,
    }
}

/// One tool invocation → one daemon call; the daemon Problem maps onto an
/// MCP structured error (isError content + code in the message), never a
/// transport-level failure. KTD12：传输层失败经 DaemonLink 有界重连。
fn call_tool(
    link: &mut DaemonLink,
    action: &str,
    arguments: serde_json::Value,
    id: &serde_json::Value,
) -> serde_json::Value {
    let params = if arguments.is_object() {
        arguments
    } else {
        serde_json::json!({})
    };
    match link.call(action, params) {
        Ok(result) => serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&result).unwrap_or_default() }],
                "isError": false,
            },
        }),
        Err(problem) => serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{
                    "type": "text",
                    "text": format!("{}: {}", problem.code, problem.message),
                }],
                "isError": true,
            },
        }),
    }
}

fn error_reply(id: &serde_json::Value, code: i64, message: &str) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

/// 本地工具调用：Problem → isError（与 daemon 工具同一映射）。policy（含
/// `allowFromMcp` 未开启）由 LocalImpl / omt_exec::local 在调用时检查。
fn call_local_tool(
    local: &dyn crate::local_tools::LocalTools,
    action: &str,
    arguments: serde_json::Value,
    id: &serde_json::Value,
) -> serde_json::Value {
    let args = if arguments.is_object() {
        arguments
    } else {
        serde_json::json!({})
    };
    let outcome = local.call(crate::local_tools::LocalCaller::Mcp, action, args);
    match outcome {
        Ok(result) => serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&result).unwrap_or_default() }],
                "isError": false,
            },
        }),
        Err(problem) => serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{
                    "type": "text",
                    "text": format!("{}: {}", problem.code, problem.message),
                }],
                "isError": true,
            },
        }),
    }
}

/// stderr lifecycle line — secrets hygiene: never log anything beyond
/// static text (no params, no tokens, no paths with user data).
fn log_line(text: &str) {
    eprintln!("[omt-mcp] {text}");
}

/// Read one newline-delimited JSON message; None at clean EOF.
///
/// **F-ACC-9**: MCP stdio transport is newline-delimited JSON (one message
/// per line, no embedded newlines) — NOT LSP-style `Content-Length` framing.
/// The previous framing parsed nothing from real MCP clients (opencode/omp
/// SDKs), so their `initialize` timed out and the server was silently
/// dropped from the session toolset.
fn read_frame(reader: &mut impl BufRead) -> Result<Option<String>, Problem> {
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|err| Problem::new("IO", format!("stdin read: {err}")))?;
        if read == 0 {
            return Ok(None); // EOF
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue; // tolerate stray blank lines
        }
        return Ok(Some(trimmed.to_string()));
    }
}

/// U3: enrollment 身份——desktop 派发时经 `--actor exec:<execId>` 指定执行者
/// 身份，使 `run_items.executor_session_id` 可精确定位派发方（§3.3 身份纪律）。
///
/// **F-U3-2**：`Registry::issue`（auth.rs）只授予等于 base（`mcp:<pid>`）或以
/// `base/` 为前缀的 actor namespace——一个裸的 `exec:<execId>` 既不等于 base
/// 也不以其为前缀，会被**静默**降级回 `mcp:<pid>`，且不报错。因此这里把请求
/// 的 actor 规整成 `mcp:<pid>/exec:<execId>` 这一嵌套形式再送去 enroll，才能
/// 被 daemon 实际采纳；未指定时保持 `mcp:<pid>` 兼容（F18/F19：原为硬编码）。
///
/// **F-U3-14（决策，二次评审 §10）**：嵌套形式把 pid 重新绑进了身份——如果
/// harness 中途重启 `omt mcp`（新 pid），新连接的 actor 变成
/// `mcp:<新pid>/exec:<execId>`，与旧连接持有的租约 actor 不再字符串相等，
/// `authorize_report` 会拒绝用旧租约 report。**这是刻意接受的 v1 权衡**，
/// 而非需要在 daemon 侧放行裸 `exec:` 前缀的理由——后者需要修改
/// `Registry::issue` 的授权策略，属于独立安全评审范畴，不在本单元做。MCP
/// 中途重启视为罕见事件，交给既有的 15 分钟租约 TTL（interrupted → retry）
/// 兜底恢复，与 desktop/执行器崩溃走的是同一条路径。desktop 侧按
/// `executor_session_id.ends_with("/exec:<execId>")` 匹配，不做精确相等。
///
/// 64 字符上限（`Registry::issue`）留给 execId 的预算：`mcp:` + pid（最多
/// 7 位）+ `/exec:` 已占约 17 字符，execId 建议控制在 40 字符以内；超限会
/// 被静默降级（见 `serve()` 里 enroll 后的 `identity_downgraded` 检测）。
///
/// 返回 (actor, name)。
fn enroll_identity(globals: &GlobalArgs) -> (String, String) {
    let base = format!("mcp:{}", std::process::id());
    let actor = match globals.actor.as_deref() {
        Some(requested) if !requested.is_empty() => format!("{base}/{requested}"),
        _ => base,
    };
    let name = format!("omt-mcp-{actor}");
    (actor, name)
}

/// F-U3-14: 真代表 daemon 实际授予的 actorNamespace 与我们请求的不同——
/// `Registry::issue` 对策略外的请求是**静默**降级（从不报错），这是唯一能
/// 探知它发生过的方式。纯函数，不依赖真实 daemon 连接，便于单测覆盖。
fn identity_downgraded(requested: &str, granted: Option<&str>) -> bool {
    granted != Some(requested)
}

#[cfg(test)]
mod tests {

    /// §97 F-TERM-133：路由决策表——阶段 × 只读/写 全组合 + 非传输失败。
    ///（e2e 守行为；「阶段标反」「业务 IO 算断线」这类分类变异在此失败。）
    #[test]
    fn transport_route_table() {
        let problem = |phase: Option<&str>| {
            let mut p = Problem::new("IO", "probe");
            p.details = Some(serde_json::json!({
                "transport": true,
                "phase": phase,
            }));
            p
        };
        use TransportRoute::*;
        // 只读动词：任一阶段都全退避重试（幂等，且等出重启窗口）
        assert_eq!(
            route_transport(&problem(Some("write")), "node/list"),
            BoundedRetry
        );
        assert_eq!(
            route_transport(&problem(Some("read")), "node/list"),
            BoundedRetry
        );
        // 写动词：写入阶段（请求未送达）立即重连后重放；响应阶段只修通道
        assert_eq!(
            route_transport(&problem(Some("write")), "node/create"),
            ImmediateReplay
        );
        assert_eq!(
            route_transport(&problem(Some("read")), "node/create"),
            ReconnectOnly
        );
        // 非传输失败：daemon 业务层 IO（无标记）、其他 code、未知 phase
        let mut business = Problem::new("IO", "backup failed");
        business.details = Some(serde_json::json!({}));
        assert_eq!(route_transport(&business, "node/list"), PassThrough);
        assert_eq!(
            route_transport(&Problem::new("NOT_FOUND", "x"), "node/list"),
            PassThrough
        );
        assert_eq!(
            route_transport(&problem(Some("garbage")), "node/list"),
            PassThrough
        );
        assert_eq!(route_transport(&problem(None), "node/list"), PassThrough);
    }

    use super::*;
    use serde_json::{json, Value};
    use std::os::unix::net::{UnixListener, UnixStream};

    fn recovery_fixture(dir: &std::path::Path) -> (DaemonLink, UnixStream, UnixListener) {
        let socket = dir.join("renew.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::fs::write(
            omt_client::descriptor_path(dir),
            json!({"schemaVersion":1, "endpoint":socket, "generation":1,
                "pid":std::process::id(), "bootToken":"test"})
            .to_string(),
        )
        .unwrap();
        let (stream, peer) = UnixStream::pair().unwrap();
        let mut client = omt_client::Client::from_stream(stream);
        client.set_token("old".into());
        let link = DaemonLink {
            runtime_dir: dir.to_owned(),
            options: omt_client::EnrollOptions {
                kind: "mcp".into(),
                actor_namespace: Some("mcp:1/exec:test".into()),
                operations: Some(vec!["node".into(), "run".into(), "events".into()]),
                ..Default::default()
            },
            original_homes: vec!["h_original".into()],
            client,
        };
        (link, peer, listener)
    }

    fn read_request(reader: &mut BufReader<UnixStream>) -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn expired_mcp_credential_retries_write_once_with_original_scopes() {
        for outcome in ["created", "denied-again", "lost-response"] {
            let tmp = tempfile::tempdir().unwrap();
            let (mut link, peer, listener) = recovery_fixture(tmp.path());
            let server = std::thread::spawn(move || {
                let denial = |id: &Value| {
                    crate::server::error_response_for_problem(
                        id,
                        crate::auth::unauthorized("unknown-credential"),
                    )
                };
                let mut old = BufReader::new(peer);
                let first = read_request(&mut old);
                assert_eq!(first["method"], "node/create");
                assert_eq!(first["params"]["credential"]["token"], "old");
                writeln!(old.get_mut(), "{}", denial(&first["id"])).unwrap();

                let (stream, _) = listener.accept().unwrap();
                drop(listener);
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut fresh = BufReader::new(stream);
                let handshake = read_request(&mut fresh);
                assert_eq!(handshake["method"], "handshake/request");
                assert_eq!(handshake["params"]["client"]["kind"], "mcp");
                assert_eq!(
                    handshake["params"]["requestedScopes"],
                    json!({"homes":["h_original"], "actorNamespace":"mcp:1/exec:test",
                        "operations":["node","run","events"]})
                );
                let grant = json!({"id":handshake["id"], "result":{
                    "credential":{"token":"fresh","homes":["h_original"]}
                }});
                writeln!(fresh.get_mut(), "{grant}").unwrap();
                let retry = read_request(&mut fresh);
                assert_eq!(retry["method"], "node/create");
                assert_eq!(retry["params"]["homeId"], "h_original");
                assert_eq!(retry["params"]["credential"]["token"], "fresh");
                let reply = match outcome {
                    "created" => json!({"id":retry["id"], "result":{"created":true}}).to_string(),
                    "denied-again" => denial(&retry["id"]),
                    _ => return,
                };
                writeln!(fresh.get_mut(), "{reply}").unwrap();
                assert_eq!(fresh.read_line(&mut String::new()).unwrap(), 0);
            });
            let result = link.call("node/create", json!({"homeId":"h_original"}));
            assert_eq!(link.client.token(), "fresh");
            drop(link);
            server.join().unwrap();
            match outcome {
                "created" => assert_eq!(result.unwrap()["created"], true),
                "denied-again" => assert_eq!(result.unwrap_err().code, "UNAUTHORIZED"),
                _ => assert_eq!(result.unwrap_err().code, "IO"),
            }
        }
    }

    #[test]
    fn stalled_reconnect_enrollment_uses_remaining_recovery_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut link, _peer, listener) = recovery_fixture(tmp.path());
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            // The peer never replies. A timeout here fails the test instead
            // of hanging the suite if enrollment stops enforcing its deadline.
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut stalled = BufReader::new(stream);
            assert_eq!(read_request(&mut stalled)["method"], "handshake/request");
            assert_eq!(stalled.read_line(&mut String::new()).unwrap(), 0);
        });
        let deadline = Instant::now() + Duration::from_millis(500);
        let error = link.reconnect_bounded(deadline).unwrap_err();
        assert_eq!(error.code, "IO");
        assert_eq!(link.client.token(), "old");
        server.join().unwrap();
    }

    #[test]
    fn stalled_reconnect_write_is_interrupted_at_the_enrollment_deadline() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut link, _peer, listener) = recovery_fixture(tmp.path());
        // Exceed the socket send buffer while the peer consumes no bytes.
        link.original_homes = vec!["h".repeat(1024 * 1024)];
        let (finished, hold) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (_stalled, _) = listener.accept().unwrap();
            hold.recv_timeout(Duration::from_secs(3)).unwrap();
        });
        let deadline = Instant::now() + Duration::from_millis(500);
        let error = link.reconnect_once(deadline).unwrap_err();
        finished.send(()).unwrap();
        server.join().unwrap();
        assert_eq!(error.code, "IO");
        assert!(error.message.contains("超时"));
        assert_eq!(link.client.token(), "old");
    }

    fn globals(actor: Option<&str>) -> GlobalArgs {
        GlobalArgs {
            runtime_dir: None,
            homes: Vec::new(),
            json: false,
            actor: actor.map(str::to_string),
        }
    }

    #[test]
    fn enroll_identity_nests_explicit_actor_under_mcp_pid_base() {
        // F-U3-2: must be base or base/nested (auth.rs Registry::issue) —
        // a bare "exec:e1" would be silently downgraded by the daemon.
        let (actor, name) = enroll_identity(&globals(Some("exec:e1")));
        assert!(actor.starts_with("mcp:"), "{actor}");
        assert!(actor.ends_with("/exec:e1"), "{actor}");
        assert_eq!(name, format!("omt-mcp-{actor}"));
    }

    #[test]
    fn enroll_identity_defaults_to_bare_mcp_pid_namespace() {
        let (actor, _name) = enroll_identity(&globals(None));
        assert!(actor.starts_with("mcp:"), "{actor}");
        assert!(!actor.contains('/'), "{actor}");
    }

    #[test]
    fn identity_downgraded_detects_daemon_mismatch() {
        assert!(!identity_downgraded("mcp:1/exec:e1", Some("mcp:1/exec:e1")));
        assert!(identity_downgraded("mcp:1/exec:e1", Some("mcp:1")));
        assert!(identity_downgraded("mcp:1/exec:e1", None));
    }

    /// A6 / Q-5：本地工具以 `__` 映射名进入 tools/list，name↔action 双向
    /// 对得上；未注入实现（或注入桥）时一个都不列。
    #[test]
    fn local_tool_descriptors_cover_the_family_and_map_back() {
        struct Noop;
        impl crate::local_tools::LocalTools for Noop {
            fn call(
                &self,
                _caller: crate::local_tools::LocalCaller,
                _tool: &str,
                _args: serde_json::Value,
            ) -> Result<serde_json::Value, omt_storage::Problem> {
                Ok(serde_json::json!({}))
            }
        }
        assert!(local_descriptors(None).is_empty(), "未注入 → 不暴露");

        let tools = local_descriptors(Some(&Noop));
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        let expected: Vec<String> = crate::local_tools::LOCAL_TOOLS
            .iter()
            .map(|t| wire_name(t.action))
            .collect();
        assert_eq!(
            names,
            expected.iter().map(String::as_str).collect::<Vec<_>>(),
            "全部 8 个本地工具都列出"
        );
        for tool in &tools {
            assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
            assert!(
                tool["inputSchema"]["properties"]
                    .as_object()
                    .is_some_and(|p| !p.is_empty()),
                "{tool}"
            );
        }
        for action in crate::local_tools::LOCAL_TOOLS.iter().map(|t| t.action) {
            assert_eq!(local_action_of(&wire_name(action)), Some(action));
        }
        assert_eq!(local_action_of("node__list"), None, "daemon 工具不在此表");
    }

    /// F-ACC-10 回归：每个 MCP 工具的 inputSchema 必须从
    /// commands.schema.json 解析出定义（映射缺项或 def 消失即红），
    /// 且 properties 非空——空 schema 曾让模型无从传 runId。
    #[test]
    fn every_mcp_tool_resolves_a_params_schema() {
        let (commands, common) = schemas();
        for action in MCP_TOOLS {
            let def_name =
                params_def_of(action).unwrap_or_else(|| panic!("{action} 缺 Params 映射"));
            let def = commands
                .pointer(&format!("/$defs/{def_name}"))
                .unwrap_or_else(|| panic!("{def_name} 不在 commands.schema.json"));
            let resolved = resolve_refs_in(def.clone(), &[common, commands], &[]);
            assert_eq!(resolved["type"], "object", "{action}");
            let props = resolved["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{action} 无 properties: {resolved}"));
            assert!(!props.is_empty(), "{action} properties 为空");
        }
    }

    /// F-EXPOSE-2 回归：direct 模式下工具 schema 进 API 请求——任何
    /// `$ref`（含同文件 $defs）都不得残留（moonshot 校验器拒绝）。
    #[test]
    fn tool_schemas_fully_inlined_no_refs_remain() {
        let tools = tool_descriptors();
        let raw = serde_json::to_string(&tools).unwrap();
        assert!(
            !raw.contains("$ref"),
            "schema 残留 $ref: {}",
            &raw[..raw.len().min(400)]
        );
        assert!(!raw.contains("$defs"), "schema 残留 $defs");
        // 具体抽查：node__list 的 filter（原 #/$defs/NodeFilter）已内联成对象
        let list = tools
            .iter()
            .find(|t| t["name"] == "node__list")
            .expect("node__list");
        let filter = list
            .pointer("/inputSchema/properties/filter")
            .expect("filter 属性存在");
        assert!(
            filter.get("type").is_some() || filter.get("properties").is_some(),
            "filter 应为内联对象: {filter}"
        );
    }

    /// F-ACC-10 回归：run__claim 必须声明 homeId/runId（required）且
    /// $ref 已内联（runId 解析出 type:string——客户端 SDK 拿不到
    /// 跨文件 $ref 的形状）。
    #[test]
    fn claim_tool_schema_requires_home_and_run_inlined() {
        let tools = tool_descriptors();
        let claim = tools
            .iter()
            .find(|t| t["name"] == "run__claim")
            .expect("run__claim 在 tools/list");
        let required: Vec<&str> = claim["inputSchema"]["required"]
            .as_array()
            .expect("required 数组")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(required.contains(&"homeId"), "{claim}");
        assert!(required.contains(&"runId"), "{claim}");
        assert_eq!(
            claim["inputSchema"]["properties"]["runId"]["type"],
            "string"
        );
        assert!(
            claim["inputSchema"]["properties"]["runId"]
                .get("$ref")
                .is_none(),
            "$ref 必须已内联: {claim}"
        );
    }
}
