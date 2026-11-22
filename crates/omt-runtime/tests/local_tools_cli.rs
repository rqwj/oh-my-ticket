//! 子项目 2 A5/A9：CLI 本地动词 e2e（不经 daemon 的只读动词 + policy 拒绝路径，
//! 以及真 daemon + 假 harness 的 CLI 派发全链路）。
mod common;
use common::TestCtx;

fn omt_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_omt"))
}

fn run_cli(ctx: &TestCtx, args: &[&str]) -> std::process::Output {
    std::process::Command::new(omt_path())
        .arg("--runtime-dir")
        .arg(&ctx.runtime_dir)
        .args(args)
        .env("OMT_RUNTIME_DIR", &ctx.runtime_dir)
        .output()
        .expect("run omt")
}

/// 只允许指定的假 harness 参与探测，其他 provider 不读取或运行本机安装。
fn pin_missing_harnesses_except(ctx: &TestCtx, detected: Option<&str>) {
    for descriptor in omt_harness::harness::REGISTRY {
        if detected == Some(descriptor.id) {
            continue;
        }
        omt_harness::harness::upsert_config(
            &ctx.runtime_dir,
            descriptor.id,
            omt_harness::harness::HarnessUserConfig {
                binary: omt_harness::harness::BinarySource::Manual {
                    path: ctx.dir.path().join("missing-harness").display().to_string(),
                },
                ..Default::default()
            },
        )
        .unwrap();
    }
}

#[test]
fn harness_list_and_policy_work_without_a_daemon() {
    let ctx = TestCtx::spawn_named("local-cli-ro");
    pin_missing_harnesses_except(&ctx, None);
    let out = run_cli(&ctx, &["harness", "list", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(value["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["id"] == "pi"));

    let out = run_cli(&ctx, &["exec", "policy", "--json"]);
    assert!(out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["policy"]["allowFromMcp"], false);
    assert_eq!(value["source"], "default");
}

#[test]
fn pi_detection_finds_nvm_and_falls_back_to_user_bin() {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    let ctx = TestCtx::spawn_named("local-cli-pi-detect");
    pin_missing_harnesses_except(&ctx, Some("pi"));
    let home = ctx.dir.path();
    let versions = home.join(".nvm/versions/node");
    let install_pi = |bin: &Path, version: &str| {
        install_fake_node_pi(
            bin,
            &format!(
                "case \"$1\" in\n  --version) echo {version};;\n  --list-models) echo 'provider model context'; echo 'test example 1000';;\nesac"
            ),
        );
    };
    let expected = versions.join("v22.23.1/bin");
    install_pi(&expected, "1.3.0");
    install_pi(&versions.join("v22.9.0/bin"), "1.2.0");
    let broken = versions.join("v24.0.0/bin");
    fs::create_dir_all(&broken).unwrap();
    symlink("missing", broken.join("pi")).unwrap();
    let local_bin = home.join(".local/bin");
    install_pi(&local_bin, "1.1.0");

    let run = |args: &[&str]| {
        let out = std::process::Command::new(omt_path())
            .arg("--runtime-dir")
            .arg(&ctx.runtime_dir)
            .args(args)
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin")
            .env_remove("NVM_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let assert_pi = |bin: &Path, version: &str| {
        let list = run(&["harness", "list", "--json"]);
        let pi = list["harnesses"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["id"] == "pi")
            .unwrap();
        assert_eq!(pi["detectedPath"], bin.join("pi").to_str().unwrap());
        assert_eq!(pi["detectedVersion"], version);
        let models = run(&["harness", "models", "pi", "--json"]);
        assert_eq!(models["models"][0]["id"], "test/example");
    };
    assert_pi(&expected, "1.3.0");
    fs::remove_dir_all(versions).unwrap();
    assert_pi(&local_bin, "1.1.0");
}

#[test]
fn exec_start_denied_by_policy_exits_3_with_structured_problem() {
    let ctx = TestCtx::spawn_named("local-cli-deny");
    std::fs::create_dir_all(ctx.runtime_dir.join("exec")).unwrap();
    std::fs::write(
        ctx.runtime_dir.join("exec/policy.json"),
        r#"{"allowFromCli": false}"#,
    )
    .unwrap();
    let out = run_cli(
        &ctx,
        &["exec", "start", "--harness", "pi", "--node", "TICKET-1"],
    );
    assert_eq!(out.status.code(), Some(3));
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["code"], "POLICY_DENIED");
    assert_eq!(problem["details"]["field"], "allowFromCli");
}

#[test]
fn exec_list_on_empty_runtime_is_empty_and_status_unknown_is_not_found() {
    let ctx = TestCtx::spawn_named("local-cli-list");
    let out = run_cli(&ctx, &["exec", "list", "--all-homes", "--json"]);
    assert!(out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["execs"], serde_json::json!([]));
    let out = run_cli(&ctx, &["exec", "status", "exec-nope"]);
    assert_eq!(out.status.code(), Some(3));
}

/// Q-12：带 OMT_EXEC_ID 的进程（被派发的 harness）不能派发、不能停止。
#[test]
fn nested_dispatch_marker_denies_start_and_stop() {
    let ctx = TestCtx::spawn_named("local-cli-nested");
    for args in [
        vec!["exec", "start", "--harness", "pi", "--node", "TICKET-1"],
        vec!["exec", "stop", "exec-anything"],
    ] {
        let out = std::process::Command::new(omt_path())
            .arg("--runtime-dir")
            .arg(&ctx.runtime_dir)
            .args(&args)
            .env("OMT_RUNTIME_DIR", &ctx.runtime_dir)
            .env("OMT_EXEC_ID", "exec-parent")
            .output()
            .expect("run omt");
        assert_eq!(out.status.code(), Some(3), "{args:?}");
        let problem: serde_json::Value =
            serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
        assert_eq!(problem["code"], "POLICY_DENIED", "{args:?}");
        assert_eq!(problem["details"]["field"], "nestedDispatch", "{args:?}");
    }
    // 只读动词不受影响
    let out = std::process::Command::new(omt_path())
        .arg("--runtime-dir")
        .arg(&ctx.runtime_dir)
        .args(["exec", "policy"])
        .env("OMT_EXEC_ID", "exec-parent")
        .output()
        .unwrap();
    assert!(out.status.success());
}

// ── A9：CLI 派发全链路（真 daemon + 假 harness）─────────────────────────

fn install_fake_node_pi(bin: &std::path::Path, body: &str) {
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fs::create_dir_all(bin).unwrap();
    let pi = bin.join("pi");
    fs::write(&pi, format!("#!/usr/bin/env node\n{body}\n")).unwrap();
    fs::set_permissions(pi, fs::Permissions::from_mode(0o755)).unwrap();
    symlink("/bin/sh", bin.join("node")).unwrap();
}

/// epic → story → ticket 三连建（`omt create`），返回 ticket 的 nodeId。
fn create_ticket_chain(ctx: &TestCtx) -> String {
    let mut parent = String::new();
    for (kind, title) in [
        ("epic", "e2e epic"),
        ("story", "e2e story"),
        ("ticket", "e2e ticket"),
    ] {
        let mut args = vec!["create", "--type", kind, "--title", title];
        if !parent.is_empty() {
            args.extend(["--parent", parent.as_str()]);
        }
        let out = run_cli(ctx, &args);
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

#[test]
fn cli_exec_start_launches_tails_and_records_origin() {
    let ctx = TestCtx::spawn_named("local-cli-e2e");
    let _daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
    common::wait_for_descriptor(&ctx.runtime_dir, std::time::Duration::from_secs(20))
        .expect("daemon");
    let nvm_dir = ctx.dir.path().join("custom nvm");
    let bin = nvm_dir.join("versions/node/v22.23.1/bin");
    install_fake_node_pi(
        &bin,
        r#"echo '{"type":"session","id":"s-1"}'; sleep 1; exit 0"#,
    );
    omt_harness::harness::upsert_config(
        &ctx.runtime_dir,
        "pi",
        omt_harness::harness::HarnessUserConfig {
            enabled: true,
            ..Default::default()
        },
    )
    .unwrap();
    // 建一张 ticket（epic → story → ticket）
    let ticket = create_ticket_chain(&ctx);
    let out = std::process::Command::new(omt_path())
        .arg("--runtime-dir")
        .arg(&ctx.runtime_dir)
        .args([
            "--home",
            ctx.home_str(),
            "exec",
            "start",
            "--harness",
            "pi",
            "--node",
            &ticket,
            "--json",
        ])
        .env("NVM_DIR", nvm_dir)
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let started: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let exec_id = started["execId"].as_str().unwrap().to_string();

    // 等到 tail 报告 done（最多 30s）
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut since: Option<u64> = None;
    let mut kinds = Vec::new();
    loop {
        let mut args = vec!["exec", "tail", exec_id.as_str(), "--json"];
        let since_text;
        if let Some(s) = since {
            since_text = s.to_string();
            args.extend(["--since", since_text.as_str()]);
        }
        let page: serde_json::Value = serde_json::from_slice(&run_cli(&ctx, &args).stdout).unwrap();
        for ev in page["events"].as_array().unwrap() {
            kinds.push(ev["kind"].as_str().unwrap().to_string());
        }
        since = page["nextSeq"].as_u64().or(since);
        if page["done"] == true {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "tail 30s 内未结束：{kinds:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    assert_eq!(kinds.last().map(String::as_str), Some("exit"), "{kinds:?}");

    let status: serde_json::Value =
        serde_json::from_slice(&run_cli(&ctx, &["exec", "status", &exec_id, "--json"]).stdout)
            .unwrap();
    assert_eq!(status["exec"]["launchedBy"], "cli");
    assert_eq!(status["exec"]["harnessSessionId"], "s-1", "{status}");
    // Q-2：node 状态没有被 node/execute 改成 in_progress（假 harness 不 claim，节点保持 open）
    let shown = run_cli(&ctx, &["--home", ctx.home_str(), "show", &ticket]);
    let node: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(node["node"]["status"], "open");
}

/// KTD6：伪造 / 已死的 OMT_MASTER_EXEC 标记——按嵌套派发处理（POLICY_DENIED
/// nestedDispatch）。CLI 直调与 MCP 桥走同一 LocalImpl 闸门。
#[test]
fn forged_master_marker_denies_dispatch_as_nested() {
    let ctx = TestCtx::spawn_named("local-cli-forged-master");
    // 不落地任何 agent 记录：标记指向不存在的 exec —— 伪造形态
    let out = std::process::Command::new(omt_path())
        .arg("--runtime-dir")
        .arg(&ctx.runtime_dir)
        .args(["exec", "start", "--harness", "pi", "--node", "TICKET-1"])
        .env("OMT_RUNTIME_DIR", &ctx.runtime_dir)
        .env("OMT_MASTER_EXEC", "h_ghost/agent-none/exec-none")
        .output()
        .expect("run omt");
    assert_eq!(out.status.code(), Some(3));
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["code"], "POLICY_DENIED");
    assert_eq!(problem["details"]["field"], "nestedDispatch");
    assert!(
        problem["message"]
            .as_str()
            .unwrap_or_default()
            .contains("master"),
        "拒绝信息应说明 master 校验失败：{problem}"
    );

    // 已死形态：记录存在（headless+worker），shim 从未存活——同样按嵌套处理
    let agent = omt_exec::agents::register_agent(
        &ctx.runtime_dir,
        "h_cli",
        "pi",
        omt_exec::agents::NewExec {
            exec_id: "exec-cli-dead".into(),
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
    let out = std::process::Command::new(omt_path())
        .arg("--runtime-dir")
        .arg(&ctx.runtime_dir)
        .args(["exec", "start", "--harness", "pi", "--node", "TICKET-1"])
        .env("OMT_RUNTIME_DIR", &ctx.runtime_dir)
        .env(
            "OMT_MASTER_EXEC",
            format!("h_cli/{}/exec-cli-dead", agent.id),
        )
        .output()
        .expect("run omt");
    assert_eq!(out.status.code(), Some(3));
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["details"]["field"], "nestedDispatch");
    // 只读动词不受影响（master 提示对只读无意义，但不得误伤）
    let out = std::process::Command::new(omt_path())
        .arg("--runtime-dir")
        .arg(&ctx.runtime_dir)
        .args(["exec", "policy"])
        .env("OMT_MASTER_EXEC", "h_ghost/agent-none/exec-none")
        .output()
        .unwrap();
    assert!(out.status.success());
}

/// §89 F-TERM-111（M8）：伪造 master 标记对 exec/stop 同样按嵌套处理——
/// LocalImpl 的逐次校验覆盖 start 与 stop 两个动词（变异「stop 跳过 master
/// 校验」在此失败）。
#[test]
fn forged_master_marker_denies_stop_too() {
    let ctx = TestCtx::spawn_named("local-cli-forged-master-stop");
    let out = std::process::Command::new(omt_path())
        .arg("--runtime-dir")
        .arg(&ctx.runtime_dir)
        .args(["exec", "stop", "exec-anything"])
        .env("OMT_RUNTIME_DIR", &ctx.runtime_dir)
        .env("OMT_MASTER_EXEC", "h_ghost/agent-none/exec-none")
        .output()
        .expect("run omt");
    assert_eq!(out.status.code(), Some(3));
    let problem: serde_json::Value = serde_json::from_slice(out.stderr.trim_ascii_end()).unwrap();
    assert_eq!(problem["code"], "POLICY_DENIED");
    assert_eq!(problem["details"]["field"], "nestedDispatch");
}
