//! omt exec-shim 端到端（设计 §6「shim 生命周期」）：真二进制、假 harness。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn omt() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_omt"))
}

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Rig {
    _tmp: tempfile::TempDir,
    runtime: PathBuf,
    home_id: String,
    agent_id: String,
    /// U14：shim 进程要携带的宿主形态环境变量（F-TERM-139/183 e2e 用）
    extra_env: Vec<(String, String)>,
    /// U14：shim 目标 exec id（pi rig 恒 exec-e2e，claude rig 用 exec-cl）
    exec_id: String,
}

fn rig(harness_body: &str) -> Rig {
    rig_at(tempfile::tempdir().unwrap(), "h_test", harness_body)
}

/// `tmp` 下固定布局：`run/`（runtime）、`ws/.omt`（home）、`global/`（OMT_HOME）。
fn rig_at(tmp: tempfile::TempDir, home_id: &str, harness_body: &str) -> Rig {
    let runtime = tmp.path().join("run");
    let home_path = tmp.path().join("ws").join(".omt");
    std::fs::create_dir_all(&home_path).unwrap();
    std::fs::create_dir_all(tmp.path().join("global")).unwrap();
    let fake = write_script(tmp.path(), "fake-pi", harness_body);
    omt_harness::harness::upsert_config(
        &runtime,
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
    let agent = omt_exec::agents::register_agent(
        &runtime,
        home_id,
        "pi",
        omt_exec::agents::NewExec {
            exec_id: "exec-e2e".into(),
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
    let spec = omt_exec::spec::LaunchSpec {
        schema_version: omt_exec::spec::SPEC_SCHEMA_VERSION,
        home_id: home_id.into(),
        home_path,
        agent_id: agent.id.clone(),
        exec_id: "exec-e2e".into(),
        harness: "pi".into(),
        node_id: None,
        run_id: None,
        unattended: true,
        model: None,
        resume_session: None,
        prompt: "go".into(),
        max_duration_secs: Some(60),
        omt_path: omt(),
        mode: omt_exec::spec::LaunchMode::Headless,
        role: omt_exec::agents::ExecRole::Worker,
    };
    let dir = omt_exec::layout::agent_dir(&runtime, home_id, &agent.id).unwrap();
    spec.write(&omt_exec::layout::exec_file(
        &dir,
        "exec-e2e",
        omt_exec::layout::ExecFile::Spec,
    ))
    .unwrap();
    Rig {
        _tmp: tmp,
        runtime,
        home_id: home_id.to_string(),
        agent_id: agent.id,
        extra_env: Vec::new(),
        exec_id: "exec-e2e".into(),
    }
}

/// shim 子进程的 OMT_HOME 指向临时目录：它若需要拉起 daemon，daemon 打开的
/// 全局 home 是临时的，不碰开发者真实的 ~/.omt。
fn shim(rig: &Rig) -> Command {
    let exec_id = rig.exec_id.clone();
    shim_exec(rig, &exec_id)
}

/// U14：claude rig 用不同的 exec id——按参数传。
fn shim_exec(rig: &Rig, exec_id: &str) -> Command {
    let mut cmd = Command::new(omt());
    cmd.args([
        "--runtime-dir",
        rig.runtime.to_str().unwrap(),
        "exec-shim",
        &rig.home_id,
        &rig.agent_id,
        exec_id,
    ])
    .env("OMT_HOME", rig._tmp.path().join("global"));
    for (key, value) in &rig.extra_env {
        cmd.env(key, value);
    }
    cmd
}

fn agent(rig: &Rig) -> omt_exec::agents::AgentRecord {
    omt_exec::agents::get_agent(&rig.runtime, &rig.home_id, &rig.agent_id)
        .unwrap()
        .unwrap()
}

#[test]
fn shim_binary_runs_exec_to_exit() {
    let rig = rig("echo hello\nexit 0");
    let status = shim(&rig).status().unwrap();
    assert!(status.success(), "{status:?}");
    let a = agent(&rig);
    assert_eq!(a.status, omt_exec::agents::AgentRecordStatus::Exited);
    assert_eq!(a.execs[0].exit_code, Some(0));
}

#[test]
fn sigterm_to_shim_kills_harness_as_user_stop() {
    let rig = rig("trap '' TERM\necho READY\nsleep 30");
    let mut child = shim(&rig).spawn().unwrap();
    // 等 harness 起来（exec.pid 落盘）
    let deadline = Instant::now() + Duration::from_secs(30);
    while agent(&rig).execs[0].pid.is_none() {
        assert!(Instant::now() < deadline, "harness 未在 30s 内拉起");
        std::thread::sleep(Duration::from_millis(100));
    }
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let started = Instant::now();
    let status = child.wait().unwrap();
    assert!(status.success());
    // harness 忽略 TERM → 宽限后 KILL 升级（KILL_GRACE = 3s）
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    let a = agent(&rig);
    assert_eq!(a.status, omt_exec::agents::AgentRecordStatus::Killed);
    assert_eq!(a.execs[0].kill_reason.as_deref(), Some("user"));
}

/// review F5 / R2-2 / R2-3：desktop 关闭后，home 只靠 shim 保活。daemon 的静默
/// 阈值调到 1.5s（保活间隔由此推导为 500ms，不设环境变量——顺带验证推导）；
/// harness 睡 4s 后用 CLI 访问 home（代替 MCP 的认领 / 汇报）。spec 用 daemon
/// 为该 home 分配的真实 homeId（否则保活请求在到达 home 前就被拒）。有保活
/// 时成功；用环境变量把间隔调大（相当于没有保活）时，home 被关闭，访问失败——
/// 反例证明这个测试确实测到了保活。
#[test]
fn shim_keeps_workspace_home_open_while_harness_runs() {
    fn run_case(keepalive_override_ms: Option<&str>) -> Option<i32> {
        let omt_bin = omt();
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run");
        let home = tmp.path().join("ws").join(".omt");
        let global = tmp.path().join("global");
        for dir in [&runtime, &home, &global] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(runtime.join("daemon.json"), r#"{"idleQuietMs": 1500}"#).unwrap();
        let started = Command::new(&omt_bin)
            .args([
                "--runtime-dir",
                runtime.to_str().unwrap(),
                "--home",
                home.to_str().unwrap(),
                "daemon-start",
            ])
            .env("OMT_HOME", &global)
            .status()
            .unwrap();
        assert!(
            started.success(),
            "daemon-start（模拟 desktop 打开的 home）"
        );
        let home_id =
            omt_exec::daemon_link::DaemonLink::connect(&runtime, "cli", None, &home, None)
                .unwrap()
                .home_id_for(&home)
                .unwrap();
        let body = format!(
            "sleep 4\n\"{}\" --runtime-dir \"$OMT_RUNTIME_DIR\" --home \"$PWD/.omt\" run-list >/dev/null 2>&1\nexit $?",
            omt_bin.display()
        );
        let rig = rig_at(tmp, &home_id, &body);
        let mut cmd = shim(&rig);
        if let Some(ms) = keepalive_override_ms {
            cmd.env("OMT_SHIM_KEEPALIVE_MS", ms);
        }
        assert!(cmd.status().unwrap().success());
        let code = agent(&rig).execs[0].exit_code;
        let _ = Command::new(&omt_bin)
            .args([
                "--runtime-dir",
                rig.runtime.to_str().unwrap(),
                "daemon-stop",
            ])
            .status();
        code
    }
    assert_eq!(
        run_case(None),
        Some(0),
        "有保活（间隔由 idleQuietMs 推导）：home 在 harness 运行期间保持打开"
    );
    assert_ne!(
        run_case(Some("600000")),
        Some(0),
        "无保活：home 静默关闭后访问失败（反例）"
    );
}

// ── U14：claude headless 子 agent ─────────────────────────────────────────

/// claude 形态的 rig：假 claude 脚本 + `claude` harness 配置 + spec（无 run）。
fn claude_rig(body: &str) -> Rig {
    claude_rig_at(tempfile::tempdir().unwrap(), body, None, None)
}

fn claude_rig_at(
    tmp: tempfile::TempDir,
    body: &str,
    run_id: Option<String>,
    extra_env: Option<Vec<(String, String)>>,
) -> Rig {
    let runtime = tmp.path().join("run");
    let home_path = tmp.path().join("ws").join(".omt");
    std::fs::create_dir_all(&home_path).unwrap();
    std::fs::create_dir_all(tmp.path().join("global")).unwrap();
    let fake = write_script(tmp.path(), "fake-claude", body);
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
    let agent = omt_exec::agents::register_agent(
        &runtime,
        "h_cl",
        "claude",
        omt_exec::agents::NewExec {
            exec_id: "exec-cl".into(),
            node_id: None,
            run_id: run_id.clone(),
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
    let spec = omt_exec::spec::LaunchSpec {
        schema_version: omt_exec::spec::SPEC_SCHEMA_VERSION,
        home_id: "h_cl".into(),
        home_path,
        agent_id: agent.id.clone(),
        exec_id: "exec-cl".into(),
        harness: "claude".into(),
        node_id: None,
        run_id,
        unattended: true,
        model: None,
        resume_session: None,
        prompt: "go".into(),
        max_duration_secs: Some(60),
        omt_path: omt(),
        mode: omt_exec::spec::LaunchMode::Headless,
        role: omt_exec::agents::ExecRole::Worker,
    };
    let dir = omt_exec::layout::agent_dir(&runtime, "h_cl", &agent.id).unwrap();
    spec.write(&omt_exec::layout::exec_file(
        &dir,
        "exec-cl",
        omt_exec::layout::ExecFile::Spec,
    ))
    .unwrap();
    Rig {
        _tmp: tmp,
        runtime,
        home_id: "h_cl".to_string(),
        agent_id: agent.id,
        // 宿主会话类环境变量由调用方注入 shim 进程（F-TERM-139/183 形态）
        extra_env: extra_env.unwrap_or_default(),
        exec_id: "exec-cl".into(),
    }
}

/// U14：claude headless 的 argv 契约——带 `-p` 与 stream-json 参数、无人
/// 值守权限参数，**不带** `--session-id`（headless 不预分配）；事件流
/// （init 的 session_id / assistant 文本 / tool_use / tool_result / result
/// usage）映射为统一事件并归档 session id 与 usage。
#[test]
fn claude_headless_argv_and_transcript_events() {
    let body = r#"
echo '{"type":"system","subtype":"init","session_id":"sess-cl-1","cwd":"/ws","tools":[]}'
echo '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"CLAUDE-E2E"}]},"session_id":"sess-cl-1"}'
echo '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"echo PROBE"}}]},"session_id":"sess-cl-1"}'
echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"PROBE\n","is_error":false}]},"session_id":"sess-cl-1"}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"sess-cl-1","usage":{"input_tokens":100,"output_tokens":50}}'
exit 0
"#;
    let rig = claude_rig(body);
    let status = shim(&rig).status().unwrap();
    assert!(status.success(), "{status:?}");
    let a = agent(&rig);
    assert_eq!(
        a.status,
        omt_exec::agents::AgentRecordStatus::Exited,
        "正常收官不是失败"
    );
    assert_eq!(a.execs[0].exit_code, Some(0));
    // argv：-p + stream-json + 无人值守权限参数；无 --session-id / --resume
    let dir = omt_exec::layout::agent_dir(&rig.runtime, &rig.home_id, &rig.agent_id).unwrap();
    let jsonl = std::fs::read_to_string(omt_exec::layout::exec_file(
        &dir,
        "exec-cl",
        omt_exec::layout::ExecFile::Jsonl,
    ))
    .unwrap();
    let header: serde_json::Value = serde_json::from_str(jsonl.lines().next().unwrap()).unwrap();
    let argv = header["argv"].as_array().unwrap();
    assert!(
        argv.contains(&serde_json::json!("-p")),
        "argv 应带 -p：{argv:?}"
    );
    assert!(
        argv.contains(&serde_json::json!("--output-format"))
            && argv.contains(&serde_json::json!("stream-json")),
        "argv 应带 stream-json：{argv:?}"
    );
    assert!(
        argv.contains(&serde_json::json!("--dangerously-skip-permissions")),
        "无人值守权限参数：{argv:?}"
    );
    assert!(
        !argv.contains(&serde_json::json!("--session-id")),
        "headless 不预分配会话：{argv:?}"
    );
    assert!(!argv.contains(&serde_json::json!("--resume")), "{argv:?}");
    // U14：MCP 注入参数进 headless argv（--mcp-config / --settings）
    assert!(
        argv.contains(&serde_json::json!("--mcp-config"))
            && argv.contains(&serde_json::json!("--settings")),
        "headless argv 应带 claude 的 MCP 注入参数：{argv:?}"
    );
    // F-TERM-196(1)：binaryArgs 是实际 argv（含 MCP 注入参数）——注册快照
    // 不含 spawn_args，spawn 后必须覆写
    let recorded_args = &a.execs[0].binary_args;
    assert!(
        recorded_args.iter().any(|x| x == "--mcp-config"),
        "binary_args 应含 --mcp-config：{recorded_args:?}"
    );
    assert!(
        recorded_args.iter().any(|x| x == "--settings"),
        "binary_args 应含 --settings：{recorded_args:?}"
    );
    // 事件：session id 归档、统一事件在 jsonl、usage 累计归档
    assert_eq!(
        a.execs[0].harness_session_id.as_deref(),
        Some("sess-cl-1"),
        "init 的 session_id 应归档"
    );
    assert!(jsonl.contains("CLAUDE-E2E"), "assistant 文本进事件流");
    assert!(
        jsonl.contains("\"kind\":\"tool_call\"") && jsonl.contains("Bash"),
        "tool_use 映射 tool_call：{jsonl}"
    );
    assert!(jsonl.contains("PROBE"), "tool_result 进事件流");
    assert_eq!(
        a.execs[0].usage_tokens,
        Some(150),
        "usage=input+output 累计"
    );
}

/// F-TERM-204：claude 的 thinking 块映射 assistant_thinking（实时流，与
/// pi 的 thinking_end、opencode 的 reasoning 对齐）；system/init 是已知
/// 噪声——不再以 raw 进 jsonl。session_id 旁路提取不受影响。
#[test]
fn claude_thinking_and_init_not_raw_in_live_jsonl() {
    let body = r#"
echo '{"type":"system","subtype":"init","session_id":"s204","cwd":"/ws","tools":[]}'
echo '{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"THINK-204"}]},"session_id":"s204"}'
echo '{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"sig-204"}]},"session_id":"s204"}'
echo '{"type":"system","subtype":"api_retry","session_id":"s204"}'
echo '{"type":"system","subtype":"hook_started","session_id":"s204"}'
echo '{"type":"system","subtype":"hook_response","exit_code":0,"session_id":"s204"}'
echo '{"type":"system","subtype":"hook_response","exit_code":2,"session_id":"s204"}'
echo '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1793535000}}'
echo '{"type":"rate_limit_event","rate_limit_info":{"status":"blocked"}}'
echo '{"type":"user","message":{"role":"user","content":[{"type":"text","text":"child-echo"}]},"parent_tool_use_id":"toolu-x","session_id":"s204"}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"s204","usage":{"input_tokens":1,"output_tokens":1}}'
exit 0
"#;
    let rig = claude_rig(body);
    let status = shim(&rig).status().unwrap();
    assert!(status.success(), "{status:?}");
    let a = agent(&rig);
    assert_eq!(
        a.execs[0].harness_session_id.as_deref(),
        Some("s204"),
        "init 的 session_id 旁路提取不受噪声跳过影响"
    );
    let dir = omt_exec::layout::agent_dir(&rig.runtime, &rig.home_id, &rig.agent_id).unwrap();
    let jsonl = std::fs::read_to_string(omt_exec::layout::exec_file(
        &dir,
        "exec-cl",
        omt_exec::layout::ExecFile::Jsonl,
    ))
    .unwrap();
    // 逐行解析成事件再断言——raw 事件的 text 是转义后的 JSON 行，子串
    // 匹配会被转义绕过（变异验证时实测漏过一次）
    let events: Vec<serde_json::Value> = jsonl
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "assistant_thinking" && e["text"] == "THINK-204"),
        "thinking 块应输出 assistant_thinking：{jsonl}"
    );
    let raw_texts: Vec<&str> = events
        .iter()
        .filter(|e| e["kind"] == "raw")
        .filter_map(|e| e["text"].as_str())
        .collect();
    assert!(
        raw_texts.iter().all(|t| {
            !t.contains("\"subtype\":\"init\"")
                && !t.contains("sig-204")
                && !t.contains("hook_started")
                && !t.contains("\"exit_code\":0")
                && !t.contains("\"status\":\"allowed\"")
                && !t.contains("child-echo")
        }),
        "已知噪声（init/空 thinking/成功 hook/allowed 限流/子 agent 文本回显）不得以 raw 进 jsonl：{raw_texts:?}"
    );
    assert!(
        raw_texts.iter().any(|t| t.contains("\"exit_code\":2")),
        "失败的 hook_response 必须保留 raw：{raw_texts:?}"
    );
    assert!(
        raw_texts
            .iter()
            .any(|t| t.contains("\"status\":\"blocked\"")),
        "非 allowed 的 rate_limit_event 必须保留 raw：{raw_texts:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| e["kind"] == "assistant_thinking" && e["text"] == ""),
        "空 thinking 不得产出空事件：{events:?}"
    );
    assert!(
        raw_texts.iter().any(|t| t.contains("api_retry")),
        "api_retry 等其他 system 子类型必须保留 raw：{raw_texts:?}"
    );
}

/// F-TERM-200：is_error 结论**不限于 exit 0**——假 claude 输出失败结论后
/// `exit 1`：无 run 时不得落成 `Exited(1)` 空白详情（真实错误丢失）。
#[test]
fn claude_result_is_error_exit_one_no_run_records_real_error() {
    let body = r#"
echo '{"type":"system","subtype":"init","session_id":"s","cwd":"/ws","tools":[]}'
echo '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"API Error (500): overloaded","session_id":"s"}'
exit 1
"#;
    let rig = claude_rig(body);
    // shim 自身正常收口（exit 0）——harness 的 exit 1 已被流里的失败结论
    // 升格，落档见下
    let status = shim(&rig).status().unwrap();
    assert!(status.success(), "{status:?}");
    let a = agent(&rig);
    assert_eq!(
        a.status,
        omt_exec::agents::AgentRecordStatus::Failed,
        "exit 1 + is_error 也要判 failed（真实原因不得丢）"
    );
    let detail = a.execs[0].failure_detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("overloaded"),
        "failureDetail 应是真实错误而非空/退出码：{detail}"
    );
}

/// F-TERM-200 / §133 F-TERM-207(1)（有 run 形态）：run 仍有 pending item
/// 时假 claude **真实输出** is_error 的 result 行后 `exit 1`——失败结论必须
/// 优先于「未认领」判定，failureDetail 是真实错误且不含「未认领」。
/// 经完整 dispatch 链（真 daemon + 真 CLI）。变异：classify 恢复 exit 0
/// 限定后此用例必须失败（详情退回「未认领」改写）。
#[test]
fn claude_result_is_error_exit_one_with_run_prefers_real_error() {
    let ctx = common_like_ctx("f207-claude-iserror");
    let mut daemon = daemon_like(&ctx, ctx.home.clone());
    wait_descriptor(&ctx.runtime_dir);
    // 不认领（不调 MCP）但输出失败结论——「未认领」与「流内失败结论」
    // 两条路径都 competing，后者必须赢
    install_fake_claude(
        &ctx,
        concat!(
            "echo '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s207\",\"cwd\":\"/ws\",\"tools\":[]}'", "\n",
            "echo '{\"type\":\"result\",\"subtype\":\"error_during_execution\",\"is_error\":true,\"result\":\"API Error (529): overloaded-207\",\"session_id\":\"s207\"}'", "\n",
            "exit 1",
        ),
    );
    let ticket = create_chain(&ctx, ctx.home.to_str().unwrap());
    let home = served_home(&ctx);
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "claude",
            "--node",
            &ticket,
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let started: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let agent_id = started["agentId"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(30);
    let settled = loop {
        let a = omt_exec::agents::get_agent(&ctx.runtime_dir, &home, &agent_id)
            .unwrap()
            .expect("agent");
        if !matches!(
            a.status,
            omt_exec::agents::AgentRecordStatus::Running
                | omt_exec::agents::AgentRecordStatus::Starting
        ) {
            break a;
        }
        assert!(Instant::now() < deadline, "claude worker 未在 30s 内终态");
        std::thread::sleep(Duration::from_millis(150));
    };
    assert_eq!(
        settled.status,
        omt_exec::agents::AgentRecordStatus::Failed,
        "is_error + exit 1 也要判 failed"
    );
    let detail = settled.execs[0]
        .failure_detail
        .as_deref()
        .unwrap_or_default();
    assert!(
        detail.contains("overloaded-207"),
        "failureDetail 必须是流里的真实错误：{detail}"
    );
    assert!(
        !detail.contains("未认领"),
        "流内失败结论优先，不得被「未认领」判定改写：{detail}"
    );
    daemon.kill();
}

/// §133 F-TERM-207(1)：上面的对照用例——exit 1 且**不输出** result 行的
/// 未认领 worker（名字如实：这是「未认领判定在 exit 1 下仍工作」的锁定，
/// 不是真实错误优先的证明）。classify 恢复 exit 0 限定不影响本用例。
#[test]
fn claude_unclaimed_worker_exit_one_marks_failed() {
    let ctx = common_like_ctx("f207-claude-unclaimed");
    let mut daemon = daemon_like(&ctx, ctx.home.clone());
    wait_descriptor(&ctx.runtime_dir);
    // 有输出（绕过起动窗分支→Exited(1)）但不认领、不输出 result——
    // 落到 flag_unclaimed_worker 的改写路径
    install_fake_claude(
        &ctx,
        concat!(
            "echo '{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"not claiming\"}]},\"session_id\":\"u\"}'", "\n",
            "exit 1",
        ),
    );
    let ticket = create_chain(&ctx, ctx.home.to_str().unwrap());
    let home = served_home(&ctx);
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "claude",
            "--node",
            &ticket,
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let started: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let agent_id = started["agentId"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(30);
    let settled = loop {
        let a = omt_exec::agents::get_agent(&ctx.runtime_dir, &home, &agent_id)
            .unwrap()
            .expect("agent");
        if !matches!(
            a.status,
            omt_exec::agents::AgentRecordStatus::Running
                | omt_exec::agents::AgentRecordStatus::Starting
        ) {
            break a;
        }
        assert!(Instant::now() < deadline, "claude worker 未在 30s 内终态");
        std::thread::sleep(Duration::from_millis(150));
    };
    assert_eq!(
        settled.status,
        omt_exec::agents::AgentRecordStatus::Failed,
        "exit 1 的未认领 worker 也要判 failed"
    );
    // 详情来自未认领判定路径（无流内失败结论可优先）
    let detail = settled.execs[0]
        .failure_detail
        .as_deref()
        .unwrap_or_default();
    assert!(
        detail.contains("未认领"),
        "此形态的详情应如实写未认领：{detail}"
    );
    daemon.kill();
}

/// U14 补充 1（F-TERM-145 路径）：result 带 `is_error: true` 时进程仍
/// exit 0——agent 必须收口 failed 且 failureDetail 带错误文本，并走
/// `sanitize_stderr_tail` 的脱敏与限长（handoff 要求；§124 指出 e2e 此前
/// 只断言 contains）。fixture 的 error_during_execution 形状为构造样本
/// （仓库无 claude 原始采样——真实 error_* 的 result 形状待手工验收核对，
/// §124 F-TERM-196(6)）。
#[test]
fn claude_result_is_error_exit_zero_records_failed() {
    let long_detail = format!(
        "API Error (400): model not found for gpt-nope --api-key=sk-secret-{} trailing",
        "x".repeat(8_000)
    );
    let escaped = long_detail.replace('\\', "\\\\").replace('"', "\\\"");
    let body = format!(
        r#"
echo '{{"type":"system","subtype":"init","session_id":"s","cwd":"/ws","tools":[]}}'
echo '{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"trying"}}]}},"session_id":"s"}}'
echo '{{"type":"result","subtype":"error_during_execution","is_error":true,"result":"{escaped}","session_id":"s","usage":{{"input_tokens":1,"output_tokens":1}}}}'
exit 0
"#
    );
    let rig = claude_rig(&body);
    let status = shim(&rig).status().unwrap();
    assert!(status.success(), "{status:?}");
    let a = agent(&rig);
    assert_eq!(
        a.status,
        omt_exec::agents::AgentRecordStatus::Failed,
        "is_error + exit 0 必须判 failed"
    );
    let detail = a.execs[0].failure_detail.as_deref().unwrap_or_default();
    assert!(detail.contains("model not found"), "detail: {detail}");
    // F-TERM-196(5)：脱敏——凭证值不落档
    assert!(
        !detail.contains("sk-secret"),
        "failureDetail 必须脱敏（--api-key 的值不得落档）：{detail}"
    );
    // 限长——远小于原文（原文 > 8000 字符）
    assert!(
        detail.chars().count() < 1_000,
        "failureDetail 必须限长（{} 字符）",
        detail.chars().count()
    );
}

/// U14 补充 2（F-TERM-146 探针对 claude 同样生效）：claude worker 未认领
/// 就退出且 run 仍有 pending item → 收口 failed 并写明原因。这里用真
/// daemon + 真 CLI 派发链（run 的创建与探针都要真 RPC）。
#[test]
fn claude_worker_exit_without_claim_flags_dangling_run() {
    // 复用 exec_master_dispatch 的完整链路（真 daemon + 真 omt CLI）
    // ——该文件的公共助手在另一个 target；此处直接内联最小链路。
    let ctx = common_like_ctx("u14-claude-unclaimed");
    let mut daemon = daemon_like(&ctx, ctx.home.clone());
    wait_descriptor(&ctx.runtime_dir);
    install_fake_claude(&ctx, "sleep 1\nexit 0"); // 不认领
    let ticket = create_chain(&ctx, ctx.home.to_str().unwrap());
    let home = served_home(&ctx);
    let out = run_cli(
        &ctx,
        &[
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "claude",
            "--node",
            &ticket,
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let started: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let agent_id = started["agentId"].as_str().unwrap().to_string();
    // 等 agent 终态
    let deadline = Instant::now() + Duration::from_secs(30);
    let settled = loop {
        let a = omt_exec::agents::get_agent(&ctx.runtime_dir, &home, &agent_id)
            .unwrap()
            .expect("agent");
        if !matches!(
            a.status,
            omt_exec::agents::AgentRecordStatus::Running
                | omt_exec::agents::AgentRecordStatus::Starting
        ) {
            break a;
        }
        assert!(Instant::now() < deadline, "claude worker 未在 30s 内终态");
        std::thread::sleep(Duration::from_millis(150));
    };
    assert_eq!(
        settled.status,
        omt_exec::agents::AgentRecordStatus::Failed,
        "claude 未认领退出必须写明原因（F-TERM-146 探针对 claude 生效）"
    );
    let detail = settled
        .execs
        .iter()
        .rev()
        .find_map(|e| e.failure_detail.clone())
        .unwrap_or_default();
    assert!(detail.contains("未认领任何项即退出"), "detail: {detail}");
    // F-TERM-196(1)：经 launch::start 派发的 headless exec，binaryArgs 记录
    // 实际 argv（含 MCP 注入参数）——注册快照不含 spawn_args，spawn 后覆写
    let recorded = settled
        .execs
        .last()
        .map(|e| e.binary_args.clone())
        .unwrap_or_default();
    assert!(
        recorded.iter().any(|x| x == "--mcp-config") && recorded.iter().any(|x| x == "--settings"),
        "binary_args 应含 --mcp-config/--settings：{recorded:?}"
    );
    daemon.kill();
}

/// U14 补充 4：claude 子 agent 继续走会话类环境剔除——剔除发生在
/// `launch::start → spawn_shim`（上游），必须走完整链（daemon + CLI 派发）
/// 验证：宿主形态的 CLAUDECODE / CLAUDE_CODE_SESSION_ID /
/// CLAUDE_PROJECT_DIR / AI_AGENT 不得下传，配置类保留。
#[test]
fn claude_headless_strips_host_session_env() {
    let ctx = common_like_ctx("u14-claude-env");
    let mut daemon = daemon_like(&ctx, ctx.home.clone());
    wait_descriptor(&ctx.runtime_dir);
    install_fake_claude(
        &ctx,
        "env > cl-env-dump.txt.tmp && mv cl-env-dump.txt.tmp cl-env-dump.txt\nexit 0",
    );
    let ticket = create_chain(&ctx, ctx.home.to_str().unwrap());
    let home = served_home(&ctx);
    let out = std::process::Command::new(omt())
        .arg("--runtime-dir")
        .arg(&ctx.runtime_dir)
        .args([
            "--home",
            &home,
            "exec",
            "start",
            "--harness",
            "claude",
            "--node",
            &ticket,
            "--json",
        ])
        .env("OMT_RUNTIME_DIR", &ctx.runtime_dir)
        .env("OMT_HOME", &ctx.global_home)
        // 宿主形态：终端里跑着 Claude Code 的桌面端启动形态
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_SESSION_ID", "host-sess")
        .env("CLAUDE_CODE_MESSAGING_TOKEN", "tok")
        .env("CLAUDE_PROJECT_DIR", "/host/proj")
        .env("AI_AGENT", "claude-code_2_agent")
        .env("CLAUDE_CODE_USE_BEDROCK", "1")
        .output()
        .expect("run omt");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dump_path = ctx.home.join("cl-env-dump.txt");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !dump_path.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let dump = std::fs::read_to_string(&dump_path).expect("harness env dump");
    for banned in [
        "CLAUDECODE=",
        "CLAUDE_CODE_SESSION_ID=",
        "CLAUDE_CODE_MESSAGING_TOKEN=",
        "CLAUDE_PROJECT_DIR=",
        "AI_AGENT=",
    ] {
        assert!(
            !dump.lines().any(|l| l.starts_with(banned)),
            "宿主会话变量 {banned} 不得下传给 claude 子 agent：\n{dump}"
        );
    }
    assert!(
        dump.lines().any(|l| l == "CLAUDE_CODE_USE_BEDROCK=1"),
        "配置类必须保留：\n{dump}"
    );
    daemon.kill();
}

// —— 上面两条用到的最小公共链路（exec_master_dispatch 的形态内联）——

fn common_like_ctx(_tag: &str) -> Ctx {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime_dir = dir.path().join("rt");
    std::fs::create_dir_all(&runtime_dir).expect("mkdir rt");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("mkdir home");
    let global_home = dir.path().join("global-home");
    std::fs::create_dir_all(&global_home).expect("mkdir global");
    Ctx {
        dir,
        runtime_dir,
        home,
        global_home,
    }
}

struct Ctx {
    dir: tempfile::TempDir,
    runtime_dir: PathBuf,
    home: PathBuf,
    #[allow(dead_code)]
    global_home: PathBuf,
}

struct DaemonChild {
    child: std::process::Child,
}

impl DaemonChild {
    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn daemon_like(ctx: &Ctx, home: PathBuf) -> DaemonChild {
    use std::process::Stdio;
    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_omt-daemon"));
    let child = Command::new(bin)
        .arg("--runtime-dir")
        .arg(&ctx.runtime_dir)
        .args(["--home", home.to_str().unwrap()])
        .env("OMT_HOME", &ctx.global_home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    DaemonChild { child }
}

fn wait_descriptor(runtime: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if omt_client::read_descriptor(runtime).is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("daemon descriptor 20s 未出现");
}

fn install_fake_claude(ctx: &Ctx, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = ctx.dir.path().join("fake-claude");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    omt_harness::harness::upsert_config(
        &ctx.runtime_dir,
        "claude",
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

fn create_chain(ctx: &Ctx, home: &str) -> String {
    let mut parent = String::new();
    for (kind, title) in [("epic", "e"), ("story", "s"), ("ticket", "t")] {
        let mut args = vec![
            "--home".to_string(),
            home.to_string(),
            "create".to_string(),
            "--type".to_string(),
            kind.to_string(),
            "--title".to_string(),
            title.to_string(),
        ];
        if !parent.is_empty() {
            args.extend(["--parent".to_string(), parent.clone()]);
        }
        let out = run_cli(ctx, &args.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        parent = value["node"]["nodeId"].as_str().unwrap().to_string();
    }
    parent
}

fn run_cli(ctx: &Ctx, args: &[&str]) -> std::process::Output {
    Command::new(omt())
        .arg("--runtime-dir")
        .arg(&ctx.runtime_dir)
        .args(args)
        .env("OMT_RUNTIME_DIR", &ctx.runtime_dir)
        .env("OMT_HOME", &ctx.global_home)
        .output()
        .expect("run omt")
}

fn served_home(ctx: &Ctx) -> String {
    let descriptor = omt_client::read_descriptor(&ctx.runtime_dir).expect("descriptor");
    let stream = std::os::unix::net::UnixStream::connect(&descriptor.endpoint).expect("connect");
    let mut client = omt_client::Client::from_stream(stream);
    let handshake = client
        .call(
            "handshake/request",
            serde_json::json!({
                "protocolVersion": "1.0",
                "client": { "kind": "cli", "name": "u14-claude-e2e" },
            }),
        )
        .expect("handshake");
    handshake["homes"][0]["homeId"]
        .as_str()
        .unwrap()
        .to_string()
}
