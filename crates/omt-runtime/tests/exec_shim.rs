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
    claude_rig_at(
        tempfile::tempdir().unwrap(),
        body,
        omt_exec::spec::LaunchMode::Headless,
        vec![],
    )
}

fn claude_rig_at(
    tmp: tempfile::TempDir,
    body: &str,
    mode: omt_exec::spec::LaunchMode,
    extra_args: Vec<String>,
) -> Rig {
    let runtime = tmp.path().join("run");
    let home_path = tmp.path().join("ws").join(".omt");
    std::fs::create_dir_all(&home_path).unwrap();
    std::fs::create_dir_all(tmp.path().join("global")).unwrap();
    let fake = write_script(tmp.path(), "fake-claude", body);
    let role = if mode.is_interactive() {
        omt_exec::agents::ExecRole::Master
    } else {
        omt_exec::agents::ExecRole::Worker
    };
    omt_harness::harness::upsert_config(
        &runtime,
        "claude",
        omt_harness::harness::HarnessUserConfig {
            enabled: true,
            binary: omt_harness::harness::BinarySource::Manual {
                path: fake.display().to_string(),
            },
            extra_args,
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
            run_id: None,
            binary_path: None,
            binary_args: vec![],
            model: None,
            launched_by: None,
            parent: None,
            mode: mode.exec_mode(),
            role,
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
        run_id: None,
        unattended: !mode.is_interactive(),
        model: None,
        resume_session: None,
        prompt: if mode.is_interactive() {
            String::new()
        } else {
            "go".into()
        },
        max_duration_secs: Some(60),
        omt_path: omt(),
        mode,
        role,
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
        extra_env: vec![],
        exec_id: "exec-cl".into(),
    }
}

#[test]
fn claude_inline_configs_reach_only_the_child_and_never_the_saved_argv() {
    use omt_exec::layout::{agent_dir, exec_file, ExecFile};
    use omt_exec::spec::LaunchMode;
    for mode in [
        LaunchMode::Headless,
        LaunchMode::Interactive { cols: 80, rows: 24 },
    ] {
        let body = r#"
case "$*" in *canary-env*canary-header*) ;; *) exit 41 ;; esac
test -f "$OMT_RUNTIME_DIR/harness/claude-mcp/exec-cl.mcp.json" || exit 42
test -f "$OMT_RUNTIME_DIR/harness/claude-mcp/exec-cl.settings.json" || exit 43
echo '{"type":"result","subtype":"success","is_error":false,"result":"done"}'
"#;
        let rig = claude_rig_at(
            tempfile::tempdir_in("/tmp").unwrap(),
            body,
            mode,
            vec![
                "--settings".into(),
                r#"{"env":{"OPAQUE":"canary-env"}}"#.into(),
                "--mcp-config=user.json".into(),
                r#"{"mcpServers":{"remote":{"headers":{"X-Client":"canary-header"}}}}"#.into(),
            ],
        );
        // Consume the PTY host's -l -i -c <script> without loading a user profile.
        let shell = write_script(rig._tmp.path(), "fixture-shell", r#"shift 4; exec "$@""#);
        assert!(shim(&rig).env("SHELL", shell).status().unwrap().success());
        let record = agent(&rig);
        assert_eq!(record.execs[0].exit_code, Some(0));
        let args = &record.execs[0].binary_args;
        assert!(!args.join(" ").contains("canary-"));
        assert!(args
            .windows(4)
            .any(|a| a == ["--settings", "***", "--mcp-config=user.json", "***"]));
        for suffix in ["mcp.json", "settings.json"] {
            let file = rig
                .runtime
                .join(format!("harness/claude-mcp/exec-cl.{suffix}"));
            assert!(args.contains(&file.display().to_string()));
            assert!(!file.exists());
        }
        let dir = agent_dir(&rig.runtime, &rig.home_id, &rig.agent_id).unwrap();
        let log = std::fs::read_to_string(exec_file(&dir, &rig.exec_id, ExecFile::Jsonl)).unwrap();
        assert!(!log.contains("canary-"));
        let events: Vec<serde_json::Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events[0]["argv"], serde_json::json!(args));
        let start = events
            .iter()
            .find(|e| e["kind"] == "session_start")
            .unwrap();
        assert_eq!(start["args"], serde_json::json!(args));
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

impl Drop for DaemonChild {
    fn drop(&mut self) {
        self.kill();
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

// ── C5: Codex worker preparation, with the public worker gate still closed ──
// These positives deliberately enter at persisted LaunchSpec -> real exec-shim.
// They exercise the daemon/MCP/executor contracts, not public launch authorization.
// Canonical builds test public rejection; the capability contract below also
// tests public launch/resume in a gate-only candidate. Real acceptance is separate.
struct CodexChildGuard(std::process::Child);
impl Drop for CodexChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct CodexRig {
    _daemon: DaemonChild,
    ctx: Ctx,
    home_id: String,
    agent_id: String,
    run_id: Option<String>,
}

impl CodexRig {
    fn new(body: &str, with_run: bool) -> Self {
        let ctx = common_like_ctx("c5-codex");
        let daemon = daemon_like(&ctx, ctx.home.clone());
        wait_descriptor(&ctx.runtime_dir);
        let home_id = served_home(&ctx);
        let run_id = with_run.then(|| {
            let ticket = create_chain(&ctx, &home_id);
            let created = run_cli(&ctx, &["--home", &home_id, "run-create", &ticket]);
            assert!(created.status.success(), "{:?}", created);
            let value: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
            let id = value["run"]["runId"].as_str().unwrap().to_string();
            let started = run_cli(
                &ctx,
                &["--home", &home_id, "run-control", &id, "--action", "start"],
            );
            assert!(started.status.success(), "{:?}", started);
            id
        });
        let fake = write_script(ctx.dir.path(), "fake-codex", body);
        omt_harness::harness::upsert_config(
            &ctx.runtime_dir,
            "codex",
            omt_harness::harness::HarnessUserConfig {
                enabled: true,
                binary: omt_harness::harness::BinarySource::Manual {
                    path: fake.display().to_string(),
                },
                extra_args: vec![],
                env: [
                    (
                        "HOME".into(),
                        ctx.dir.path().join("host-home").display().to_string(),
                    ),
                    (
                        "CODEX_HOME".into(),
                        ctx.dir.path().join("codex-home").display().to_string(),
                    ),
                    ("C5_HOME".into(), home_id.clone()),
                    ("C5_RUN".into(), run_id.clone().unwrap_or_default()),
                ]
                .into(),
            },
        )
        .unwrap();
        let record = omt_exec::agents::register_agent(
            &ctx.runtime_dir,
            &home_id,
            "codex",
            Self::new_exec("exec-c5-first", run_id.clone()),
        )
        .unwrap();
        let rig = Self {
            ctx,
            _daemon: daemon,
            home_id,
            agent_id: record.id,
            run_id,
        };
        rig.write_spec("exec-c5-first", None);
        rig
    }

    fn new_exec(id: &str, run_id: Option<String>) -> omt_exec::agents::NewExec {
        omt_exec::agents::NewExec {
            exec_id: id.into(),
            node_id: None,
            run_id,
            binary_path: None,
            binary_args: vec![],
            model: None,
            launched_by: None,
            parent: None,
            mode: omt_exec::agents::ExecMode::Headless,
            role: omt_exec::agents::ExecRole::Worker,
        }
    }

    fn write_spec(&self, id: &str, resume: Option<&str>) {
        let spec = omt_exec::spec::LaunchSpec {
            schema_version: omt_exec::spec::SPEC_SCHEMA_VERSION,
            home_id: self.home_id.clone(),
            home_path: self.ctx.home.clone(),
            agent_id: self.agent_id.clone(),
            exec_id: id.into(),
            harness: "codex".into(),
            node_id: None,
            run_id: self.run_id.clone(),
            unattended: true,
            model: None,
            resume_session: resume.map(str::to_string),
            prompt: "C5 fake worker".into(),
            max_duration_secs: Some(15),
            omt_path: omt(),
            mode: omt_exec::spec::LaunchMode::Headless,
            role: omt_exec::agents::ExecRole::Worker,
        };
        spec.write(&self.file(id, omt_exec::layout::ExecFile::Spec))
            .unwrap();
    }

    fn file(&self, id: &str, kind: omt_exec::layout::ExecFile) -> PathBuf {
        let dir = omt_exec::layout::agent_dir(&self.ctx.runtime_dir, &self.home_id, &self.agent_id)
            .unwrap();
        omt_exec::layout::exec_file(&dir, id, kind)
    }

    fn record(&self) -> omt_exec::agents::AgentRecord {
        omt_exec::agents::get_agent(&self.ctx.runtime_dir, &self.home_id, &self.agent_id)
            .unwrap()
            .unwrap()
    }

    fn run(&self, id: &str) -> omt_exec::agents::AgentRecord {
        // Files keep the deadline independent of inherited pipe handles: a
        // descendant holding stdout open must not block test cleanup on EOF.
        let stdout = self.ctx.dir.path().join(format!("{id}-shim.stdout"));
        let stderr = self.ctx.dir.path().join(format!("{id}-shim.stderr"));
        let mut child = CodexChildGuard(
            Command::new(omt())
                .args([
                    "--runtime-dir",
                    self.ctx.runtime_dir.to_str().unwrap(),
                    "exec-shim",
                    &self.home_id,
                    &self.agent_id,
                    id,
                ])
                .env("OMT_HOME", &self.ctx.global_home)
                .env("OMT_RUNTIME_DIR", &self.ctx.runtime_dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::fs::File::create(&stdout).unwrap())
                .stderr(std::fs::File::create(&stderr).unwrap())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "C5 shim {id} exceeded 20s");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(
            status.success(),
            "{status}: stdout={} stderr={}",
            std::fs::read_to_string(stdout).unwrap(),
            std::fs::read_to_string(stderr).unwrap()
        );
        self.record()
    }

    fn events(&self, id: &str) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.file(id, omt_exec::layout::ExecFile::Jsonl))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

// Constructed, sanitized C0-shaped events; no fixture claims to be a new real
// capture. The MCP result below is obtained from the actual injected bridge.
const CODEX_COMPLETED: &str = r#"
echo '{"type":"thread.started","thread_id":"c5-thread"}'
echo '{"type":"item.completed","item":{"id":"message","type":"agent_message","text":"CODEX-C5-DONE"}}'
echo '{"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":20}}'
"#;

#[test]
fn c5_codex_failure_matrix_through_real_shim_and_daemon() {
    use omt_exec::agents::AgentRecordStatus::{Exited, Failed};
    let cases = [
        ("turn_failed", "echo '{\"type\":\"turn.failed\",\"error\":{\"message\":\"C5 model unavailable\"}}'\nexit 1", true, Failed, "model unavailable"),
        ("unclaimed", "echo '{\"type\":\"thread.started\",\"thread_id\":\"c5-unclaimed\"}'\nexit 0", true, Failed, "未认领"),
        ("silent_startup", "exit 1", false, Failed, "起动窗"),
        ("stdin_then_stderr", "echo 'Reading additional input from stdin...' >&2\necho 'C5 provider authentication rejected' >&2\nexit 1", true, Failed, "authentication rejected"),
        ("error_completed_nonzero", "echo '{\"type\":\"error\",\"message\":\"C5 exhausted retry\"}'\necho '{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}'\nexit 1", true, Failed, "exhausted retry"),
        ("error_nonzero", "echo '{\"type\":\"error\",\"message\":\"C5 stream disconnected\"}'\nexit 1", true, Failed, "stream disconnected"),
        ("retry_success", "echo '{\"type\":\"error\",\"message\":\"C5 transient retry\"}'\necho '{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}'\nexit 0", false, Exited, ""),
    ];
    for (name, body, with_run, expected_status, expected_detail) in cases {
        let rig = CodexRig::new(body, with_run);
        let record = rig.run("exec-c5-first");
        assert_eq!(record.status, expected_status, "{name}: {record:?}");
        let exec = &record.execs[0];
        if expected_detail.is_empty() {
            assert!(exec.failure_detail.is_none(), "{name}: {exec:?}");
            assert_eq!(exec.exit_code, Some(0));
        } else {
            let detail = exec.failure_detail.as_deref().unwrap_or_default();
            assert!(detail.contains(expected_detail), "{name}: {detail}");
            if name != "unclaimed" {
                assert!(!detail.contains("未认领"), "{name}: {detail}");
            }
            assert!(
                !detail.contains("Reading additional input from stdin"),
                "{name}: {detail}"
            );
        }
    }
}

fn codex_claim_report_body() -> String {
    format!(
        r#"
python3 - "$@" <<'PY'
import json, os, select, subprocess, sys
config = dict(arg.split('=', 1) for arg in sys.argv[1:] if arg.startswith('mcp_servers.omt-exec.'))
prefix = 'mcp_servers.omt-exec.'
assert config[prefix + 'required'] == 'true'
assert json.loads(config[prefix + 'default_tools_approval_mode']) == 'approve'
command = json.loads(config[prefix + 'command'])
args = json.loads(config[prefix + 'args'])
bridge = subprocess.Popen([command] + args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
def call(id, method, params):
    bridge.stdin.write(json.dumps(dict(jsonrpc='2.0', id=id, method=method, params=params)) + '\n')
    bridge.stdin.flush()
    while True:
        assert select.select([bridge.stdout], [], [], 8)[0], 'MCP response timeout'
        line = bridge.stdout.readline()
        assert line, 'MCP bridge closed'
        response = json.loads(line)
        if response.get('id') == id:
            assert 'error' not in response, response
            return response['result']
try:
    call(1, 'initialize', dict(protocolVersion='2024-11-05', capabilities={{}}, clientInfo=dict(name='c5-fake-codex', version='0')))
    tools = call(2, 'tools/list', {{}})['tools']
    assert not any(t['name'].startswith(('harness__', 'exec__')) for t in tools)
    home, run = os.environ['C5_HOME'], os.environ['C5_RUN']
    print(json.dumps(dict(type='item.started', item=dict(id='mcp-claim', type='mcp_tool_call', server='omt-exec', tool='run__claim', arguments=dict(homeId=home, runId=run)))), flush=True)
    claim = call(3, 'tools/call', dict(name='run__claim', arguments=dict(homeId=home, runId=run)))
    assert not claim.get('isError'), claim
    item = json.loads(claim['content'][0]['text'])
    print(json.dumps(dict(type='item.started', item=dict(id='mcp-report', type='mcp_tool_call', server='omt-exec', tool='run__report', arguments=dict(homeId=home, runId=run)))), flush=True)
    report = call(4, 'tools/call', dict(name='run__report', arguments=dict(homeId=home, runId=run, nodeId=item['item']['nodeId'], leaseToken=item['lease']['token'], outcome='done', note='C5 actual injected MCP')))
    assert not report.get('isError'), report
    print(json.dumps(dict(type='item.completed', item=dict(id='mcp-claim', type='mcp_tool_call', server='omt-exec', tool='run__claim', arguments=dict(homeId=home, runId=run), result=claim, status='completed'))))
    print(json.dumps(dict(type='item.completed', item=dict(id='mcp-report', type='mcp_tool_call', server='omt-exec', tool='run__report', arguments=dict(homeId=home, runId=run), result=report, status='completed'))))
finally:
    bridge.stdin.close()
    try:
        bridge.wait(timeout=3)
    except subprocess.TimeoutExpired:
        bridge.kill()
        bridge.wait()
PY
status=$?
[ "$status" -eq 0 ] || exit "$status"
{CODEX_COMPLETED}
case " $* " in
  *" resume c5-thread "*)
    echo '{{"type":"turn.completed","usage":{{"input_tokens":160,"cached_input_tokens":70,"output_tokens":40}}}}'
    ;;
esac
exit 0
"#
    )
}

#[test]
fn c5_codex_injected_mcp_claim_report_transcript_and_usage() {
    let body = codex_claim_report_body();
    let rig = CodexRig::new(&body, true);
    let record = rig.run("exec-c5-first");
    assert_eq!(
        record.status,
        omt_exec::agents::AgentRecordStatus::Exited,
        "{record:?}"
    );
    let exec = &record.execs[0];
    assert_eq!(exec.exit_code, Some(0));
    assert_eq!(exec.harness_session_id.as_deref(), Some("c5-thread"));
    assert_eq!(exec.usage_tokens, Some(120));
    assert_eq!(exec.usage_cumulative, Some(120));
    assert_eq!(exec.usage_cost, None);
    let events = rig.events("exec-c5-first");
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "assistant_text" && e["text"] == "CODEX-C5-DONE"),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "tool_call" && e.to_string().contains("run__claim")),
        "{events:?}"
    );
    for id in ["mcp-claim", "mcp-report"] {
        assert!(
            events
                .iter()
                .any(|e| e["kind"] == "tool_result" && e["toolId"] == id && e["isError"] == false),
            "{events:?}"
        );
    }
    let run = run_cli(
        &rig.ctx,
        &[
            "--home",
            &rig.home_id,
            "run-get",
            rig.run_id.as_deref().unwrap(),
        ],
    );
    assert!(run.status.success(), "{:?}", run);
    let run: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    let item = &run["items"][0];
    assert_eq!(item["state"], "done", "{run}");
    assert!(
        item["executorActor"]
            .as_str()
            .unwrap()
            .ends_with("/exec:exec-c5-first"),
        "{run}"
    );
    let tail = run_cli(&rig.ctx, &["exec", "tail", "exec-c5-first"]);
    assert!(tail.status.success(), "{:?}", tail);
    assert!(String::from_utf8_lossy(&tail.stdout).contains("CODEX-C5-DONE"));
    let projected = omt_exec::executor::transcript_tail_from(
        &rig.ctx.runtime_dir,
        &rig.home_id,
        "exec-c5-first",
        None,
    );
    assert!(
        projected.iter().any(|e| e["kind"] == "tool_result"),
        "{projected:?}"
    );
    assert!(
        !rig.ctx.home.join(".codex").exists(),
        "worker injection is argv-only"
    );
}

#[test]
fn c5_codex_headless_resume_appends_exec_and_records_usage_delta() {
    let body = format!(
        r#"
case " $* " in
  *" resume c5-thread "*)
    echo '{{"type":"thread.started","thread_id":"c5-thread"}}'
    echo '{{"type":"turn.completed","usage":{{"input_tokens":160,"cached_input_tokens":70,"output_tokens":40}}}}'
    ;;
  *)
    {CODEX_COMPLETED}
    ;;
esac
exit 0
"#
    );
    let rig = CodexRig::new(&body, false);
    let first = rig.run("exec-c5-first");
    assert_eq!(first.execs[0].usage_tokens, Some(120));
    // This is the existing storage seam, not a positive public exec start.
    omt_exec::agents::append_exec(
        &rig.ctx.runtime_dir,
        &rig.home_id,
        &rig.agent_id,
        "codex",
        CodexRig::new_exec("exec-c5-resume", None),
    )
    .unwrap();
    rig.write_spec("exec-c5-resume", Some("c5-thread"));
    let resumed = rig.run("exec-c5-resume");
    assert_eq!(resumed.id, first.id);
    assert_eq!(resumed.execs.len(), 2);
    assert_eq!(resumed.status, omt_exec::agents::AgentRecordStatus::Exited);
    let exec = &resumed.execs[1];
    assert_eq!(exec.harness_session_id, first.execs[0].harness_session_id);
    assert_eq!(
        exec.usage_tokens,
        Some(80),
        "thread cumulative 200 minus prior 120"
    );
    assert_eq!(exec.usage_cumulative, Some(200));
    assert_eq!(exec.usage_cost, None);
    assert!(
        exec.binary_args
            .windows(2)
            .any(|w| w == ["resume", "c5-thread"]),
        "{:?}",
        exec.binary_args
    );
}

#[test]
fn c5_codex_public_cli_respects_declared_capability() {
    let rig = CodexRig::new(&codex_claim_report_body(), true);
    std::fs::create_dir_all(omt_exec::layout::exec_dir(&rig.ctx.runtime_dir)).unwrap();
    std::fs::write(
        omt_exec::layout::policy_file(&rig.ctx.runtime_dir),
        r#"{"allowFromCli":true,"allowFromMcp":true,"harnesses":["codex"]}"#,
    )
    .unwrap();
    let before = omt_exec::agents::list_agents(&rig.ctx.runtime_dir, &rig.home_id).unwrap();
    let rejected = run_cli(
        &rig.ctx,
        &[
            "--home",
            &rig.home_id,
            "exec",
            "start",
            "--harness",
            "codex",
            "--run",
            rig.run_id.as_deref().unwrap(),
            "--json",
        ],
    );
    if omt_harness::harness::descriptor_of("codex")
        .unwrap()
        .worker_unsupported
        .is_some()
    {
        assert!(!rejected.status.success(), "{:?}", rejected);
        let error = format!(
            "{}{}",
            String::from_utf8_lossy(&rejected.stdout),
            String::from_utf8_lossy(&rejected.stderr)
        );
        assert!(
            error.contains("worker") && error.contains("Codex"),
            "{error}"
        );
        let after = omt_exec::agents::list_agents(&rig.ctx.runtime_dir, &rig.home_id).unwrap();
        assert_eq!(after.0.len(), before.0.len());
        assert!(!rig
            .file("exec-c5-first", omt_exec::layout::ExecFile::Jsonl)
            .exists());
        eprintln!("C5_PUBLIC_GATE_CLOSED: explicit whitelist cannot enable Codex worker");
        return;
    }
    // Only an independently built, explicitly enabled candidate reaches this
    // branch. There is no runtime feature or environment capability bypass.
    // Its first non-master CLI dispatch must traverse the public launch path.
    assert!(rejected.status.success(), "{:?}", rejected);
    let started: serde_json::Value = serde_json::from_slice(&rejected.stdout).unwrap();
    let first_agent = started["agentId"].as_str().unwrap();
    let first = wait_codex_settled(&rig, first_agent);
    assert_eq!(
        first.status,
        omt_exec::agents::AgentRecordStatus::Exited,
        "{first:?}"
    );
    assert_eq!(first.execs[0].usage_tokens, Some(120));
    assert_eq!(
        first.execs[0].harness_session_id.as_deref(),
        Some("c5-thread")
    );
    assert!(first.parent.is_none());

    // Whitelist, terminal switch and rail checks use the same validated master
    // identity as the existing exec_master_dispatch integration tests.
    let mut master_exec = CodexRig::new_exec("exec-c5-master", None);
    master_exec.mode = omt_exec::agents::ExecMode::Interactive;
    master_exec.role = omt_exec::agents::ExecRole::Master;
    let master =
        omt_exec::agents::register_agent(&rig.ctx.runtime_dir, &rig.home_id, "claude", master_exec)
            .unwrap();
    omt_exec::agents::update_exec(
        &rig.ctx.runtime_dir,
        &rig.home_id,
        &master.id,
        "exec-c5-master",
        |exec| {
            exec.shim_pid = Some(std::process::id());
            exec.shim_start_id =
                omt_exec::executor::process_start_identity(std::process::id()).ok();
        },
    )
    .unwrap();
    omt_exec::agents::update_agent_status(
        &rig.ctx.runtime_dir,
        &rig.home_id,
        &master.id,
        omt_exec::agents::AgentRecordStatus::Running,
        omt_exec::agents::AgentAttachment::Live,
    )
    .unwrap();
    let marker = format!("{}/{}/exec-c5-master", rig.home_id, master.id);
    let master_cli = |extra: &[&str]| {
        Command::new(omt())
            .args([
                "--runtime-dir",
                rig.ctx.runtime_dir.to_str().unwrap(),
                "--home",
                &rig.home_id,
                "exec",
                "start",
                "--harness",
                "codex",
                "--run",
                rig.run_id.as_deref().unwrap(),
                "--json",
            ])
            .args(extra)
            .env("OMT_HOME", &rig.ctx.global_home)
            .env("OMT_RUNTIME_DIR", &rig.ctx.runtime_dir)
            .env("OMT_MASTER_EXEC", &marker)
            .output()
            .unwrap()
    };
    let assert_denied = |out: std::process::Output, field: &str| {
        assert!(!out.status.success(), "{:?}", out);
        let error = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(error.contains(field), "expected {field}: {error}");
    };
    assert_denied(master_cli(&[]), "terminalMasterDispatch");
    std::fs::write(
        omt_exec::layout::desktop_settings_file(&rig.ctx.runtime_dir),
        r#"{"terminalMasterDispatch":true}"#,
    )
    .unwrap();
    std::fs::write(
        omt_exec::layout::policy_file(&rig.ctx.runtime_dir),
        r#"{"allowFromCli":true,"harnesses":["pi"]}"#,
    )
    .unwrap();
    assert_denied(master_cli(&[]), "harnesses");
    std::fs::write(
        omt_exec::layout::policy_file(&rig.ctx.runtime_dir),
        r#"{"allowFromCli":false,"harnesses":["codex"]}"#,
    )
    .unwrap();
    omt_exec::rail::save(&rig.ctx.runtime_dir, &[]).unwrap();
    assert_denied(master_cli(&[]), "railWorkspace");
    omt_exec::rail::save(&rig.ctx.runtime_dir, std::slice::from_ref(&rig.ctx.home)).unwrap();

    // A second pending run exercises public target-agent resume. OMT must use
    // exec resume, preserve the parent, and account for the thread delta.
    let ticket = create_chain(&rig.ctx, &rig.home_id);
    let created = run_cli(&rig.ctx, &["--home", &rig.home_id, "run-create", &ticket]);
    assert!(created.status.success(), "{:?}", created);
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let second_run = created["run"]["runId"].as_str().unwrap();
    let mut config = omt_harness::harness::load_configs(&rig.ctx.runtime_dir)
        .remove("codex")
        .unwrap();
    config.env.insert("C5_RUN".into(), second_run.into());
    omt_harness::harness::upsert_config(&rig.ctx.runtime_dir, "codex", config).unwrap();
    let master_launch = Command::new(omt())
        .args([
            "--runtime-dir",
            rig.ctx.runtime_dir.to_str().unwrap(),
            "--home",
            &rig.home_id,
            "exec",
            "start",
            "--harness",
            "codex",
            "--run",
            second_run,
            "--parent",
            &rig.agent_id,
            "--json",
        ])
        .env("OMT_HOME", &rig.ctx.global_home)
        .env("OMT_RUNTIME_DIR", &rig.ctx.runtime_dir)
        .env("OMT_MASTER_EXEC", &marker)
        .output()
        .unwrap();
    assert!(master_launch.status.success(), "{:?}", master_launch);
    let started: serde_json::Value = serde_json::from_slice(&master_launch.stdout).unwrap();
    let child_id = started["agentId"].as_str().unwrap();
    let child = wait_codex_settled(&rig, child_id);
    assert_eq!(
        child.status,
        omt_exec::agents::AgentRecordStatus::Exited,
        "{child:?}"
    );
    assert_eq!(
        child.parent,
        Some(omt_exec::agents::AgentParent {
            home_id: rig.home_id.clone(),
            agent_id: master.id.clone()
        })
    );

    let ticket = create_chain(&rig.ctx, &rig.home_id);
    let created = run_cli(&rig.ctx, &["--home", &rig.home_id, "run-create", &ticket]);
    assert!(created.status.success(), "{:?}", created);
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let third_run = created["run"]["runId"].as_str().unwrap();
    let mut config = omt_harness::harness::load_configs(&rig.ctx.runtime_dir)
        .remove("codex")
        .unwrap();
    config.env.insert("C5_RUN".into(), third_run.into());
    omt_harness::harness::upsert_config(&rig.ctx.runtime_dir, "codex", config).unwrap();
    let resumed = Command::new(omt())
        .args([
            "--runtime-dir",
            rig.ctx.runtime_dir.to_str().unwrap(),
            "--home",
            &rig.home_id,
            "exec",
            "start",
            "--harness",
            "codex",
            "--run",
            third_run,
            "--agent",
            child_id,
            "--json",
        ])
        .env("OMT_HOME", &rig.ctx.global_home)
        .env("OMT_RUNTIME_DIR", &rig.ctx.runtime_dir)
        .env("OMT_MASTER_EXEC", &marker)
        .output()
        .unwrap();
    assert!(resumed.status.success(), "{:?}", resumed);
    let started: serde_json::Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(started["agentId"], child_id);
    let resumed = wait_codex_settled(&rig, child_id);
    assert_eq!(
        resumed.status,
        omt_exec::agents::AgentRecordStatus::Exited,
        "{resumed:?}"
    );
    assert_eq!(resumed.execs.len(), 2);
    assert_eq!(resumed.parent, child.parent);
    let exec = &resumed.execs[1];
    assert_eq!(exec.harness_session_id.as_deref(), Some("c5-thread"));
    assert_eq!(exec.usage_tokens, Some(80));
    assert!(exec
        .binary_args
        .windows(2)
        .any(|pair| pair == ["resume", "c5-thread"]));
    eprintln!("C5_PUBLIC_CANDIDATE_POSITIVE: CLI launch, injected MCP, parent/policy/rail and same-agent resume passed");
}

fn wait_codex_settled(rig: &CodexRig, agent_id: &str) -> omt_exec::agents::AgentRecord {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let record = omt_exec::agents::get_agent(&rig.ctx.runtime_dir, &rig.home_id, agent_id)
            .unwrap()
            .unwrap();
        if !matches!(
            record.status,
            omt_exec::agents::AgentRecordStatus::Starting
                | omt_exec::agents::AgentRecordStatus::Running
        ) {
            return record;
        }
        assert!(
            Instant::now() < deadline,
            "public CLI worker did not settle"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn c5_codex_spawn_shim_preserves_auth_env() {
    const CHILD: &str = "OMT_C5_AUTH_ENV_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let isolated = tempfile::tempdir().unwrap();
        let witness = isolated.path().join("witness.json");
        let mut child = CodexChildGuard(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "c5_codex_spawn_shim_preserves_auth_env",
                    "--nocapture",
                ])
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", isolated.path())
                .env("CODEX_HOME", isolated.path().join("codex-home"))
                .env("OMT_HOME", isolated.path().join("global-home"))
                .env("OPENAI_API_KEY", "c5-fake-openai")
                .env("CODEX_API_KEY", "c5-fake-codex")
                .env("CODEX_THREAD_ID", "c5-host-thread")
                .env(CHILD, &witness)
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success(), "isolated auth test failed: {status}");
                break;
            }
            if Instant::now() >= deadline {
                panic!("isolated auth test timed out");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let evidence: serde_json::Value =
            serde_json::from_slice(&std::fs::read(witness).unwrap()).unwrap();
        assert_eq!(
            evidence,
            serde_json::json!({"auth":true,"authHomeInherited":true,"hostSessionRemoved":true,"argvPolicy":true})
        );
        return;
    }
    let body = format!(
        r#"
[ "$OPENAI_API_KEY" = c5-fake-openai ] || exit 71
[ "$CODEX_API_KEY" = c5-fake-codex ] || exit 72
[ -z "${{CODEX_THREAD_ID+x}}" ] || exit 73
[ "$CODEX_HOME" = "$C5_EXPECTED_CODEX_HOME" ] || exit 74
case " $* " in
  *" shell_environment_policy.ignore_default_excludes=false "*) ;;
  *) exit 75 ;;
esac
echo '{{"auth":true,"authHomeInherited":true,"hostSessionRemoved":true}}' > c5-auth-check.json
{CODEX_COMPLETED}
exit 0
"#
    );
    let inherited_codex_home = std::env::var("CODEX_HOME").expect("controlled auth home");
    let rig = CodexRig::new(&body, false);
    let mut config = omt_harness::harness::load_configs(&rig.ctx.runtime_dir)
        .remove("codex")
        .unwrap();
    // Exercise inheritance through spawn_shim, rather than repairing a removed
    // CODEX_HOME with the fixture's per-harness environment override.
    config.env.remove("CODEX_HOME");
    config
        .env
        .insert("C5_EXPECTED_CODEX_HOME".into(), inherited_codex_home);
    omt_harness::harness::upsert_config(&rig.ctx.runtime_dir, "codex", config).unwrap();
    let id = "exec-c5-first";
    omt_exec::launch::spawn_shim(
        &omt(),
        &rig.ctx.runtime_dir,
        &rig.home_id,
        &rig.agent_id,
        id,
        &rig.ctx.dir.path().join("shim.log"),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let record = loop {
        let record = rig.record();
        if !matches!(
            record.status,
            omt_exec::agents::AgentRecordStatus::Starting
                | omt_exec::agents::AgentRecordStatus::Running
        ) {
            break record;
        }
        assert!(Instant::now() < deadline, "fake shim did not settle");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        record.status,
        omt_exec::agents::AgentRecordStatus::Exited,
        "{record:?}"
    );
    let witness: serde_json::Value =
        serde_json::from_slice(&std::fs::read(rig.ctx.home.join("c5-auth-check.json")).unwrap())
            .unwrap();
    assert_eq!(
        witness,
        serde_json::json!({"auth":true,"authHomeInherited":true,"hostSessionRemoved":true})
    );
    let argv = &record.execs[0].binary_args;
    for expected in [
        "exec",
        "--json",
        "--sandbox",
        "workspace-write",
        "sandbox_workspace_write.network_access=***",
        "sandbox_workspace_write.writable_roots=***",
        "approval_policy=***",
        "shell_environment_policy.ignore_default_excludes=***",
    ] {
        assert!(
            argv.iter().any(|arg| arg == expected),
            "missing {expected}: {argv:?}"
        );
    }
    let jsonl = std::fs::read_to_string(rig.file(id, omt_exec::layout::ExecFile::Jsonl)).unwrap();
    let raw = std::fs::read_to_string(rig.file(id, omt_exec::layout::ExecFile::RawLog)).unwrap();
    let stored = serde_json::to_string(&record).unwrap();
    for secret in ["c5-fake-openai", "c5-fake-codex", "c5-host-thread"] {
        assert!(!jsonl.contains(secret) && !raw.contains(secret) && !stored.contains(secret));
    }
    std::fs::write(
        std::env::var_os(CHILD).unwrap(),
        r#"{"auth":true,"authHomeInherited":true,"hostSessionRemoved":true,"argvPolicy":true}"#,
    )
    .unwrap();
}
