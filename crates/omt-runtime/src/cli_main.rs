//! `omt` CLI binary entry (thin): the verb surface lives in the library.
//!
//! The hidden `exec-shim` verb (design §3.2 / KD-E1) is dispatched HERE, not
//! in the library: the `omt_exec` wiring must stay out of `omt_runtime`'s lib
//! so `omt-daemon` never links it (KD-E9, verified by the Task 8 nm check).
//! The dispatch also has to precede `cli::real_run_code` — the library's
//! `signal::install` masks SIGTERM/SIGINT on every thread and consumes them
//! from a sigwait thread, so the shim's own handler would never fire (F1).
//!
//! 子项目 2（A5 / Q-1）：本地工具族的执行面实现同样只属于本二进制——
//! `mod local_impl;` 不进 lib.rs，omt-daemon 不编译不链接它（KD-E9）。

mod local_impl;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = codex_master_entry(&args) {
        std::process::exit(code);
    }
    if let Some(code) = exec_hook_entry(&args) {
        std::process::exit(code);
    }
    if let Some(code) = exec_shim_entry(&args) {
        std::process::exit(code);
    }
    let runtime_dir =
        omt_runtime::paths::resolve(omt_runtime::cli::runtime_dir_arg(&args).as_deref());
    let local = local_impl::LocalImpl::new(runtime_dir);
    std::process::exit(omt_runtime::cli::real_run_code_with(Some(&local)));
}

/// Only the canonical hidden invocation is accepted. Reuse the shim's strict
/// ID/runtime parser, without changing domain CLI dispatch or daemon linkage.
fn codex_master_entry(args: &[String]) -> Option<i32> {
    let index = if args.first().map(String::as_str) == Some("--runtime-dir") {
        2
    } else {
        0
    };
    if args.get(index).map(String::as_str) != Some("codex-master") {
        return None;
    }
    let mut rewritten = args.to_vec();
    rewritten[index] = "exec-shim".into();
    Some(match omt_runtime::cli::parse_exec_shim(&rewritten) {
        omt_runtime::cli::ExecShimParse::Target(target) => omt_exec::codex_master::run(
            &target.runtime_dir,
            &target.home_id,
            &target.agent_id,
            &target.exec_id,
        ),
        _ => {
            eprintln!("invalid codex-master invocation");
            omt_runtime::cli::EXIT_USAGE
        }
    })
}

/// `omt [--runtime-dir <d>] exec-shim <homeId> <agentId> <execId>`：每 exec
/// 一个分离 shim，launcher 拉起。返回 None 表示不是 exec-shim 调用。
/// KTD11：`omt exec-hook session-start`——claude 的 SessionStart hook 上报
/// 会话 ID。目标 exec 只从环境解析（OMT_MASTER_EXEC 优先，KTD6；退回
/// OMT_EXEC_ID），stdin 的 session_id 写回 harnessSessionRef。
fn exec_hook_entry(args: &[String]) -> Option<i32> {
    use omt_runtime::cli::{ExecHookParse, EXIT_USAGE};
    match omt_runtime::cli::parse_exec_hook(args) {
        ExecHookParse::NotExecHook => None,
        ExecHookParse::Usage => {
            eprintln!("usage: omt [--runtime-dir <dir>] exec-hook <hook>");
            Some(EXIT_USAGE)
        }
        ExecHookParse::Target(target) => {
            if target.hook == "codex-context" {
                return Some(
                    match omt_exec::codex_master::hook_context(&target.runtime_dir) {
                        Ok(value) => {
                            println!("{value}");
                            0
                        }
                        Err(reason) => {
                            eprintln!("{reason}");
                            omt_runtime::cli::EXIT_PROBLEM
                        }
                    },
                );
            }
            if target.hook != "session-start" {
                eprintln!("unknown exec hook: {}", target.hook);
                return Some(EXIT_USAGE);
            }
            Some(run_session_start_hook(&target.runtime_dir))
        }
    }
}

/// session-start 内芯：stdin 事件 JSON → session_id → 目标 exec 记录。
fn run_session_start_hook(runtime_dir: &std::path::Path) -> i32 {
    use omt_runtime::cli::EXIT_PROBLEM;
    use std::io::Read;
    let mut stdin = String::new();
    if std::io::stdin().read_to_string(&mut stdin).is_err() {
        eprintln!("exec-hook: read stdin failed");
        return EXIT_PROBLEM;
    }
    let session = serde_json::from_str::<serde_json::Value>(&stdin)
        .ok()
        .and_then(|event| {
            event["session_id"]
                .as_str()
                .or_else(|| event["sessionId"].as_str())
                .map(str::to_string)
        });
    let Some(session) = session else {
        eprintln!("exec-hook: stdin 事件缺少 session_id");
        return EXIT_PROBLEM;
    };
    // 目标只认环境：OMT_MASTER_EXEC=<homeId>/<agentId>/<execId>（KTD6）优先，
    // OMT_EXEC_ID（Q-12）跨 home 定位
    let target = std::env::var("OMT_MASTER_EXEC")
        .ok()
        .and_then(|value| {
            let mut parts = value.splitn(3, '/');
            match (parts.next(), parts.next(), parts.next()) {
                (Some(home), Some(agent), Some(exec)) if !exec.is_empty() => {
                    Some((home.to_string(), agent.to_string(), exec.to_string()))
                }
                _ => None,
            }
        })
        .or_else(|| {
            let exec = std::env::var("OMT_EXEC_ID").ok()?;
            omt_exec::control::find_exec(runtime_dir, &exec)
                .ok()
                .flatten()
                .map(|loc| (loc.home_id, loc.agent.id, exec))
        });
    let Some((home_id, agent_id, exec_id)) = target else {
        eprintln!("exec-hook: 无法从环境解析目标 exec（OMT_MASTER_EXEC / OMT_EXEC_ID）");
        return EXIT_PROBLEM;
    };
    match omt_exec::agents::set_harness_session_ref(
        runtime_dir,
        &home_id,
        &agent_id,
        &exec_id,
        &session,
    ) {
        Ok(true) => 0,
        Ok(false) => {
            eprintln!("exec-hook: exec {exec_id} 不存在（可能已被清理）");
            EXIT_PROBLEM
        }
        Err(err) => {
            eprintln!("exec-hook: {err}");
            EXIT_PROBLEM
        }
    }
}

fn exec_shim_entry(args: &[String]) -> Option<i32> {
    use omt_runtime::cli::{ExecShimParse, EXIT_USAGE};
    match omt_runtime::cli::parse_exec_shim(args) {
        ExecShimParse::NotExecShim => None,
        ExecShimParse::Usage => {
            eprintln!("usage: omt [--runtime-dir <dir>] exec-shim <homeId> <agentId> <execId>");
            Some(EXIT_USAGE)
        }
        ExecShimParse::Target(target) => {
            let daemon_bin = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join("omt-daemon")))
                .filter(|path| path.is_file());
            // F-EXEC-15：Leaser 只连接并校验 principal（admin_rpc_prepared），
            // 不携带授权——临时授权由 shim 的 lease_releaser 以确定性
            // principal `cli:<本进程 pid>` 预先建立，connect+enroll+declare
            // 的全部 daemon 往返都在租约超时的有界等待内部；授权在有界等待
            // 之外持有，成功/失败/超时都会立即撤销（P3-b）。
            let lease_runtime = target.runtime_dir.clone();
            let lease_bin = daemon_bin.clone();
            let lease: omt_exec::shim::Leaser =
                std::sync::Arc::new(move |home_path: &std::path::Path, home_id: &str| {
                    omt_exec::daemon_link::admin_rpc_prepared(
                        &lease_runtime,
                        lease_bin.as_deref(),
                        home_path,
                        home_id,
                        &format!("cli:{}", std::process::id()),
                    )
                });
            let keepalive =
                omt_exec::daemon_link::plain_connector(target.runtime_dir.clone(), daemon_bin);
            Some(omt_exec::shim::run(
                &target.runtime_dir,
                &target.home_id,
                &target.agent_id,
                &target.exec_id,
                lease,
                keepalive,
            ))
        }
    }
}
