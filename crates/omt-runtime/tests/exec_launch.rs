//! launcher 端到端：假 daemon RPC（脚本化响应）+ 真 omt exec-shim + 假 harness。
//! 覆盖：就绪握手成功、发起方不等执行结束、shim 拉不起来时同步报错并补偿。
//! （shim 启动后在 MCP 注入阶段失败、经就绪握手 Failed 分支回报的路径，只由
//! Task 8 的 shim 单测覆盖——launcher 只有一个 omt_bin，无法在这里单独让 MCP
//! 桥缺失而 shim 存在。）

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// launcher 拉起的 shim 继承本进程环境；shim 收尾时可能拉起真 daemon（打开
/// 全局 home）。把 OMT_HOME 指向临时目录，绝不碰开发者真实的 ~/.omt；本文件
/// 只有一个测试会走到 daemon，串行锁保证环境变量不被并发修改。
static SERIAL: Mutex<()> = Mutex::new(());

fn isolated(tmp: &Path) -> std::sync::MutexGuard<'static, ()> {
    let guard = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let global = tmp.join("global-home");
    std::fs::create_dir_all(&global).unwrap();
    std::env::set_var("OMT_HOME", &global);
    guard
}

struct FakeDaemon {
    calls: Mutex<Vec<String>>,
}

impl FakeDaemon {
    fn rpc(&self, method: &str, _params: serde_json::Value) -> Result<serde_json::Value, String> {
        self.calls.lock().unwrap().push(method.to_string());
        Ok(match method {
            "node/get" => {
                serde_json::json!({"node": {"type": "ticket", "status": "todo"}, "children": [], "runs": []})
            }
            "run/create" => serde_json::json!({"run": {"runId": "RUN-1"}}),
            "run/get" => serde_json::json!({"run": {"status": "pending"}, "items": []}),
            _ => serde_json::json!({}),
        })
    }
}

fn setup(harness_body: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = tmp.path().join("run");
    let home_path = tmp.path().join("ws").join(".omt");
    std::fs::create_dir_all(&home_path).unwrap();
    let fake = write_script(tmp.path(), "fake-opencode", harness_body);
    omt_harness::harness::upsert_config(
        &runtime,
        "opencode",
        omt_harness::harness::HarnessUserConfig {
            enabled: true,
            binary: omt_harness::harness::BinarySource::Manual {
                path: fake.display().to_string(),
            },
            extra_args: vec![],
            env: Default::default(),
        },
    )
    .unwrap();
    (tmp, runtime, home_path)
}

fn request<'a>(
    runtime: &'a Path,
    home_path: &'a Path,
    omt_bin: &'a Path,
) -> omt_exec::launch::LaunchRequest<'a> {
    omt_exec::launch::LaunchRequest {
        runtime_dir: runtime,
        omt_bin,
        home_id: "h_test",
        home_path,
        target: omt_exec::executor::LaunchTarget::Node("TICKET-0001"),
        origin: omt_exec::policy::LaunchOrigin::Desktop,
        harness: "opencode",
        unattended: true,
        model: None,
        resume_session: None,
        target_agent_id: None,
        parent: None,
        max_duration: Some(Duration::from_secs(60)),
        mode: omt_exec::spec::LaunchMode::Headless,
        role: omt_exec::agents::ExecRole::Worker,
        master_dispatch: false,
    }
}

#[test]
fn launch_returns_once_harness_is_spawned_and_exec_finishes_later() {
    // harness 跑 5s：launcher 在 pid 落盘后就返回，此刻 exec 必然尚未结束。
    // 不断言耗时——macOS 首次 exec 新写入脚本可能停顿数秒（F-BENCH-22）。
    let (t, runtime, home_path) = setup("sleep 5\necho done\nexit 0");
    let _serial = isolated(t.path());
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon {
        calls: Mutex::new(vec![]),
    };
    let outcome = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &request(&runtime, &home_path, &omt),
    )
    .unwrap();
    assert_eq!(outcome.run_id.as_deref(), Some("RUN-1"));
    let at_return = omt_exec::agents::get_agent(&runtime, "h_test", &outcome.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        at_return.status,
        omt_exec::agents::AgentRecordStatus::Running,
        "launcher 不应等执行结束；harness 已 spawn 即 Running（P3-ACC-5）"
    );
    assert!(at_return.execs[0].pid.is_some(), "就绪 = harness 已 spawn");
    // F-EXEC-2：launcher 的 shim 身份落档是关键步骤——pid 与内核起始标识
    // 都必须在（缺起始身份会被 wait_ready / 存活检查当成未知或已死）。
    assert!(
        at_return.execs[0].shim_pid.is_some(),
        "shim pid 应已落档: {:?}",
        at_return.execs[0]
    );
    assert!(
        at_return.execs[0].shim_start_id.is_some(),
        "shim 起始身份应已落档: {:?}",
        at_return.execs[0]
    );
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let agent = omt_exec::agents::get_agent(&runtime, "h_test", &outcome.agent_id)
            .unwrap()
            .unwrap();
        if agent.status == omt_exec::agents::AgentRecordStatus::Exited {
            break;
        }
        assert!(Instant::now() < deadline, "exec 未在 40s 内结束：{agent:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
    // 收尾时 shim 会为释放 RUN-1 的租约，用 --home <临时 home> 拉起临时 runtime
    // 里的真 daemon（假 run 不存在 → lease_release_pending）。状态写成终态在
    // 租约释放之前，所以要等 shim 进程退出后再停 daemon，否则 daemon 会在
    // stop 之后才被拉起而泄漏（review F2）
    let shim_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let agent = omt_exec::agents::get_agent(&runtime, "h_test", &outcome.agent_id)
            .unwrap()
            .unwrap();
        if !omt_exec::control::shim_alive(&agent.execs[0]) {
            break;
        }
        assert!(Instant::now() < shim_deadline, "shim 未在 30s 内退出");
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = std::process::Command::new(&omt)
        .args(["--runtime-dir", runtime.to_str().unwrap(), "daemon-stop"])
        .status();
}

/// KTD4 / U4：Workspace 目标 + interactive 模式（内嵌终端主 agent 的启动
/// 路径）：不碰任何 run RPC、不创建 run；记录与 spec 里 mode/role 如实落盘；
/// 同一 agent 活跃期间追加 exec 被 busy 规则拒绝（AE2 后端部分）。PTY 宿主
/// 在 U5 落地——此处 shim 仍走管道路径，假 harness 照常 spawn/退出。
#[test]
fn workspace_interactive_launch_skips_runs_and_rejects_concurrent_append() {
    let (t, runtime, home_path) = setup("sleep 5\nexit 0");
    let _serial = isolated(t.path());
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon {
        calls: Mutex::new(vec![]),
    };
    let mut req = request(&runtime, &home_path, &omt);
    req.target = omt_exec::executor::LaunchTarget::Workspace;
    req.mode = omt_exec::spec::LaunchMode::Interactive {
        cols: 120,
        rows: 36,
    };
    req.role = omt_exec::agents::ExecRole::Master;
    req.unattended = false;
    let outcome = omt_exec::launch::start(&|m: &str, p: serde_json::Value| fake.rpc(m, p), &req)
        .expect("Workspace 目标应可启动");

    assert_eq!(outcome.run_id, None, "Workspace 目标不创建 run");
    let calls = fake.calls.lock().unwrap();
    assert!(
        calls.is_empty(),
        "Workspace 目标不得发起任何 daemon RPC（run/node 全跳过）：{calls:?}"
    );
    drop(calls);

    let agent = omt_exec::agents::get_agent(&runtime, "h_test", &outcome.agent_id)
        .unwrap()
        .unwrap();
    let exec = &agent.execs[0];
    assert_eq!(exec.mode, omt_exec::agents::ExecMode::Interactive);
    assert_eq!(exec.role, omt_exec::agents::ExecRole::Master);
    assert_eq!(exec.run_id, None);

    // spec 落盘形态：v2 + interactive（初始尺寸）+ master
    let spec_path = runtime
        .join("agents/h_test")
        .join(&outcome.agent_id)
        .join(format!("{}.spec.json", outcome.exec_id));
    let spec_raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&spec_path).unwrap()).unwrap();
    assert_eq!(spec_raw["schemaVersion"], 2, "{spec_raw}");
    assert_eq!(spec_raw["mode"]["kind"], "interactive", "{spec_raw}");
    assert_eq!(spec_raw["mode"]["cols"], 120, "{spec_raw}");
    assert_eq!(spec_raw["mode"]["rows"], 36, "{spec_raw}");
    assert_eq!(spec_raw["role"], "master", "{spec_raw}");
    assert_eq!(spec_raw["runId"], serde_json::Value::Null, "{spec_raw}");

    // AE2 后端：同一 agent 的交互式 exec 仍活跃，任何再追加都被 busy 规则拒绝
    let mut again = request(&runtime, &home_path, &omt);
    again.target = omt_exec::executor::LaunchTarget::Workspace;
    again.mode = omt_exec::spec::LaunchMode::Interactive { cols: 80, rows: 24 };
    again.role = omt_exec::agents::ExecRole::Master;
    again.target_agent_id = Some(&outcome.agent_id);
    let err = omt_exec::launch::start(&|m: &str, p: serde_json::Value| fake.rpc(m, p), &again)
        .unwrap_err();
    assert!(
        err.contains("仍在运行") || err.contains("并发"),
        "活跃 agent 的追加 exec 必须被 busy 规则拒绝：{err}"
    );

    // 收尾：停止 → 等 shim 退出 → 停 daemon
    let _ = omt_exec::control::stop_exec(&runtime, &outcome.exec_id);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let agent = omt_exec::agents::get_agent(&runtime, "h_test", &outcome.agent_id)
            .unwrap()
            .unwrap();
        if !omt_exec::control::shim_alive(&agent.execs[0]) {
            break;
        }
        assert!(Instant::now() < deadline, "shim 未在 30s 内退出");
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = std::process::Command::new(&omt)
        .args(["--runtime-dir", runtime.to_str().unwrap(), "daemon-stop"])
        .status();
}

#[test]
fn unspawnable_shim_fails_synchronously_and_cancels_new_run() {
    let (t, runtime, home_path) = setup("exit 0");
    let _serial = isolated(t.path());
    // omt_bin 指向不存在的路径 → spawn_shim 本身失败（shim 根本没起来），
    // launcher 走补偿：agent 转 Failed + cancel 本次新建的 run
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon {
        calls: Mutex::new(vec![]),
    };
    let mut req = request(&runtime, &home_path, &omt);
    let bogus = PathBuf::from("/nonexistent/omt");
    req.omt_bin = &bogus;
    let err =
        omt_exec::launch::start(&|m: &str, p: serde_json::Value| fake.rpc(m, p), &req).unwrap_err();
    assert!(err.contains("exec-shim") || err.contains("omt"), "{err}");
    let calls = fake.calls.lock().unwrap();
    assert_eq!(
        calls.last().map(String::as_str),
        Some("run/control"),
        "应 cancel 新建 run：{calls:?}"
    );
}

/// A3（Q-6）：CLI 派发受 policy 的 maxConcurrent 约束——并发计数与登记在
/// 同一把跨进程锁内，第一个执行存活期间第二个派发被拒（POLICY_DENIED）。
#[test]
fn cli_launches_respect_max_concurrent_across_calls() {
    let (t, runtime, home_path) = setup("sleep 5\nexit 0");
    let _serial = isolated(t.path());
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    omt_exec::policy::save(
        &runtime,
        &omt_exec::policy::ExecPolicy {
            max_concurrent: 1,
            ..Default::default()
        },
    )
    .unwrap();
    let fake = FakeDaemon {
        calls: Mutex::new(vec![]),
    };
    let rpc = |m: &str, p: serde_json::Value| fake.rpc(m, p);
    let mut first = request(&runtime, &home_path, &omt);
    first.origin = omt_exec::policy::LaunchOrigin::Cli;
    let outcome = omt_exec::launch::start(&rpc, &first).expect("第一个在上限内");
    let mut second = request(&runtime, &home_path, &omt);
    second.origin = omt_exec::policy::LaunchOrigin::Cli;
    let err = omt_exec::launch::start(&rpc, &second).unwrap_err();
    assert!(err.starts_with("POLICY_DENIED:maxConcurrent"), "{err}");

    // 收尾（review F2）：停止 → 等 shim 退出 → 停掉它为释放租约拉起的 daemon
    let _ = omt_exec::control::stop_exec(&runtime, &outcome.exec_id);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let agent = omt_exec::agents::get_agent(&runtime, "h_test", &outcome.agent_id)
            .unwrap()
            .unwrap();
        if !omt_exec::control::shim_alive(&agent.execs[0]) {
            break;
        }
        assert!(Instant::now() < deadline, "shim 未在 30s 内退出");
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = std::process::Command::new(&omt)
        .args(["--runtime-dir", runtime.to_str().unwrap(), "daemon-stop"])
        .status();
}

// ── §91 F-TERM-123：launch 层守卫直测 ─────────────────────────────────────

/// §91 F-TERM-123(a)：launch::start 的 master 闸门独立于 local.rs 层成立——
/// master_dispatch=true 且开关关闭时拒绝、零 daemon RPC；单删 launch 层
/// 分支的变异在此失败。Cli 来源同样读 terminalMasterDispatch（F-TERM-105）。
#[test]
fn launch_gate_denies_master_dispatch_regardless_of_origin() {
    let (t, runtime, home_path) = setup("sleep 5\nexit 0");
    let _serial = isolated(t.path());
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon {
        calls: Mutex::new(vec![]),
    };
    // 默认无 desktop.json（开关关闭）
    let mut req = request(&runtime, &home_path, &omt);
    req.origin = omt_exec::policy::LaunchOrigin::Cli;
    req.master_dispatch = true;
    req.harness = "pi";
    let err =
        omt_exec::launch::start(&|m: &str, p: serde_json::Value| fake.rpc(m, p), &req).unwrap_err();
    assert!(err.contains("terminalMasterDispatch"), "{err}");
    {
        let calls = fake.calls.lock().unwrap();
        assert!(calls.is_empty(), "闸门拒绝先于任何 daemon RPC：{calls:?}");
    }

    // 开关开启 → 闸门放行（用白名单外的 harness 让失败落在白名单检查上，
    // 不发起真实 spawn）：错误不再指向 terminalMasterDispatch
    omt_exec::desktop_settings::save(
        &runtime,
        &omt_exec::desktop_settings::DesktopSettings {
            terminal_master_dispatch: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut req = request(&runtime, &home_path, &omt);
    req.origin = omt_exec::policy::LaunchOrigin::Cli;
    req.master_dispatch = true;
    req.harness = "harness-ghost";
    let err =
        omt_exec::launch::start(&|m: &str, p: serde_json::Value| fake.rpc(m, p), &req).unwrap_err();
    assert!(err.contains("白名单"), "{err}");
    assert!(
        !err.contains("terminalMasterDispatch"),
        "开关开启后不再被该闸门拒绝：{err}"
    );
    let calls = fake.calls.lock().unwrap();
    assert!(calls.is_empty(), "两段都零 daemon RPC：{calls:?}");
}

/// §91 F-TERM-123(c)：takeover_agent 拒绝含 master 角色 exec 的 agent——
/// 终端主 agent 用「恢复会话」，不是接管对象。
#[test]
fn takeover_rejects_master_role_agents() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = tmp.path();
    let agent = omt_exec::agents::register_agent(
        runtime,
        "h_tk_m",
        "claude",
        omt_exec::agents::NewExec {
            exec_id: "exec-masterish".into(),
            node_id: None,
            run_id: None,
            binary_path: None,
            binary_args: vec![],
            model: None,
            launched_by: None,
            parent: None,
            mode: omt_exec::agents::ExecMode::Interactive,
            role: omt_exec::agents::ExecRole::Master,
        },
    )
    .unwrap();
    omt_exec::agents::update_agent_status(
        runtime,
        "h_tk_m",
        &agent.id,
        omt_exec::agents::AgentRecordStatus::Exited,
        omt_exec::agents::AgentAttachment::None,
    )
    .unwrap();
    // 手工补会话引用（update_exec 不写 agent 级字段——直接改 JSON）
    let path = omt_exec::layout::agent_file(runtime, "h_tk_m", &agent.id).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["lastSessionId"] = serde_json::json!("s-master");
    std::fs::write(&path, serde_json::to_string(&value).unwrap()).unwrap();
    let dummy = |_m: &str, _p: serde_json::Value| Ok(serde_json::json!({}));
    let err = omt_exec::launch::takeover_agent(
        &dummy,
        runtime,
        std::path::Path::new("/bin/true"),
        "h_tk_m",
        std::path::Path::new("/tmp/ws/.omt"),
        &agent.id,
        80,
        24,
        None,
    )
    .unwrap_err();
    assert!(err.contains("主 agent"), "{err}");
}
