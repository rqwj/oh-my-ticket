//! U12（KTD8 / KTD13）：主 agent 派发的父子关联与跨工作区解析 e2e。
//!
//! 真 daemon + 假 pi 全链路；master 身份经 `OMT_MASTER_EXEC` 环境标记
//! （CLI 直调与 MCP 桥走同一 LocalImpl 闸门——KTD6 校验、KTD7 授权、
//! KTD8 服务端写 parent 都在同一执行面）。覆盖：
//! - 模型传入的 `parentAgentId` 被忽略，parent 由已校验的 master 身份推导；
//! - master 恢复会话（execId 变化）前后派发的子 agent 挂同一主 agent；
//! - 跨工作区派发：homeId 经 known-homes 解析、目标 home 未打开时声明，
//!   子 agent 落在目标 home、parent 指回主 agent 的 home，
//!   `agents_list_value` 的 crossHomeChildren 嵌套索引可见；
//! - 打开配额（8）满时点名工作区与配额拒绝。

#![allow(dead_code)]

mod common;

use common::TestCtx;

fn omt_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_omt"))
}

fn run_cli(ctx: &TestCtx, args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
    let mut command = std::process::Command::new(omt_path());
    command
        .arg("--runtime-dir")
        .arg(ctx.runtime_dir_str())
        .args(args)
        .env("OMT_RUNTIME_DIR", ctx.runtime_dir_str());
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("run omt")
}

/// 假 pi（Manual binary）：1s 退出，不发多余输出。
fn install_fake_pi(ctx: &TestCtx) {
    install_fake_pi_with_body(ctx, "sleep 1\nexit 0");
}

/// 假 pi 的带 body 变体（U13：接管链路需要先归档一个会话 ID）。
fn install_fake_pi_with_body(ctx: &TestCtx, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = ctx.dir.path().join("fake-pi");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    omt_harness::harness::upsert_config(
        &ctx.runtime_dir,
        "pi",
        omt_harness::harness::HarnessUserConfig {
            enabled: true,
            binary: omt_harness::harness::BinarySource::Manual {
                path: path.display().to_string(),
            },
            extra_args: vec![],
            env: Default::default(),
        },
    )
    .unwrap();
}

/// 在指定 home（`--home` 参数形态）建 epic → story → ticket，返回 nodeId。
fn create_ticket_chain(ctx: &TestCtx, home: &str) -> String {
    let mut parent = String::new();
    for (kind, title) in [
        ("epic", "master dispatch epic"),
        ("story", "master dispatch story"),
        ("ticket", "master dispatch ticket"),
    ] {
        let mut args = vec!["--home", &home, "create", "--type", kind, "--title", title];
        if !parent.is_empty() {
            args.extend(["--parent", parent.as_str()]);
        }
        let out = run_cli(ctx, &args, &[]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        parent = value["node"]["nodeId"]
            .as_str()
            .unwrap_or_else(|| panic!("create 未返回 nodeId：{value}"))
            .to_string();
    }
    parent
}

/// 坐实一个活的 master exec 记录（interactive + master，shim 指向本测试
/// 进程）。`live=false` 写不可存活的 pid。返回 agentId。
/// master 派发授权开关（§89 F-TERM-105 起 CLI 来源同样受它约束——e2e
/// 需要）。
fn enable_terminal_master_dispatch(ctx: &TestCtx) {
    std::fs::create_dir_all(ctx.runtime_dir.join("exec")).unwrap();
    std::fs::write(
        ctx.runtime_dir.join("exec/desktop.json"),
        r#"{"terminalMasterDispatch": true}"#,
    )
    .unwrap();
    seed_rail(ctx, std::slice::from_ref(&ctx.home));
}

/// F-TERM-113：预置图标栏镜像 rail.json（master 派发闸门 fail closed——
/// 现有 master 用例必须预置，不得靠「文件缺失放行」绕过；整列表整写）。
fn seed_rail(ctx: &TestCtx, homes: &[std::path::PathBuf]) {
    omt_exec::rail::save(&ctx.runtime_dir, homes).expect("seed rail.json");
}

fn seed_master_exec(ctx: &TestCtx, home: &str, exec_id: &str, live: bool) -> String {
    enable_terminal_master_dispatch(ctx);
    let agent = omt_exec::agents::register_agent(
        &ctx.runtime_dir,
        home,
        "claude",
        omt_exec::agents::NewExec {
            exec_id: exec_id.into(),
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
    .expect("register master agent");
    let pid = if live { std::process::id() } else { 999_999 };
    let start = omt_exec::executor::process_start_identity(pid).ok();
    omt_exec::agents::update_exec(&ctx.runtime_dir, home, &agent.id, exec_id, |e| {
        e.shim_pid = Some(pid);
        e.shim_start_id = start;
    })
    .expect("record shim identity");
    omt_exec::agents::update_agent_status(
        &ctx.runtime_dir,
        home,
        &agent.id,
        omt_exec::agents::AgentRecordStatus::Running,
        omt_exec::agents::AgentAttachment::Live,
    )
    .expect("master running");
    agent.id
}

/// 等某个 home 里出现第一个 pi 子 agent 记录（dispatch 是异步 shim）。
fn wait_for_child(ctx: &TestCtx, home: &str, since_ms: &str) -> omt_exec::agents::AgentRecord {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let (agents, _) = omt_exec::agents::list_agents(&ctx.runtime_dir, home).unwrap();
        if let Some(found) = agents.iter().find(|a| {
            a.harness == "pi" && a.execs.first().map(|e| e.started_at.as_str()) > Some(since_ms)
        }) {
            return found.clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "子 agent 未在 20s 内出现"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn now_ms() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .to_string()
}

/// KTD8：master 派发时模型传入的 parentAgentId 被忽略——记录里的 parent
/// 由已校验的 master 身份推导；恢复会话（execId 变化）前后派发的两个
/// 子 agent 挂在同一个主 agent 下（parent 是 agent 级）。
#[test]
fn master_dispatch_derives_parent_server_side_across_resume() {
    let ctx = TestCtx::spawn_named("master-dispatch-parent");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi(&ctx);
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let home = served_home_id(&ctx);
    let master = seed_master_exec(&ctx, &home, "exec-md-1", true);
    let marker = format!("{home}/{master}/exec-md-1");

    // 模型试图把子 agent 挂到另一个 agent 名下——必须被忽略
    let decoy = omt_exec::agents::register_agent(
        &ctx.runtime_dir,
        &home,
        "pi",
        omt_exec::agents::NewExec {
            exec_id: "exec-decoy".into(),
            node_id: None,
            run_id: None,
            binary_path: None,
            binary_args: vec![],
            model: None,
            launched_by: None,
            parent: None,
            mode: omt_exec::agents::ExecMode::Headless,
            role: omt_exec::agents::ExecRole::Worker,
        },
    )
    .unwrap();
    let since = now_ms();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--parent",
            &decoy.id,
            "--json",
        ],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child = wait_for_child(&ctx, &home, &since);
    assert_eq!(
        child.parent,
        Some(omt_exec::agents::AgentParent {
            home_id: home.to_string(),
            agent_id: master.clone(),
        }),
        "parent 由 master 身份推导，模型传入的 parentAgentId（{}）被忽略",
        decoy.id
    );

    // 恢复会话：主 agent 追加 exec-2（同 agent、新 execId），再派发一次
    omt_exec::agents::update_agent_status(
        &ctx.runtime_dir,
        &home,
        &master,
        omt_exec::agents::AgentRecordStatus::Exited,
        omt_exec::agents::AgentAttachment::None,
    )
    .unwrap();
    omt_exec::agents::append_exec(
        &ctx.runtime_dir,
        &home,
        &master,
        "claude",
        omt_exec::agents::NewExec {
            exec_id: "exec-md-2".into(),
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
    .expect("append resumed master exec");
    let pid = std::process::id();
    let start = omt_exec::executor::process_start_identity(pid).ok();
    omt_exec::agents::update_exec(&ctx.runtime_dir, &home, &master, "exec-md-2", |e| {
        e.shim_pid = Some(pid);
        e.shim_start_id = start;
    })
    .unwrap();
    omt_exec::agents::update_agent_status(
        &ctx.runtime_dir,
        &home,
        &master,
        omt_exec::agents::AgentRecordStatus::Running,
        omt_exec::agents::AgentAttachment::Live,
    )
    .unwrap();
    let marker2 = format!("{home}/{master}/exec-md-2");
    let since2 = now_ms();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[("OMT_MASTER_EXEC", &marker2)],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child2 = wait_for_child(&ctx, &home, &since2);
    assert_eq!(
        child2.parent,
        Some(omt_exec::agents::AgentParent {
            home_id: home.to_string(),
            agent_id: master.clone(),
        }),
        "恢复会话（execId 变化）后派发的子 agent 仍挂同一主 agent"
    );
    assert_ne!(child.id, child2.id);
    daemon.kill();
}

/// KTD13 / R29：跨工作区派发——A 的 master 以 homeId 指派 B 的 ticket；
/// B 未在 daemon 打开时经 known-homes 解析并声明，子 agent 落在 B 的存储、
/// parent 指回 A 的主 agent，A 的 agents_list_value 出现嵌套索引。
#[test]
fn cross_home_master_dispatch_declares_target_and_nests() {
    let (ctx, homes) = common::TestCtx::spawn_with_homes("master-dispatch-cross", 2);
    let home_a_path = homes[0].display().to_string();
    let home_b_path = homes[1].display().to_string();
    // 初始化 B（建 ticket、登记 known-homes、拿 homeId），随后停掉它的 daemon
    let b_home_id = {
        let mut first = common::DaemonProcess::spawn(&ctx, &["--home", &home_b_path]);
        common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
            .expect("daemon B");
        install_fake_pi(&ctx);
        let _ticket_b = create_ticket_chain(&ctx, &home_b_path);
        let id = served_home_id(&ctx);
        first.kill();
        assert!(common::wait_descriptor_gone(
            &ctx.runtime_dir,
            std::time::Duration::from_secs(20)
        ));
        id
    };
    // daemon 只服务 A；master 在 A
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", &home_a_path]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon A");
    let home_a = served_home_id(&ctx);
    let ticket_a = create_ticket_chain(&ctx, &home_a_path);
    let master = seed_master_exec(&ctx, &home_a, "exec-cross-m", true);
    // F-TERM-113：跨工作区目标 B 也要在图标栏列表里（§100 第 12 项口径）
    seed_rail(&ctx, &[homes[0].clone(), homes[1].clone()]);
    let marker = format!("{home_a}/{master}/exec-cross-m");

    // 跨工作区派发到 B（homeId 形态；B 此刻未被服务）
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &b_home_id,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket_a,
            "--json",
        ],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    assert!(
        out.status.success(),
        "跨工作区派发应经 known-homes 解析并自动声明 B：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // 子 agent 落在 B 的 home 存储（声明后的 id 可能轮换——按 parent 扫描）
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut child: Option<omt_exec::agents::AgentRecord> = None;
    let mut child_home = String::new();
    while child.is_none() && std::time::Instant::now() < deadline {
        for candidate in omt_exec::layout::home_ids(&ctx.runtime_dir) {
            let Ok((agents, _)) = omt_exec::agents::list_agents(&ctx.runtime_dir, &candidate)
            else {
                continue;
            };
            if let Some(found) = agents.iter().find(|a| {
                a.parent
                    .as_ref()
                    .is_some_and(|p| p.home_id == home_a && p.agent_id == master)
            }) {
                child = Some(found.clone());
                child_home = candidate;
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let child = child.expect("B 的 home 里应出现 parent 指回 A 主 agent 的子 agent");
    assert_eq!(child.harness, "pi");
    assert_ne!(child_home, home_a, "子 agent 存在于 B 的 home，不在 A");
    // A 的 agents_list_value 嵌套索引可见（桌面端据此嵌套显示）
    let value = omt_exec::agents::agents_list_value(&ctx.runtime_dir, &home_a).unwrap();
    let children = value["crossHomeChildren"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(children.len(), 1, "{children:?}");
    assert_eq!(children[0]["homeId"], serde_json::json!(child_home));
    assert_eq!(children[0]["agent"]["id"], serde_json::json!(child.id));
    daemon.kill();
}

/// KTD13：打开配额满（8 个 home）时，跨工作区声明被拒并点名工作区。
#[test]
fn cross_home_dispatch_beyond_quota_names_the_workspace() {
    let (ctx, homes) = common::TestCtx::spawn_with_homes("master-dispatch-quota", 9);
    let home_a_path = homes[0].display().to_string();
    let overflow = homes[8].display().to_string();
    // 先初始化 overflow（一次性的独立 daemon 轮换），登记进 known-homes
    let overflow_id = {
        let mut init_daemon = common::DaemonProcess::spawn(&ctx, &["--home", &overflow]);
        common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
            .expect("daemon overflow init");
        let id = overflow_known_home_id(&ctx, &overflow);
        init_daemon.kill();
        assert!(common::wait_descriptor_gone(
            &ctx.runtime_dir,
            std::time::Duration::from_secs(20)
        ));
        id
    };
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", &home_a_path]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon A");
    install_fake_pi(&ctx);
    let home_a = served_home_id(&ctx);
    let ticket = create_ticket_chain(&ctx, &home_a_path);
    let master = seed_master_exec(&ctx, &home_a, "exec-quota-m", true);
    // F-TERM-113：配额目标工作区也在图标栏里（先过 rail 闸门，再撞配额）
    seed_rail(&ctx, &[homes[0].clone(), homes[8].clone()]);
    let marker = format!("{home_a}/{master}/exec-quota-m");

    // 声满配额：A 已占 1，再声明 home-01..home-07（declare 自动初始化空目录）
    for path in homes.iter().take(8).skip(1) {
        omt_exec::daemon_link::DaemonLink::connect(&ctx.runtime_dir, "cli", None, path, None)
            .expect("declare filler home");
    }
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &overflow_id,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    assert_eq!(out.status.code(), Some(3), "配额满应拒绝派发");
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["code"], "QUOTA_EXCEEDED", "{problem}");
    assert!(
        problem["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&overflow),
        "错误点名目标工作区：{problem}"
    );
    daemon.kill();
}

/// F-TERM-146 不误伤（4/4，§102 测试缺口补齐）：用户主动停止的 worker
/// 走 Killed(user)，不带「未认领即退出」的失败判词——classify 的停止
/// 优先级在悬空判定之前，这里用真 daemon + 真 shim 全链路锁住。
#[test]
fn worker_stopped_by_user_is_killed_not_flagged_unclaimed() {
    let ctx = TestCtx::spawn_named("f146-user-stop");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi_with_body(&ctx, "sleep 30"); // 不认领，等停止
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let home = served_home_id(&ctx);
    let since = now_ms();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child = wait_for_child(&ctx, &home, &since);
    let exec_id = child.last_exec_id.clone().expect("child exec id");
    // 等 shim 身份落档再停止（stop 需要解析持久化的执行身份）
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let agent = omt_exec::agents::get_agent(&ctx.runtime_dir, &home, &child.id)
            .unwrap()
            .expect("child agent");
        if agent.execs.last().and_then(|e| e.shim_pid).is_some() {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "shim 身份未落档");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    omt_exec::control::stop_exec(&ctx.runtime_dir, &exec_id).expect("stop_exec");
    let settled = wait_agent_settled(&ctx, &home, &child.id);
    assert_eq!(
        settled.status,
        omt_exec::agents::AgentRecordStatus::Killed,
        "用户停止必须是 Killed：{:?}",
        settled
            .execs
            .iter()
            .rev()
            .find_map(|e| e.failure_detail.clone())
    );
    assert_eq!(
        settled.execs.last().and_then(|e| e.kill_reason.as_deref()),
        Some("user")
    );
    assert!(
        settled
            .execs
            .last()
            .and_then(|e| e.failure_detail.as_deref())
            .is_none_or(|d| !d.contains("未认领")),
        "停止的 worker 不得带悬空判词：{:?}",
        settled.execs.last().and_then(|e| e.failure_detail.clone())
    );
    daemon.kill();
}

/// F-TERM-113（用户决定 2026-10-30）：工作区从桌面端图标栏列表移除后，
/// master 不得再往里派发——rail.json 镜像按路径判定，被拒时不产生新 run /
/// 新 agent。已开（served）与未开（KTD13 known-homes）两条解析路径都覆盖，
/// 加回列表后恢复。
#[test]
fn master_dispatch_rejected_when_workspace_off_the_rail() {
    let (ctx, homes) = common::TestCtx::spawn_with_homes("f113-rail-off", 2);
    let home_a_path = homes[0].display().to_string();
    let home_b_path = homes[1].display().to_string();
    // 初始化 B（建 ticket、登记 known-homes、拿 homeId），随后停掉它的 daemon
    let (b_home_id, ticket_b) = {
        let mut first = common::DaemonProcess::spawn(&ctx, &["--home", &home_b_path]);
        common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
            .expect("daemon B");
        let ticket = create_ticket_chain(&ctx, &home_b_path);
        let id = overflow_known_home_id(&ctx, &home_b_path);
        first.kill();
        assert!(common::wait_descriptor_gone(
            &ctx.runtime_dir,
            std::time::Duration::from_secs(20)
        ));
        (id, ticket)
    };
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", &home_a_path]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon A");
    install_fake_pi(&ctx);
    let home_a = served_home_id(&ctx);
    let ticket_a = create_ticket_chain(&ctx, &home_a_path);
    let master = seed_master_exec(&ctx, &home_a, "exec-rail-1", true);
    let marker = format!("{home_a}/{master}/exec-rail-1");

    // 已开 home（A 自己）被移出列表 → 拒绝（主 agent 所在的工作区同样适用）
    seed_rail(&ctx, &[homes[1].clone()]); // 图标栏只剩 B
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home_a,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket_a,
            "--json",
        ],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    assert_eq!(out.status.code(), Some(3), "主 home 不在列表必须拒绝");
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["code"], "POLICY_DENIED", "{problem}");
    assert_eq!(problem["details"]["field"], "railWorkspace", "{problem}");
    assert!(
        problem["message"]
            .as_str()
            .unwrap_or_default()
            .contains("不在桌面端列表中"),
        "文案点名工作区：{problem}"
    );
    // §102 测试缺口：拒绝发生在 home 解析阶段——不产生新 run / 新 agent
    //（shim 从未拉起；home A 里除手工 seed 的 master 外无 pi 子 agent）
    {
        let (agents, _) = omt_exec::agents::list_agents(&ctx.runtime_dir, &home_a).unwrap();
        assert!(
            agents.iter().all(|a| a.harness != "pi"),
            "被拒的派发不得产生子 agent：{:?}",
            agents.iter().map(|a| a.harness.clone()).collect::<Vec<_>>()
        );
        // §104 测试缺口：「无新 run」也要断言——拒绝发生在 home 解析阶段，
        // run 从未被创建（home A 的 run 列表为空）
        let descriptor =
            common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
                .expect("live daemon descriptor");
        let (mut client, cred) =
            common::connected_client(&descriptor.endpoint, "cli").expect("helper client");
        let listed = client
            .call(
                "run/list",
                common::authed(serde_json::json!({ "homeId": home_a }), &cred),
            )
            .expect("run/list");
        assert!(
            listed["runs"].as_array().is_none_or(|runs| runs.is_empty()),
            "被拒的派发不得创建 run：{listed}"
        );
    }

    // 未开 home（B，KTD13 解析路径）被移出列表 → 拒绝，且 daemon 没声明它
    seed_rail(&ctx, &[homes[0].clone()]); // 图标栏只剩 A
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &b_home_id,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket_b,
            "--json",
        ],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    assert_eq!(out.status.code(), Some(3), "未开 home 不在列表必须拒绝");
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["code"], "POLICY_DENIED", "{problem}");
    assert_eq!(problem["details"]["field"], "railWorkspace", "{problem}");
    // 先判后声明（§49 Q-13 同款）：被拒的请求不得在 daemon 里留下已登记的 home
    let descriptor =
        common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
            .expect("live daemon descriptor");
    let mut client = common::TestClient::connect(&descriptor.endpoint).expect("connect");
    let handshake = client
        .call(
            "handshake/request",
            serde_json::json!({
                "protocolVersion": "1.0",
                "client": { "kind": "cli", "name": "f113-rail-check" },
            }),
        )
        .expect("helper handshake");
    let canonical_b = std::fs::canonicalize(&home_b_path).expect("canonicalize B");
    let served_b = handshake["homes"]
        .as_array()
        .map(|list| {
            list.iter().any(|h| {
                h["path"]
                    .as_str()
                    .and_then(|p| std::fs::canonicalize(p).ok())
                    == Some(canonical_b.clone())
            })
        })
        .unwrap_or(false);
    assert!(!served_b, "被拒的派发不得触发声明：{}", handshake["homes"]);

    // 另一个**已开**工作区不在列表（served 分支、目标不是主 agent 自己
    // 的 home）：daemon 声明 B 后 rail 仍只含 A → 拒绝
    omt_exec::daemon_link::DaemonLink::connect(&ctx.runtime_dir, "cli", None, &homes[1], None)
        .expect("declare B as served");
    seed_rail(&ctx, &[homes[0].clone()]);
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &b_home_id,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket_b,
            "--json",
        ],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    assert_eq!(
        out.status.code(),
        Some(3),
        "已开的其他工作区不在列表同样必须拒绝"
    );
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["code"], "POLICY_DENIED", "{problem}");
    assert_eq!(problem["details"]["field"], "railWorkspace", "{problem}");

    // 加回列表后派发成功（同一主 agent、同一目标 home；子 agent 落在 B）
    seed_rail(&ctx, &[homes[0].clone(), homes[1].clone()]);
    let since = now_ms();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &b_home_id,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket_b,
            "--json",
        ],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    assert!(
        out.status.success(),
        "加回列表后派发应成功：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut landed = false;
    while std::time::Instant::now() < deadline {
        for h in omt_exec::layout::home_ids(&ctx.runtime_dir) {
            if let Ok((agents, _)) = omt_exec::agents::list_agents(&ctx.runtime_dir, &h) {
                if agents.iter().any(|a| {
                    a.harness == "pi"
                        && a.execs.first().map(|e| e.started_at.as_str()) > Some(since.as_str())
                }) {
                    landed = true;
                }
            }
        }
        if landed {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(landed, "加回列表后子 agent 应落地（B 的 home）");
    daemon.kill();
}

/// daemon 已服务 home 的 homeId（handshake homes[0]）。
fn served_home_id(ctx: &TestCtx) -> String {
    let descriptor =
        common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
            .expect("live daemon descriptor");
    let mut client = common::TestClient::connect(&descriptor.endpoint).expect("connect");
    let handshake = client
        .call(
            "handshake/request",
            serde_json::json!({
                "protocolVersion": "1.0",
                "client": { "kind": "cli", "name": "master-dispatch-spec" },
            }),
        )
        .expect("helper handshake");
    handshake["homes"][0]["homeId"]
        .as_str()
        .expect("served homeId")
        .to_string()
}

/// known-homes 目录里某路径登记的 homeId（home/list-known，cli 凭据可读）。
fn overflow_known_home_id(ctx: &TestCtx, path: &str) -> String {
    let descriptor =
        common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
            .expect("live daemon descriptor");
    let (mut client, credential) =
        common::connected_client(&descriptor.endpoint, "cli").expect("connect");
    let listed = client
        .call(
            "home/list-known",
            common::authed(serde_json::json!({}), &credential),
        )
        .expect("list known");
    let homes = listed["homes"].as_array().cloned().unwrap_or_default();
    // macOS 的 /var → /private/var：按 canonical 形态比较
    let canonical = std::fs::canonicalize(path).expect("canonicalize overflow home");
    homes
        .iter()
        .find(|entry| {
            entry["path"]
                .as_str()
                .and_then(|p| std::fs::canonicalize(p).ok())
                == Some(canonical.clone())
        })
        .and_then(|entry| entry["lastHomeId"].as_str())
        .expect("overflow home 在 known-homes 里")
        .to_string()
}

// ── U13（R22/R23/KTD18）：接管已停止的子 agent ─────────────────────────────

/// 等待某 agent 的最新 exec 进入终态（daemon 侧记录由 shim 收口落盘）。
fn wait_agent_settled(ctx: &TestCtx, home: &str, agent_id: &str) -> omt_exec::agents::AgentRecord {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let agent = omt_exec::agents::get_agent(&ctx.runtime_dir, home, agent_id)
            .unwrap()
            .unwrap_or_else(|| panic!("agent {agent_id} 不存在"));
        if matches!(
            agent.status,
            omt_exec::agents::AgentRecordStatus::Exited
                | omt_exec::agents::AgentRecordStatus::Failed
                | omt_exec::agents::AgentRecordStatus::Killed
        ) {
            return agent;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "agent {agent_id} 未在 30s 内进入终态（status={:?}）",
            agent.status
        );
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}

/// F-TERM-145：pi 模型报错但 harness exit 0（exec-37533-1 的真实形状——
/// 最后一条 assistant 消息 stopReason=error + errorMessage，随后
/// agent_settled、进程正常退出）——agent 必须收口为 Failed 且 failureDetail
/// 带模型错误，不得显示「正常退出」。
#[test]
fn pi_model_error_exit_zero_records_failed_with_detail() {
    let ctx = TestCtx::spawn_named("pi-model-error");
    let _daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi_with_body(
        &ctx,
        concat!(
            "echo '{\"type\":\"agent_end\",\"messages\":[{\"role\":\"user\",\"content\":\"go\"},{\"role\":\"assistant\",\"stopReason\":\"error\",\"errorMessage\":\"OpenAI API error (400): The model `pi/nope` does not exist or you do not have access\"}],\"willRetry\":false}'\n",
            "echo '{\"type\":\"agent_settled\",\"aborted\":false}'\n",
            "exit 0",
        ),
    );
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let home = served_home_id(&ctx);
    let since = now_ms();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child = wait_for_child(&ctx, &home, &since);
    let settled = wait_agent_settled(&ctx, &home, &child.id);
    assert_eq!(
        settled.status,
        omt_exec::agents::AgentRecordStatus::Failed,
        "模型报错 + exit 0 不得记成正常退出"
    );
    let detail = settled
        .execs
        .iter()
        .rev()
        .find_map(|e| e.failure_detail.clone())
        .unwrap_or_default();
    assert!(
        detail.contains("does not exist"),
        "failureDetail 应带模型错误：{detail}"
    );
}

/// F-TERM-146：worker 未认领任何项即退出——此前 run 悬空（仍是 running、
/// item 停在 pending）且无提示。现在 exec 收口为 Failed 并写明原因；run
/// 不动（不自动取消——重新派发可复用该 run）。
#[test]
fn worker_exit_without_claim_flags_dangling_run() {
    let ctx = TestCtx::spawn_named("f146-unclaimed");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi(&ctx); // sleep 1; exit 0——不认领
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let home = served_home_id(&ctx);
    let since = now_ms();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child = wait_for_child(&ctx, &home, &since);
    let settled = wait_agent_settled(&ctx, &home, &child.id);
    assert_eq!(
        settled.status,
        omt_exec::agents::AgentRecordStatus::Failed,
        "不认领退出必须写明原因，不得记成正常退出"
    );
    let detail = settled
        .execs
        .iter()
        .rev()
        .find_map(|e| e.failure_detail.clone())
        .unwrap_or_default();
    assert!(
        detail.contains("未认领任何项即退出"),
        "failureDetail 应写明悬空原因：{detail}"
    );
    assert!(detail.contains("重新派发"), "应指明可复用 run：{detail}");
    // run 保持原状：仍是 running、item 仍 pending（不自动取消）
    let run_id = child
        .execs
        .last()
        .and_then(|e| e.run_id.clone())
        .expect("worker exec 带 runId");
    let descriptor =
        common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
            .expect("live daemon descriptor");
    let (mut client, cred) =
        common::connected_client(&descriptor.endpoint, "cli").expect("helper client");
    let view = client
        .call(
            "run/get",
            common::authed(
                serde_json::json!({ "homeId": home, "runId": run_id }),
                &cred,
            ),
        )
        .expect("run/get");
    assert_eq!(view["run"]["status"].as_str(), Some("running"));
    assert!(
        view["items"].as_array().is_some_and(|items| items
            .iter()
            .any(|item| item["state"].as_str() == Some("pending"))),
        "item 应保持 pending：{view}"
    );
    daemon.kill();
}

/// F-TERM-146 不误伤（1/3）：run 已完成（item 被别的执行者完成、run 收口
/// completed）后 worker 才退出——保持 Exited，没有悬空可言。
#[test]
fn worker_exit_after_run_completes_stays_exited() {
    let ctx = TestCtx::spawn_named("f146-run-done");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi_with_body(&ctx, "sleep 20\nexit 0"); // 等 run 先完成
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let home = served_home_id(&ctx);
    let since = now_ms();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child = wait_for_child(&ctx, &home, &since);
    let run_id = child
        .execs
        .last()
        .and_then(|e| e.run_id.clone())
        .expect("worker exec 带 runId");
    // 以 cli 凭据认领并完成唯一 item → run 收口 completed
    let descriptor =
        common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
            .expect("live daemon descriptor");
    let (mut client, cred) =
        common::connected_client(&descriptor.endpoint, "cli").expect("helper client");
    let claim = client
        .call(
            "run/claim",
            common::authed(serde_json::json!({ "runId": run_id }), &cred),
        )
        .expect("claim");
    let node_id = claim["item"]["nodeId"]
        .as_str()
        .expect("nodeId")
        .to_string();
    let token = claim["lease"]["token"]
        .as_str()
        .expect("lease token")
        .to_string();
    client
        .call(
            "run/report",
            common::authed(
                serde_json::json!({
                    "runId": run_id, "nodeId": node_id,
                    "outcome": "done", "note": "f146 helper", "leaseToken": token,
                }),
                &cred,
            ),
        )
        .expect("report done");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let view = client
            .call(
                "run/get",
                common::authed(
                    serde_json::json!({ "homeId": home, "runId": run_id }),
                    &cred,
                ),
            )
            .expect("run/get");
        if view["run"]["status"].as_str() == Some("completed") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "run 未在 10s 内完成：{view}"
        );
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    // worker 20s 后自行退出——run 已完成，保持 Exited
    let settled = wait_agent_settled(&ctx, &home, &child.id);
    assert_eq!(
        settled.status,
        omt_exec::agents::AgentRecordStatus::Exited,
        "run 已完成时不得误判（failureDetail={:?}）",
        settled
            .execs
            .iter()
            .rev()
            .find_map(|e| e.failure_detail.clone())
    );
    daemon.kill();
}

/// F-TERM-146 不误伤（2/3）：并发执行者已把 item 全部认领（无 pending、
/// run 仍 running）——worker 退出时没有可认领的悬空项，保持 Exited。
#[test]
fn worker_exit_with_items_claimed_by_others_stays_exited() {
    let ctx = TestCtx::spawn_named("f146-claimed-other");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi_with_body(&ctx, "sleep 8\nexit 0");
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let home = served_home_id(&ctx);
    let since = now_ms();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child = wait_for_child(&ctx, &home, &since);
    let run_id = child
        .execs
        .last()
        .and_then(|e| e.run_id.clone())
        .expect("worker exec 带 runId");
    // helper 认领唯一 item 并持有租约（不 report）——run 仍 running、
    // 无 pending、executorActor 不是本 worker
    let descriptor =
        common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
            .expect("live daemon descriptor");
    let (mut client, cred) =
        common::connected_client(&descriptor.endpoint, "cli").expect("helper client");
    let claim = client
        .call(
            "run/claim",
            common::authed(serde_json::json!({ "runId": run_id }), &cred),
        )
        .expect("claim");
    assert_eq!(claim["claimed"].as_bool(), Some(true), "{claim}");
    let settled = wait_agent_settled(&ctx, &home, &child.id);
    assert_eq!(
        settled.status,
        omt_exec::agents::AgentRecordStatus::Exited,
        "item 已被并发执行者认领时不得误判（failureDetail={:?}）",
        settled
            .execs
            .iter()
            .rev()
            .find_map(|e| e.failure_detail.clone())
    );
    daemon.kill();
}

/// F-TERM-146 不误伤（3/3）：本 exec 认领过 item 后才退出——保持 Exited
/// （哪怕 item 仍 running、之后被释放回 pending）。认领经真 `omt mcp` 桥
/// 以该 exec 的 actor（`--actor exec:<execId>`）驱动——与注入给 harness 的
/// 桥同一身份路径（参考 worker_dispatched_through_mcp_stops_on_request）。
#[test]
fn worker_that_claimed_via_mcp_stays_exited() {
    use std::io::{BufRead, Write};

    let ctx = TestCtx::spawn_named("f146-claimed-self");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi_with_body(&ctx, "sleep 6\nexit 0");
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let home = served_home_id(&ctx);
    let since = now_ms();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child = wait_for_child(&ctx, &home, &since);
    let exec_id = child.last_exec_id.clone().expect("child exec id");
    let run_id = child
        .execs
        .last()
        .and_then(|e| e.run_id.clone())
        .expect("worker exec 带 runId");

    // 以该 exec 的 actor 起 MCP 桥并认领（harness 注入的桥即此身份）
    let actor = format!("exec:{exec_id}");
    let mut bridge = std::process::Command::new(omt_path())
        .args([
            "--runtime-dir",
            ctx.runtime_dir_str(),
            "--actor",
            &actor,
            "mcp",
        ])
        .env("OMT_RUNTIME_DIR", ctx.runtime_dir_str())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn omt mcp");
    let mut stdin = bridge.stdin.take().expect("mcp stdin");
    let mut stdout = std::io::BufReader::new(bridge.stdout.take().expect("mcp stdout"));
    let mut call = |id: u64, method: &str, params: serde_json::Value| -> serde_json::Value {
        let body =
            serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(stdin, "{body}").expect("write line");
        stdin.flush().expect("flush line");
        loop {
            let mut line = String::new();
            assert!(
                stdout.read_line(&mut line).expect("read line") > 0,
                "mcp stdout closed"
            );
            let value: serde_json::Value = serde_json::from_str(line.trim()).expect("json line");
            if value["id"].as_u64() == Some(id) {
                return value;
            }
        }
    };
    call(
        1,
        "initialize",
        serde_json::json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "f146-claim", "version": "0" },
        }),
    );
    let claimed = call(
        2,
        "tools/call",
        serde_json::json!({
            "name": "run__claim",
            "arguments": { "homeId": home, "runId": run_id },
        }),
    );
    assert_ne!(claimed["result"]["isError"], true, "{claimed}");
    let _ = bridge.kill();
    let _ = bridge.wait();

    // worker 随后退出：item 的 executorActor 以 /exec:<execId> 结尾——
    // 「认领过」胜过「退出时 item 已释放回 pending」，保持 Exited
    let settled = wait_agent_settled(&ctx, &home, &child.id);
    assert_eq!(
        settled.status,
        omt_exec::agents::AgentRecordStatus::Exited,
        "认领过的 worker 退出不得误判（failureDetail={:?}）",
        settled
            .execs
            .iter()
            .rev()
            .find_map(|e| e.failure_detail.clone())
    );
    daemon.kill();
}

/// U13/R22：接管守卫——运行中 / 无会话引用的 agent 不能进入会话（服务端
/// 硬校验，前端置灰只是提示面）。takeover_agent 在 start 之前拒绝，不发
/// 任何 daemon RPC。
#[test]
fn takeover_guards_reject_busy_and_sessionless_agents() {
    let ctx = TestCtx::spawn_named("takeover-guards");
    let home = "h_tk";
    let dummy = |_m: &str, _p: serde_json::Value| Ok(serde_json::json!({}));
    // 忙碌（register 后仍是 Starting）
    let busy = omt_exec::agents::register_agent(
        &ctx.runtime_dir,
        home,
        "pi",
        omt_exec::agents::NewExec {
            exec_id: "exec-tk-busy".into(),
            node_id: Some("T-1".into()),
            run_id: None,
            binary_path: None,
            binary_args: vec![],
            model: None,
            launched_by: None,
            parent: None,
            mode: omt_exec::agents::ExecMode::Headless,
            role: omt_exec::agents::ExecRole::Worker,
        },
    )
    .unwrap();
    let err = omt_exec::launch::takeover_agent(
        &dummy,
        &ctx.runtime_dir,
        std::path::Path::new("/bin/true"),
        home,
        std::path::Path::new("/tmp/ws/.omt"),
        &busy.id,
        80,
        24,
        None,
    )
    .unwrap_err();
    assert!(err.contains("正在运行"), "{err}");

    // 空闲但没有会话引用
    omt_exec::agents::update_agent_status(
        &ctx.runtime_dir,
        home,
        &busy.id,
        omt_exec::agents::AgentRecordStatus::Exited,
        omt_exec::agents::AgentAttachment::None,
    )
    .unwrap();
    let err = omt_exec::launch::takeover_agent(
        &dummy,
        &ctx.runtime_dir,
        std::path::Path::new("/bin/true"),
        home,
        std::path::Path::new("/tmp/ws/.omt"),
        &busy.id,
        80,
        24,
        None,
    )
    .unwrap_err();
    assert!(err.contains("没有可续接"), "{err}");

    // §89 F-TERM-118 T2：上一次接管待裁决——完成裁决前不能再进入会话
    omt_exec::agents::update_exec(&ctx.runtime_dir, home, &busy.id, "exec-tk-busy", |e| {
        e.pending_status_decision = true;
    })
    .unwrap();
    // 手工补会话引用（update_exec 不写 agent 级字段——直接改 JSON）
    let path = omt_exec::layout::agent_file(&ctx.runtime_dir, home, &busy.id).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["lastSessionId"] = serde_json::json!("s-guard");
    std::fs::write(&path, serde_json::to_string(&value).unwrap()).unwrap();
    let err = omt_exec::launch::takeover_agent(
        &dummy,
        &ctx.runtime_dir,
        std::path::Path::new("/bin/true"),
        home,
        std::path::Path::new("/tmp/ws/.omt"),
        &busy.id,
        80,
        24,
        None,
    )
    .unwrap_err();
    // §89 T2：takeover_agent 预检的独有文案（append_exec 锁内拒绝的措辞不同）
    assert!(err.contains("才能再次进入会话"), "{err}");
}

/// U13/R22/R23：接管全链路——headless 子 agent 归档会话后 takeover_agent
/// 追加 interactive/takeover exec（续接参数、无无人值守参数、cwd 是子
/// agent 的工作区），shim 终态落 pendingStatusDecision；裁决前以该 agent
/// 为目标的续跑被拒；清除后可续跑。
#[test]
fn takeover_appends_interactive_exec_and_marks_pending_decision() {
    let ctx = TestCtx::spawn_named("takeover-full");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi_with_body(
        &ctx,
        // headless 与交互两种模式共用：会话行只在 stdout 有管道时无害；env
        // 快照每次覆盖（两个 exec 各写一次，断言读的是接管那次）
        r#"echo '{"type":"session","id":"s-tk-1"}'; env > takeover-env.txt.tmp && mv takeover-env.txt.tmp takeover-env.txt; sleep 1; exit 0"#,
    );
    let home = served_home_id(&ctx);
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    // 派发一个 headless 子 agent（普通 CLI 派发），等它归档会话并终态
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let outcome: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let agent_id = outcome["agentId"].as_str().unwrap().to_string();
    let agent = wait_agent_settled(&ctx, &home, &agent_id);
    assert_eq!(
        agent.last_session_id.as_deref(),
        Some("s-tk-1"),
        "{agent:?}"
    );

    // 接管：interactive/takeover 追加（Desktop origin 不发 daemon RPC）
    let dummy = |_m: &str, _p: serde_json::Value| Ok(serde_json::json!({}));
    let omt_bin = omt_path();
    let tk = omt_exec::launch::takeover_agent(
        &dummy,
        &ctx.runtime_dir,
        &omt_bin,
        &home,
        std::path::Path::new(ctx.home_str()),
        &agent_id,
        80,
        24,
        None,
    )
    .expect("takeover 应成功");
    assert_eq!(tk.agent_id, agent_id, "接管在同一 agent 上追加 exec");
    assert_ne!(tk.exec_id, agent.last_exec_id.clone().unwrap_or_default());

    // §89 F-TERM-118 T6a：接管运行期间（harness 还活着）以该 agent 为目标
    // 的续跑立即被拒——忙碌检查不靠竞态窗口
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--agent",
            &agent_id,
            "--json",
        ],
        &[],
    );
    assert_eq!(
        out.status.code(),
        Some(3),
        "接管运行期间续跑必须立刻被拒：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["details"]["field"], "agentBusy", "{problem}");
    assert!(
        problem["message"]
            .as_str()
            .unwrap_or_default()
            .contains("接管"),
        "忙碌原因说明正在接管：{problem}"
    );

    // 记录与 argv：interactive + takeover；续接参数带归档会话；无无人值守参数
    let agent = wait_agent_settled(&ctx, &home, &agent_id);
    let exec = agent
        .execs
        .iter()
        .find(|e| e.exec_id == tk.exec_id)
        .unwrap();
    assert_eq!(exec.mode, omt_exec::agents::ExecMode::Interactive);
    assert_eq!(exec.role, omt_exec::agents::ExecRole::Takeover);
    assert!(exec.pending_status_decision, "接管终态必须落待裁决标记");
    // §89 F-TERM-118 T3：交互接管的 argv 精确等于续接参数——多任何 flag
    //（无人值守 / headless / json）都在此失败（pi 的无人值守 flag 为空，
    // 所以逐词精确断言，不查具体 flag 名）
    let header_text = std::fs::read_to_string(
        std::path::Path::new(&ctx.runtime_dir)
            .join("agents")
            .join(&home)
            .join(&agent_id)
            .join(format!("{}.jsonl", tk.exec_id)),
    )
    .unwrap();
    let header: serde_json::Value =
        serde_json::from_str(header_text.lines().next().unwrap()).unwrap();
    assert_eq!(
        header["argv"],
        serde_json::json!(["--session", "s-tk-1"]),
        "交互接管 argv 只含续接参数：{header}"
    );
    // §89 F-TERM-118 T4b：takeover harness 带 OMT_EXEC_ID（嵌套闸门照拦）、
    // 不带 OMT_MASTER_EXEC（shim 变异注入 master 标记时在此失败）
    let env_dump =
        std::fs::read_to_string(std::path::Path::new(ctx.home_str()).join("takeover-env.txt"))
            .unwrap_or_default();
    assert!(
        env_dump
            .lines()
            .any(|l| l == format!("OMT_EXEC_ID={}", tk.exec_id)),
        "接管 harness 必须带**本 exec** 的嵌套标记（OMT_EXEC_ID={}）：\n{env_dump}",
        tk.exec_id
    );
    assert!(
        !env_dump.contains("OMT_MASTER_EXEC"),
        "接管 harness 不得带 master 标记：\n{env_dump}"
    );
    let jsonl = std::fs::read_to_string(
        std::path::Path::new(&ctx.runtime_dir)
            .join("agents")
            .join(&home)
            .join(&agent_id)
            .join(format!("{}.jsonl", tk.exec_id)),
    )
    .unwrap();
    assert!(jsonl.contains("\"--session\""), "pi 续接参数：{jsonl}");
    assert!(jsonl.contains("s-tk-1"), "{jsonl}");
    assert!(
        !jsonl.contains("--auto"),
        "交互接管不带无人值守参数：{jsonl}"
    );
    // cwd 是子 agent 自己的工作区（与执行器同一推导规则：尾段 .omt 才剥掉）
    let workspace_root =
        omt_exec::executor::workspace_root_of(std::path::Path::new(ctx.home_str()));
    assert!(
        jsonl.contains(&format!("\"cwd\":\"{}\"", workspace_root.display())),
        "cwd 应为子 agent 的工作区根：{jsonl}"
    );

    // 裁决前：以该 agent 为目标的续跑（CLI --agent；MCP 同一闸门）被拒
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--agent",
            &agent_id,
            "--json",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(3), "待裁决期间续跑必须被拒");
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["code"], "POLICY_DENIED", "{problem}");
    assert_eq!(problem["details"]["field"], "agentBusy", "{problem}");
    assert!(
        problem["message"]
            .as_str()
            .unwrap_or_default()
            .contains("裁决"),
        "错误说明正在等待裁决：{problem}"
    );

    // 清除待裁决标记后：续跑放行
    omt_exec::agents::clear_pending_status_decision(
        &ctx.runtime_dir,
        &home,
        &agent_id,
        &tk.exec_id,
    )
    .unwrap();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--agent",
            &agent_id,
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "清除裁决后续跑应放行：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    daemon.kill();
}

/// §91 F-TERM-122 用：最小 MCP stdio 客户端——驱动真实 `omt --actor
/// master:<id> mcp` 桥（桥是 master shim 的存活后代，它派发的子 shim 的
/// 父进程就是桥，谱系链接在派发后仍然成立——CLI 派发路径复现不了：CLI
/// 进程派发完即退出，子 shim 被 launchd 收养）。
struct MiniMcp {
    child: std::process::Child,
    stdout: std::io::BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl MiniMcp {
    fn spawn(ctx: &TestCtx, marker: &str, exec_id: &str) -> MiniMcp {
        let mut child = std::process::Command::new(omt_path())
            .arg("--runtime-dir")
            .arg(ctx.runtime_dir_str())
            .arg("--actor")
            .arg(format!("master:{exec_id}"))
            .arg("mcp")
            .env("OMT_RUNTIME_DIR", ctx.runtime_dir_str())
            .env("OMT_MASTER_EXEC", marker)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn omt mcp");
        let stdout = std::io::BufReader::new(child.stdout.take().expect("stdout"));
        MiniMcp {
            child,
            stdout,
            next_id: 0,
        }
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        use std::io::{BufRead as _, Write as _};
        self.next_id += 1;
        let body = serde_json::json!({
            "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params
        });
        let stdin = self.child.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{body}").expect("write");
        stdin.flush().expect("flush");
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).expect("read");
            assert!(n > 0, "mcp stdout closed");
            let value: serde_json::Value = serde_json::from_str(line.trim()).expect("line json");
            if value["id"].as_u64() == Some(self.next_id) {
                return value;
            }
        }
    }

    fn call_tool(&mut self, name: &str, args: serde_json::Value) -> serde_json::Value {
        let reply = self.request(
            "tools/call",
            serde_json::json!({ "name": name, "arguments": args }),
        );
        let text = reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        serde_json::from_str(&text).unwrap_or(serde_json::json!({ "raw": text }))
    }
}

impl Drop for MiniMcp {
    fn drop(&mut self) {
        use std::io::Write as _;
        // 先真关 stdin（EOF）再等退出——serve 循环靠 stdin 关闭退出
        if let Some(mut stdin) = self.child.stdin.take() {
            let _ = stdin.flush();
        }
        let _ = self.child.wait();
    }
}

// ── §89 修复轮的守护用例 ──────────────────────────────────────────────────

/// §89 F-TERM-105：授权开关对 master 的 CLI 直调同样生效——关着时它的
/// Bash 里跑 `omt exec start` 也被 POLICY_DENIED 拒绝；打开后放行。
/// （修复前 master 只有 MCP 来源读 terminalMasterDispatch，CLI 走
/// allowFromCli 默认 true——开关形同虚设。）
#[test]
fn master_dispatch_via_cli_is_gated_by_terminal_master_dispatch() {
    let ctx = TestCtx::spawn_named("f105-cli-master-gate");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi(&ctx);
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let home = served_home_id(&ctx);
    let master = seed_master_exec_no_switch(&ctx, &home, "exec-f105", true);
    let marker = format!("{home}/{master}/exec-f105");

    // 开关关着：CLI + 合法 master 标记 → POLICY_DENIED terminalMasterDispatch
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    assert_eq!(out.status.code(), Some(3), "开关关闭时 CLI 直调必须被拒");
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["code"], "POLICY_DENIED", "{problem}");
    assert_eq!(
        problem["details"]["field"], "terminalMasterDispatch",
        "{problem}"
    );

    // 打开开关：同一命令放行（policy.allowFromCli 无关紧要——master 只看开关）
    enable_terminal_master_dispatch(&ctx);
    let since = now_ms();
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    assert!(
        out.status.success(),
        "开关打开后 CLI 直调放行：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _child = wait_for_child(&ctx, &home, &since);
    daemon.kill();
}

/// seed_master_exec 的不动 desktop.json 变体（F-TERM-105 用例要测「关着」）。
fn seed_master_exec_no_switch(ctx: &TestCtx, home: &str, exec_id: &str, live: bool) -> String {
    let agent = omt_exec::agents::register_agent(
        &ctx.runtime_dir,
        home,
        "claude",
        omt_exec::agents::NewExec {
            exec_id: exec_id.into(),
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
    .expect("register master agent");
    let pid = if live { std::process::id() } else { 999_999 };
    let start = omt_exec::executor::process_start_identity(pid).ok();
    omt_exec::agents::update_exec(&ctx.runtime_dir, home, &agent.id, exec_id, |e| {
        e.shim_pid = Some(pid);
        e.shim_start_id = start;
    })
    .expect("record shim identity");
    omt_exec::agents::update_agent_status(
        &ctx.runtime_dir,
        home,
        &agent.id,
        omt_exec::agents::AgentRecordStatus::Running,
        omt_exec::agents::AgentAttachment::Live,
    )
    .expect("master running");
    agent.id
}

/// §89 F-TERM-111(M13)：真实交互式 master shim 的注入守护——launch 全
/// 链路（真 shim + PTY + 假 claude），harness 落盘自己的 env 与 argv：
/// master 必须带 OMT_MASTER_EXEC=<homeId>/<agentId>/<execId> 且**没有**
/// OMT_EXEC_ID。（变异「shim 给 master 注 OMT_EXEC_ID」在此失败。spawn_shim
/// / 执行器两处清洗的子 agent 侧形态由 mcp_spec 的 env 快照 e2e 守护——
/// 本测试进程自身不携带任何标记，守不了清洗删除的变异。）
#[test]
fn real_master_shim_injects_master_marker_not_nested() {
    let ctx = TestCtx::spawn_named("f111-real-shim-env");
    let runtime = ctx.runtime_dir.clone();
    // 假 claude：把 env 与 argv 落进 cwd（= 工作区根）后退出
    let fake = ctx.dir.path().join("fake-claude");
    // env/argv 落盘之外，再以继承的 OMT_MASTER_EXEC 对不存在的 exec 调
    // exec/stop（§91 F-TERM-125(3)：真实 shim 后代应通过 master 闸门——
    // 结果是 NOT_FOUND 而非 POLICY_DENIED/nestedDispatch）
    std::fs::write(
        &fake,
        format!(
            // §91 F-TERM-127(1)：快照先写临时文件再 rename——轮询 is_file()
            // 后立刻读不会再撞上「文件已建但尚未写完」的空窗
            "#!/bin/sh\nenv > master-env.txt.tmp && mv master-env.txt.tmp master-env.txt\nprintf 'ARG:%s\\n' \"$@\" >> master-env.txt\n{omt} --runtime-dir {rt} exec stop exec-missing > {out} 2> {err}; echo \"$?\" > {code}\nexit 0\n",
            omt = omt_path().display(),
            rt = ctx.runtime_dir_str(),
            out = ctx.dir.path().join("gate-probe-out.txt").display(),
            err = ctx.dir.path().join("gate-probe-err.txt").display(),
            code = ctx.dir.path().join("gate-probe-code.txt").display(),
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    omt_harness::harness::upsert_config(
        &runtime,
        "claude",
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

    let home_path = ctx.home_str().to_string();
    let home = "h_f111";
    let omt_bin = omt_path();
    let dummy = |_m: &str, _p: serde_json::Value| Ok(serde_json::json!({}));
    let outcome = omt_exec::launch::start(
        &dummy,
        &omt_exec::launch::LaunchRequest {
            runtime_dir: &runtime,
            omt_bin: &omt_bin,
            home_id: home,
            home_path: std::path::Path::new(&home_path),
            target: omt_exec::executor::LaunchTarget::Workspace,
            origin: omt_exec::policy::LaunchOrigin::Desktop,
            harness: "claude",
            unattended: false,
            model: None,
            resume_session: None,
            target_agent_id: None,
            parent: None,
            max_duration: None,
            mode: omt_exec::spec::LaunchMode::Interactive { cols: 80, rows: 24 },
            role: omt_exec::agents::ExecRole::Master,
            master_dispatch: false,
        },
    )
    .expect("交互式 master 应能启动");

    // shim 异步收口——等 env 快照出现（cwd = 工作区根 = home 目录本身）
    let snapshot = std::path::Path::new(&home_path).join("master-env.txt");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !snapshot.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    let dump = std::fs::read_to_string(&snapshot).unwrap_or_default();
    let expected_marker = format!(
        "OMT_MASTER_EXEC={}/{}/{}",
        home, outcome.agent_id, outcome.exec_id
    );
    assert!(
        dump.lines().any(|l| l == expected_marker),
        "master harness 必须带 OMT_MASTER_EXEC 三段标记：\n{dump}"
    );
    assert!(
        !dump.contains("OMT_EXEC_ID="),
        "master harness 不得带嵌套标记 OMT_EXEC_ID：\n{dump}"
    );
    // §91 F-TERM-125(3)：真实 shim 后代的闸门放行——exit 3 且问题是
    // NOT_FOUND（exec 不存在的常规语义）；被误伤则是 POLICY_DENIED
    let gate_code = ctx.dir.path().join("gate-probe-code.txt");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !gate_code.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    let code = std::fs::read_to_string(&gate_code).unwrap_or_default();
    assert!(code.trim() == "3", "gate probe 应以问题退出（3）：{code}");
    let gate_err =
        std::fs::read_to_string(ctx.dir.path().join("gate-probe-err.txt")).unwrap_or_default();
    let problem: serde_json::Value = gate_err
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str(line).ok())
        .expect("gate probe 结构化 problem");
    assert_eq!(
        problem["code"], "NOT_FOUND",
        "真实 shim 后代应通过闸门：{problem}"
    );
    // 等 shim 收口，避免悬挂进程
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        let agent = omt_exec::agents::get_agent(&runtime, home, &outcome.agent_id)
            .unwrap()
            .unwrap();
        let exec = &agent.execs[0];
        if !omt_exec::control::shim_alive(exec) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// §89 F-TERM-110：master 的 exec/stop 只对**自己派出的子 agent** 放行——
/// 停别人的 exec 返回 POLICY_DENIED masterStopScope；停 parent 指向自己
/// 的子 agent 不被该闸门拦。
#[test]
fn master_stop_is_scoped_to_own_children() {
    let ctx = TestCtx::spawn_named("f110-stop-scope");
    let home = "h_f110";
    let master = seed_master_exec_no_switch(&ctx, home, "exec-f110", true);
    let marker = format!("{home}/{master}/exec-f110");
    // 无关的 exec（不属于 master）
    let _stranger = omt_exec::agents::register_agent(
        &ctx.runtime_dir,
        home,
        "pi",
        omt_exec::agents::NewExec {
            exec_id: "exec-stranger".into(),
            node_id: None,
            run_id: None,
            binary_path: None,
            binary_args: vec![],
            model: None,
            launched_by: None,
            parent: None,
            mode: omt_exec::agents::ExecMode::Headless,
            role: omt_exec::agents::ExecRole::Worker,
        },
    )
    .unwrap();
    let out = run_cli(
        &ctx,
        &["--home", home, "exec", "stop", "exec-stranger"],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    assert_eq!(out.status.code(), Some(3), "master 停别人的 exec 必须被拒");
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["code"], "POLICY_DENIED", "{problem}");
    assert_eq!(problem["details"]["field"], "masterStopScope", "{problem}");

    // 自己派出的子 agent（parent 指向 master）：闸门放行（exec 已终态，
    // exec_stop 走它自己的语义——断言不再是 masterStopScope 拒绝）
    let child = omt_exec::agents::register_agent(
        &ctx.runtime_dir,
        home,
        "pi",
        omt_exec::agents::NewExec {
            exec_id: "exec-own-kid".into(),
            node_id: None,
            run_id: None,
            binary_path: None,
            binary_args: vec![],
            model: None,
            launched_by: None,
            parent: Some(omt_exec::agents::AgentParent {
                home_id: home.to_string(),
                agent_id: master.clone(),
            }),
            mode: omt_exec::agents::ExecMode::Headless,
            role: omt_exec::agents::ExecRole::Worker,
        },
    )
    .unwrap();
    let _ = child;
    let out = run_cli(
        &ctx,
        &["--home", home, "exec", "stop", "exec-own-kid"],
        &[("OMT_MASTER_EXEC", &marker)],
    );
    let text = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        !text.contains("masterStopScope"),
        "自己的子 agent 不受范围闸门拦截：{text}"
    );
}

/// F-TERM-154：经真 `omt mcp` 派发的 worker 必须能被停止。`omt mcp` 装了
/// sigwait（全线程屏蔽 SIGTERM/SIGINT），屏蔽字跨 fork/exec 继承——shim 若不
/// 自行解除，处理函数永远收不到停止信号。CLI `exec start` 不装 sigwait，所以
/// 走 CLI 的用例覆盖不到这条路径，这里必须用真的 MCP 桥。
#[test]
fn worker_dispatched_through_mcp_stops_on_request() {
    use std::io::{BufRead, Write};

    let ctx = TestCtx::spawn_named("mcp-dispatch-stop");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi_with_body(&ctx, "exec sleep 60");
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let home = served_home_id(&ctx);
    let master = seed_master_exec(&ctx, &home, "exec-sig", true);
    let marker = format!("{home}/{master}/exec-sig");

    let mut bridge = std::process::Command::new(omt_path())
        .args([
            "--runtime-dir",
            ctx.runtime_dir_str(),
            "--actor",
            "master:exec-sig",
            "mcp",
        ])
        .env("OMT_RUNTIME_DIR", ctx.runtime_dir_str())
        .env("OMT_MASTER_EXEC", &marker)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn omt mcp");
    let mut stdin = bridge.stdin.take().expect("mcp stdin");
    let mut stdout = std::io::BufReader::new(bridge.stdout.take().expect("mcp stdout"));
    let mut call = |id: u64, method: &str, params: serde_json::Value| -> serde_json::Value {
        let body =
            serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(stdin, "{body}").expect("write line");
        stdin.flush().expect("flush line");
        loop {
            let mut line = String::new();
            assert!(
                stdout.read_line(&mut line).expect("read line") > 0,
                "mcp stdout closed"
            );
            let value: serde_json::Value = serde_json::from_str(line.trim()).expect("json line");
            if value["id"].as_u64() == Some(id) {
                return value;
            }
        }
    };
    call(
        1,
        "initialize",
        serde_json::json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "mcp-dispatch-stop", "version": "0" },
        }),
    );
    let since = now_ms();
    let started = call(
        2,
        "tools/call",
        serde_json::json!({
            "name": "exec__start",
            "arguments": { "homeId": home, "harness": "pi", "nodeId": ticket },
        }),
    );
    assert_ne!(started["result"]["isError"], true, "{started}");

    let child = wait_for_child(&ctx, &home, &since);
    let exec_id = child.last_exec_id.clone().expect("child exec id");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let shim_pid = loop {
        let agent = omt_exec::agents::get_agent(&ctx.runtime_dir, &home, &child.id)
            .unwrap()
            .expect("child agent");
        if let Some(pid) = agent.execs.last().and_then(|e| e.shim_pid) {
            if matches!(agent.status, omt_exec::agents::AgentRecordStatus::Running) {
                break pid;
            }
        }
        assert!(std::time::Instant::now() < deadline, "shim 身份未落档");
        std::thread::sleep(std::time::Duration::from_millis(100));
    };

    omt_exec::control::stop_exec(&ctx.runtime_dir, &exec_id).expect("stop_exec");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
    let settled = loop {
        let agent = omt_exec::agents::get_agent(&ctx.runtime_dir, &home, &child.id)
            .unwrap()
            .expect("child agent");
        if !matches!(agent.status, omt_exec::agents::AgentRecordStatus::Running) {
            break Some(agent);
        }
        if std::time::Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    // 失败路径也要收掉 shim，别把 sleep 60 留给后面的用例
    unsafe {
        libc::kill(shim_pid as i32, libc::SIGKILL);
    }
    let _ = bridge.kill();
    let _ = bridge.wait();
    daemon.kill();
    let settled = settled.expect("stop_exec 后 12s 内 worker 必须停止（shim 收不到 SIGTERM？）");
    assert!(
        matches!(settled.status, omt_exec::agents::AgentRecordStatus::Killed),
        "{:?}",
        settled.status
    );
    assert_eq!(
        settled.execs.last().and_then(|e| e.kill_reason.as_deref()),
        Some("user")
    );
}

/// §89 F-TERM-106：接管的「恢复会话」沿用原 role——待裁决期间拒绝恢复；
/// 裁决清除后恢复产生的新 exec 仍是 takeover（拿不到 master 派发身份）。
#[test]
fn resume_of_takeover_keeps_role_and_respects_pending_decision() {
    let ctx = TestCtx::spawn_named("f106-resume-role");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    install_fake_pi_with_body(
        &ctx,
        r#"echo '{"type":"session","id":"s-f106"}'; sleep 1; exit 0"#,
    );
    let home = served_home_id(&ctx);
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let outcome: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let agent_id = outcome["agentId"].as_str().unwrap().to_string();
    let _agent = wait_agent_settled(&ctx, &home, &agent_id);

    let dummy = |_m: &str, _p: serde_json::Value| Ok(serde_json::json!({}));
    let omt_bin = omt_path();
    let tk = omt_exec::launch::takeover_agent(
        &dummy,
        &ctx.runtime_dir,
        &omt_bin,
        &home,
        std::path::Path::new(ctx.home_str()),
        &agent_id,
        80,
        24,
        None,
    )
    .expect("takeover");
    let _ = wait_agent_settled(&ctx, &home, &agent_id);

    // 待裁决期间：恢复被拒（面板此时也不给「恢复会话」入口）
    let err = omt_exec::launch::resume_terminal(
        &dummy,
        &ctx.runtime_dir,
        &omt_bin,
        &home,
        std::path::Path::new(ctx.home_str()),
        &agent_id,
        &tk.exec_id,
        80,
        24,
        None,
    )
    .unwrap_err();
    // §93 F-TERM-130(4)：resume_terminal 预检的独有文案——append_exec 锁内
    // 拒绝的错误也含「裁决」但路径不同（删掉预检的变异会先走进 start/
    // 停旧 exec 的流程再被锁内拒绝）
    assert!(err.contains("后再恢复"), "{err}");

    // 裁决清除后：恢复成功，但新 exec 仍是 takeover——不是 master
    omt_exec::agents::clear_pending_status_decision(
        &ctx.runtime_dir,
        &home,
        &agent_id,
        &tk.exec_id,
    )
    .unwrap();
    let resumed = omt_exec::launch::resume_terminal(
        &dummy,
        &ctx.runtime_dir,
        &omt_bin,
        &home,
        std::path::Path::new(ctx.home_str()),
        &agent_id,
        &tk.exec_id,
        80,
        24,
        None,
    )
    .expect("裁决清除后恢复应成功");
    let agent = wait_agent_settled(&ctx, &home, &agent_id);
    let exec = agent
        .execs
        .iter()
        .find(|e| e.exec_id == resumed.exec_id)
        .unwrap();
    assert_eq!(exec.role, omt_exec::agents::ExecRole::Takeover);
    assert_eq!(exec.mode, omt_exec::agents::ExecMode::Interactive);
    daemon.kill();
}

/// §91 F-TERM-122：master 经桥派出的子 agent 不能冒充 master——子 agent 的
/// shim 是派发方（omt mcp 桥 / 这里的 CLI 派发进程）的子进程，其谱系的
/// 祖先链里确实有 master 的 shim，但**最近的 exec-shim 祖先**是自己的
/// 子 shim。校验按最近 exec-shim 祖先判定：假 pi（真子 shim 的 harness）
/// 内部以 master 标记发起派发必须被按嵌套拒绝（stop 走同一闸门）。
#[test]
fn subagent_shim_lineage_cannot_impersonate_master() {
    let ctx = TestCtx::spawn_named("f122-lineage");
    let mut daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    let ticket = create_ticket_chain(&ctx, ctx.home_str());
    let home = served_home_id(&ctx);
    let master = seed_master_exec(&ctx, &home, "exec-imp", true);
    let marker = format!("{home}/{master}/exec-imp");
    // 假 pi：作为真子 shim 的 harness，在会话行之后以 master 标记发起
    // 冒充派发（env -u 清掉自己的嵌套标记——这是评审实测的攻击形态）
    let fake = ctx.dir.path().join("fake-pi");
    let body = format!(
        r#"echo '{{"type":"session","id":"s-imp"}}'
env -u OMT_EXEC_ID OMT_MASTER_EXEC='{marker}' {omt} --runtime-dir {rt} --home {home} exec start --harness pi --node {ticket} --json > {out} 2> {err}; echo "exit:$?" > {code}.tmp && mv {code}.tmp {code}
sleep 1
exit 0"#,
        omt = omt_path().display(),
        rt = ctx.runtime_dir_str(),
        out = ctx.dir.path().join("rogue-out.json").display(),
        err = ctx.dir.path().join("rogue-err.json").display(),
        code = ctx.dir.path().join("rogue-code.txt").display(),
    );
    std::fs::write(&fake, format!("#!/bin/sh\n{body}\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    omt_harness::harness::upsert_config(
        &ctx.runtime_dir,
        "pi",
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

    // 经**真实 master 桥**派发该子 agent（桥保持存活——子 shim 的父进程
    // 就是桥，谱系链接在派发后仍成立；CLI 路径派发进程即退、子 shim 被
    // launchd 收养，链会断）
    let mut bridge = MiniMcp::spawn(&ctx, &marker, "exec-imp");
    let _ = bridge.request(
        "initialize",
        serde_json::json!({
            "protocolVersion": "2024-11-05", "capabilities": {},
            "clientInfo": { "name": "f122", "version": "0" }
        }),
    );
    let dispatched = bridge.call_tool(
        "exec__start",
        serde_json::json!({ "homeId": home, "harness": "pi", "nodeId": ticket }),
    );
    assert!(
        dispatched["execId"].as_str().is_some_and(|v| !v.is_empty()),
        "桥派发应成功（开关已开）：{dispatched}"
    );
    let sub_agent = dispatched["agentId"].as_str().unwrap().to_string();
    let _ = wait_agent_settled(&ctx, &home, &sub_agent);

    // 冒充结果：退出码 3 + POLICY_DENIED nestedDispatch（身份校验失败）
    let code_path = ctx.dir.path().join("rogue-code.txt");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !code_path.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let code = std::fs::read_to_string(&code_path).unwrap_or_default();
    assert!(
        code.trim() == "exit:3",
        "冒充派发必须被拒（exit 3）：{code}"
    );
    let stderr = std::fs::read_to_string(ctx.dir.path().join("rogue-err.json")).unwrap_or_default();
    // stderr 可能带生命周期日志行——取最后一个能解析成 JSON 的行
    let problem: serde_json::Value = stderr
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str(line).ok())
        .expect("结构化 problem");
    assert_eq!(problem["code"], "POLICY_DENIED", "{problem}");
    assert_eq!(problem["details"]["field"], "nestedDispatch", "{problem}");
    assert!(
        problem["message"]
            .as_str()
            .unwrap_or_default()
            .contains("另一个 exec"),
        "拒绝信息点名谱系不符：{problem}"
    );
    // 冒充失败 → 没有孙辈被派发（agents 列表里只有 master + 子 agent）
    let (agents, _) = omt_exec::agents::list_agents(&ctx.runtime_dir, &home).unwrap();
    assert_eq!(
        agents.len(),
        2,
        "冒充不得产生孙辈：{:?}",
        agents.iter().map(|a| &a.id).collect::<Vec<_>>()
    );
    daemon.kill();
}
