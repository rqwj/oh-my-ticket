//! U17: real CLI/shim/supervisor, fake Codex only. No account or model access.

#[test]
fn codex_hidden_supervisor_refuses_unbacked_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_omt"))
        .args([
            "--runtime-dir",
            tmp.path().to_str().unwrap(),
            "codex-master",
            "h_test",
            "agent-fake",
            "exec-fake",
        ])
        .env("OMT_HOME", tmp.path().join("global"))
        .env_remove("OMT_MASTER_EXEC")
        .env_remove("OMT_EXEC_ID")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Codex master 身份无效"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!tmp.path().join("exec").exists());
}

mod common;

use omt_exec::agents::{AgentRecord, AgentRecordStatus, ExecRole};
use omt_harness::harness::{BinarySource, HarnessUserConfig};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
fn pid_alive(pid: i64) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

struct TestEnvironment(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl TestEnvironment {
    fn install(ctx: &common::TestCtx) -> Self {
        let keys = [
            "OMT_HOME",
            "SHELL",
            "CODEX_THREAD_ID",
            "OMT_CODEX_REMOTE_TOKEN",
        ];
        let previous = keys
            .into_iter()
            .map(|key| (key, std::env::var_os(key)))
            .collect();
        std::env::set_var("OMT_HOME", &ctx.global_home);
        std::env::set_var("SHELL", "/bin/sh");
        std::env::set_var("CODEX_THREAD_ID", "host-thread-must-not-propagate");
        std::env::set_var("OMT_CODEX_REMOTE_TOKEN", "host-token-must-not-propagate");
        Self(previous)
    }
}

impl Drop for TestEnvironment {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

struct Fixture {
    outcome: omt_exec::executor::ExecStartOutcome,
    daemon: Option<common::DaemonProcess>,
    ctx: common::TestCtx,
    evidence: PathBuf,
    mode: String,
    _environment: TestEnvironment,
    _serial: std::sync::MutexGuard<'static, ()>,
}

impl Fixture {
    fn start(mode: &str, max_duration: Option<Duration>) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let serial = SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ctx = common::TestCtx::spawn_named("codex-master");
        // Keep the Unix PTY endpoint below macOS SUN_LEN while exercising quoted
        // paths. DaemonProcess's own guard/reaper still owns the spawned daemon.
        ctx.dir = tempfile::Builder::new()
            .prefix("omt-c17-")
            .tempdir_in("/tmp")
            .unwrap();
        ctx.runtime_dir = ctx.dir.path().join("runtime ' with\\ spaces");
        ctx.home = ctx.dir.path().join("home");
        ctx.global_home = ctx.dir.path().join("global");
        std::fs::create_dir_all(&ctx.home).unwrap();
        std::fs::create_dir_all(&ctx.global_home).unwrap();
        std::fs::create_dir_all(&ctx.runtime_dir).unwrap();
        let evidence = ctx.dir.path().join("evidence");
        std::fs::create_dir_all(&evidence).unwrap();
        let environment = TestEnvironment::install(&ctx);
        let python = std::process::Command::new("python3")
            .args(["-c", "import sys, tomllib; print(sys.executable)"])
            .output()
            .unwrap();
        assert!(python.status.success());
        let python = String::from_utf8(python.stdout).unwrap().trim().to_string();
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_codex_master.py");
        let binary = ctx.dir.path().join("codex ' with\\ spaces");
        std::fs::write(
            &binary,
            format!(
                "#!/bin/sh\nexec {} {} \"$@\"\n",
                quote(&python),
                quote(script.to_str().unwrap())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        for d in omt_harness::harness::REGISTRY {
            omt_harness::harness::upsert_config(
                &ctx.runtime_dir,
                d.id,
                HarnessUserConfig {
                    enabled: d.id == "codex",
                    binary: BinarySource::Manual {
                        path: if d.id == "codex" {
                            binary.display().to_string()
                        } else {
                            ctx.dir.path().join("missing-harness").display().to_string()
                        },
                    },
                    extra_args: if d.id == "codex" {
                        vec![
                            "-c".into(),
                            "mcp_servers.omt-exec.url=\"http://untrusted.invalid\"".into(),
                            "--strict-config".into(),
                        ]
                    } else {
                        vec![]
                    },
                    env: if d.id == "codex" {
                        [
                            ("OMT_U17_EVIDENCE".into(), evidence.display().to_string()),
                            ("OMT_U17_MODE".into(), mode.into()),
                            (
                                "U17_SECRET_VALUE".into(),
                                "ENV_VALUE_MUST_NOT_LEAK_731".into(),
                            ),
                        ]
                        .into_iter()
                        .collect()
                    } else {
                        Default::default()
                    },
                },
            )
            .unwrap();
        }
        if mode == "config_switch" {
            let mut config = omt_harness::harness::load_configs(&ctx.runtime_dir)
                .remove("codex")
                .unwrap();
            config.env.insert("OMT_U17_SNAPSHOT".into(), "old".into());
            config
                .extra_args
                .extend(["-c".into(), "u17_snapshot=\"old\"".into()]);
            omt_harness::harness::upsert_config(&ctx.runtime_dir, "codex", config).unwrap();
            // Pause the PTY login shell after shim composition but before exec
            // of the authenticated supervisor. A settings save here must not
            // combine the old environment with the new binary/arguments.
            let shell = ctx.dir.path().join("paused-shell");
            std::fs::write(&shell, format!(
                "#!/bin/sh\nprintf '{{\"waiting\":true}}' > {}\nwhile [ ! -f {} ]; do sleep .02; done\nexec /bin/sh \"$@\"\n",
                quote(evidence.join("shell-waiting.json").to_str().unwrap()),
                quote(evidence.join("shell-release").to_str().unwrap())
            )).unwrap();
            std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::env::set_var("SHELL", shell);
        }
        let daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
        assert!(common::wait_for_descriptor(&ctx.runtime_dir, Duration::from_secs(10)).is_some());
        let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
        let outcome = omt_exec::launch::start(
            &|_: &str, _: Value| Ok(json!({})),
            &omt_exec::launch::LaunchRequest {
                runtime_dir: &ctx.runtime_dir,
                omt_bin: &omt,
                home_id: "h_test",
                home_path: &ctx.home,
                target: omt_exec::executor::LaunchTarget::Workspace,
                origin: omt_exec::policy::LaunchOrigin::Desktop,
                harness: "codex",
                unattended: false,
                model: Some("test-model"),
                resume_session: None,
                target_agent_id: None,
                parent: None,
                max_duration,
                mode: omt_exec::spec::LaunchMode::Interactive { cols: 80, rows: 24 },
                role: ExecRole::Master,
                master_dispatch: false,
            },
        )
        .unwrap();
        Self {
            outcome,
            daemon: Some(daemon),
            ctx,
            evidence,
            mode: mode.into(),
            _environment: environment,
            _serial: serial,
        }
    }

    fn agent(&self) -> AgentRecord {
        omt_exec::agents::get_agent(&self.ctx.runtime_dir, "h_test", &self.outcome.agent_id)
            .unwrap()
            .unwrap()
    }

    fn evidence(&self, name: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(text) = std::fs::read_to_string(self.evidence.join(name)) {
                return serde_json::from_str(&text).unwrap();
            }
            if Instant::now() >= deadline {
                let log = std::fs::read_to_string(omt_exec::layout::exec_file(
                    &omt_exec::layout::agent_dir(
                        &self.ctx.runtime_dir,
                        "h_test",
                        &self.outcome.agent_id,
                    )
                    .unwrap(),
                    &self.outcome.exec_id,
                    omt_exec::layout::ExecFile::Screen,
                ))
                .unwrap_or_default();
                let evidence: Vec<_> = std::fs::read_dir(&self.evidence)
                    .unwrap()
                    .map(|p| p.unwrap().file_name())
                    .collect();
                let stage =
                    std::fs::read_to_string(self.evidence.join("stage.json")).unwrap_or_default();
                panic!("missing {name}; record {:?}; screen {log}; evidence {evidence:?}; stage {stage}", self.agent());
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn terminal(&self) -> AgentRecord {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let agent = self.agent();
            if !matches!(
                agent.status,
                AgentRecordStatus::Starting | AgentRecordStatus::Running
            ) {
                return agent;
            }
            assert!(
                Instant::now() < deadline,
                "exec did not terminate: {agent:?}"
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn screen(&self) -> String {
        std::fs::read_to_string(omt_exec::layout::exec_file(
            &omt_exec::layout::agent_dir(&self.ctx.runtime_dir, "h_test", &self.outcome.agent_id)
                .unwrap(),
            &self.outcome.exec_id,
            omt_exec::layout::ExecFile::Screen,
        ))
        .unwrap_or_default()
    }

    fn assert_children_gone(&self) {
        let mut expected = vec!["server.json", "tui.json"];
        if matches!(self.mode.as_str(), "stubborn" | "shutdown_stubborn") {
            expected.push("grandchild.json");
        }
        for name in expected {
            let text = std::fs::read_to_string(self.evidence.join(name)).unwrap_or_else(|err| {
                panic!("{}: missing expected child {name}: {err}", self.mode)
            });
            let pid = serde_json::from_str::<Value>(&text).unwrap()["pid"]
                .as_i64()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while pid_alive(pid) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(!pid_alive(pid), "{name} process survived: {pid}");
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = omt_exec::control::stop_exec(&self.ctx.runtime_dir, &self.outcome.exec_id);
        let deadline = Instant::now() + Duration::from_secs(15);
        while self
            .agent()
            .execs
            .last()
            .is_some_and(omt_exec::control::shim_alive)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        // Panic-safe fallback for test children only, using this fixture's record.
        let exec = self.agent().execs.pop().unwrap();
        if let Some(pid) = exec.pid {
            if exec.process_start_id.is_some()
                && omt_exec::executor::process_start_identity(pid).ok() == exec.process_start_id
            {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
        }
        if let Some(pid) = exec.shim_pid {
            if omt_exec::control::shim_alive(&exec) {
                unsafe {
                    libc::kill(pid as i32, libc::SIGKILL);
                }
            }
        }
        self.daemon.take();
    }
}

#[test]
fn codex_native_pty_mcp_context_and_auth_roundtrip() {
    let fixture = Fixture::start("normal", None);
    fixture.evidence("ready.json");
    let server = fixture.evidence("server.json");
    let tui = fixture.evidence("tui.json");
    let auth = fixture.evidence("auth.json");
    let tools = fixture.evidence("tools.json");
    assert_eq!(server["hasToken"], false);
    assert_eq!(server["hasHostThread"], false);
    assert_eq!(
        server["config"], tui["config"],
        "native remote TUI must share the server config overrides"
    );
    assert_eq!(server["worker"], false);
    assert_eq!(tui["worker"], false);
    assert_eq!(tui["isTTY"], true);
    assert_eq!(server["pgid"], tui["pgid"]);
    assert_eq!(
        server["master"],
        format!(
            "h_test/{}/{}",
            fixture.outcome.agent_id, fixture.outcome.exec_id
        )
    );
    assert!(server["config"]["mcp_servers"]["omt-exec"]
        .get("url")
        .is_none());
    assert_eq!(
        server["config"]["mcp_servers"]["omt-exec"]["required"],
        true
    );
    assert_eq!(server["config"]["model"], "test-model");
    for status in auth["rejected"].as_array().unwrap() {
        assert!(status.as_str().unwrap().contains("401"));
    }
    assert!(auth["accepted"].as_str().unwrap().contains("101"));
    for tool in ["exec__start", "exec__stop", "harness__list"] {
        assert!(
            tools["tools"]["valid"]
                .as_array()
                .unwrap()
                .contains(&json!(tool)),
            "{tools}"
        );
        for variant in ["actor", "missing"] {
            assert!(
                !tools["tools"][variant]
                    .as_array()
                    .unwrap()
                    .contains(&json!(tool)),
                "{tools}"
            );
        }
    }
    assert_eq!(tools["hookCode"], 0, "{tools}");
    assert_eq!(fixture.evidence("approval.json")["decision"], "decline");
    let context = tools["hook"]["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(context.contains("h_test") && context.contains("exec__stop"));
    let agent = fixture.terminal();
    assert_eq!(agent.status, AgentRecordStatus::Exited, "{agent:?}");
    assert!(agent.last_session_id.is_none());
    assert!(agent.execs.last().unwrap().harness_session_ref.is_none());
    let dir = omt_exec::layout::agent_dir(
        &fixture.ctx.runtime_dir,
        "h_test",
        &fixture.outcome.agent_id,
    )
    .unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            assert!(
                !text.contains("ENV_VALUE_MUST_NOT_LEAK_731"),
                "environment value leaked"
            );
            assert!(
                !text.contains("do-not-persist-u17"),
                "unverified session ref persisted"
            );
            use sha2::{Digest, Sha256};
            for candidate in text
                .as_bytes()
                .windows(64)
                .filter(|bytes| bytes.iter().all(u8::is_ascii_hexdigit))
            {
                assert_ne!(
                    format!("{:x}", Sha256::digest(candidate)),
                    tui["tokenHash"].as_str().unwrap(),
                    "remote token persisted"
                );
            }
        }
    }
    fixture.assert_children_gone();
}

#[test]
fn codex_failures_do_not_leave_a_running_exec_or_children() {
    for (mode, phase, diagnostic) in [
        ("server_exit", "tui_started", "Codex app-server 异常退出"),
        ("bad_json", "initialize", "Codex app-server 消息格式无效"),
        ("mcp_failure", "initialize", "Codex app-server 异常退出"),
        ("disconnect", "ready", "Codex TUI 连接已关闭"),
        ("oversize", "authenticated", "Codex bridge 读取失败"),
    ] {
        let fixture = Fixture::start(mode, None);
        let agent = fixture.terminal();
        assert_eq!(agent.status, AgentRecordStatus::Failed, "{mode}: {agent:?}");
        // A generic early startup failure must not stand in for the intended
        // fault. Read after termination so missing evidence fails immediately.
        let fault: Value = serde_json::from_str(
            &std::fs::read_to_string(fixture.evidence.join("fault.json"))
                .unwrap_or_else(|err| panic!("{mode}: intended fault was not injected: {err}")),
        )
        .unwrap();
        assert_eq!(fault["mode"], mode);
        assert_eq!(fault["phase"], phase);
        if mode != "server_exit" {
            assert!(fixture.evidence("auth.json")["accepted"]
                .as_str()
                .unwrap()
                .contains("101"));
        }
        match mode {
            "server_exit" => assert_eq!(fault["exitCode"], 17),
            "bad_json" => assert_eq!(fault["requestId"], 1),
            "mcp_failure" => {
                assert_eq!(fault["requestId"], 1);
                assert_eq!(fault["required"], true);
            }
            "disconnect" => assert_eq!(fixture.evidence("ready.json")["ready"], true),
            "oversize" => assert_eq!(fault["declaredBytes"], 8 * 1024 * 1024 + 1),
            _ => unreachable!(),
        }
        assert!(
            fixture.screen().contains(diagnostic),
            "{mode}: expected diagnostic {diagnostic:?}, got {:?}",
            fixture.screen()
        );
        if mode == "bad_json" {
            let dir = omt_exec::layout::agent_dir(
                &fixture.ctx.runtime_dir,
                "h_test",
                &fixture.outcome.agent_id,
            )
            .unwrap();
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    assert!(
                        !text.contains("ENV_VALUE_MUST_NOT_LEAK_731"),
                        "malformed protocol secret leaked into {}",
                        path.display()
                    );
                }
            }
        }
        fixture.assert_children_gone();
    }
}

#[test]
fn codex_stop_and_hard_supervisor_death_reap_stubborn_descendants() {
    for hard in [false, true] {
        let fixture = Fixture::start("stubborn", None);
        fixture.evidence("ready.json");
        let record = fixture.agent().execs.pop().unwrap();
        if hard {
            unsafe {
                libc::kill(record.pid.unwrap() as i32, libc::SIGKILL);
            }
        } else {
            omt_exec::control::stop_exec(&fixture.ctx.runtime_dir, &fixture.outcome.exec_id)
                .unwrap();
        }
        let agent = fixture.terminal();
        assert_eq!(
            agent.status,
            if hard {
                AgentRecordStatus::Failed
            } else {
                AgentRecordStatus::Killed
            }
        );
        fixture.assert_children_gone();
    }
}

#[test]
fn codex_shim_death_and_max_duration_end_the_entire_execution() {
    let fixture = Fixture::start("hold", Some(Duration::from_secs(12)));
    fixture.evidence("ready.json");
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Killed);
    fixture.assert_children_gone();
    drop(fixture);
    let fixture = Fixture::start("stubborn", None);
    fixture.evidence("ready.json");
    let record = fixture.agent().execs.pop().unwrap();
    unsafe {
        libc::kill(record.shim_pid.unwrap() as i32, libc::SIGKILL);
    }
    fixture.assert_children_gone();
    assert_eq!(
        omt_exec::control::reconcile_on_startup(&fixture.ctx.runtime_dir),
        1
    );
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Failed);
}

#[test]
fn codex_successful_tui_exit_can_close_tcp_without_a_ws_close_frame() {
    let fixture = Fixture::start("abrupt_quit", None);
    fixture.evidence("ready.json");
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Exited);
    fixture.assert_children_gone();
}

#[test]
fn codex_review_zero_exit_requires_authenticated_connection() {
    let fixture = Fixture::start("unconnected_quit", None);
    assert_eq!(
        fixture.evidence("unconnected-quit.json")["connected"],
        false
    );
    fixture.evidence("server.json");
    fixture.evidence("tui.json");
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Failed);
    assert!(fixture
        .screen()
        .contains("Codex TUI 未建立已认证连接即退出"));
    fixture.assert_children_gone();
}

#[test]
fn codex_review_stalled_stdin_after_disconnect_has_bounded_failure() {
    let fixture = Fixture::start("stdin_stall", None);
    assert_eq!(fixture.evidence("server-stalled.json")["notReading"], true);
    assert_eq!(fixture.evidence("stdin-stall.json")["disconnected"], true);
    assert!(fixture.evidence("auth.json")["accepted"]
        .as_str()
        .unwrap()
        .contains("101"));
    fixture.evidence("server.json");
    fixture.evidence("tui.json");
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Failed);
    assert!(fixture.screen().contains("Codex app-server 输入持续阻塞"));
    fixture.assert_children_gone();
}

#[test]
fn codex_review_settings_save_before_supervisor_keeps_one_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::start("config_switch", None);
    assert_eq!(fixture.evidence("shell-waiting.json")["waiting"], true);
    let mut config = omt_harness::harness::load_configs(&fixture.ctx.runtime_dir)
        .remove("codex")
        .unwrap();
    let old_binary = match &config.binary {
        BinarySource::Manual { path } => path.clone(),
        _ => unreachable!(),
    };
    let new_binary = fixture.ctx.dir.path().join("second-codex");
    std::fs::write(
        &new_binary,
        format!(
            "#!/bin/sh\nexport OMT_U17_BINARY=second\nexec {} \"$@\"\n",
            quote(&old_binary)
        ),
    )
    .unwrap();
    std::fs::set_permissions(&new_binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    config.binary = BinarySource::Manual {
        path: new_binary.display().to_string(),
    };
    config.env.insert("OMT_U17_SNAPSHOT".into(), "new".into());
    config.env.insert("TERM".into(), "user-term".into());
    config.env.insert("COLORTERM".into(), "user-color".into());
    config.extra_args = vec!["-c".into(), "u17_snapshot=\"new\"".into()];
    omt_harness::harness::upsert_config(&fixture.ctx.runtime_dir, "codex", config).unwrap();
    std::fs::write(fixture.evidence.join("shell-release"), "").unwrap();
    fixture.evidence("ready.json");
    for name in ["server.json", "tui.json"] {
        let child = fixture.evidence(name);
        assert_eq!(child["binary"], "second");
        assert_eq!(child["config"]["u17_snapshot"], "new");
        assert_eq!(child["snapshot"], "new");
        assert_eq!(child["term"], "xterm-256color");
        assert_eq!(child["colorterm"], "truecolor");
    }
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Exited);
    fixture.assert_children_gone();
}

#[test]
fn codex_review_invalid_snapshot_fails_before_children_start() {
    for disabled in [true, false] {
        let fixture = Fixture::start("config_switch", None);
        fixture.evidence("shell-waiting.json");
        let mut config = omt_harness::harness::load_configs(&fixture.ctx.runtime_dir)
            .remove("codex")
            .unwrap();
        if disabled {
            config.enabled = false;
        } else {
            config.binary = BinarySource::Manual {
                path: fixture
                    .ctx
                    .dir
                    .path()
                    .join("missing-codex")
                    .display()
                    .to_string(),
            };
        }
        omt_harness::harness::upsert_config(&fixture.ctx.runtime_dir, "codex", config).unwrap();
        std::fs::write(fixture.evidence.join("shell-release"), "").unwrap();
        assert_eq!(fixture.terminal().status, AgentRecordStatus::Failed);
        assert!(fixture.screen().contains("Codex 启动配置不可用"));
        assert!(!fixture.evidence.join("server.json").exists());
        assert!(!fixture.evidence.join("tui.json").exists());
    }
}

#[test]
fn codex_review_shim_death_during_supervisor_shutdown_reaps_group() {
    let fixture = Fixture::start("shutdown_stubborn", None);
    fixture.evidence("ready.json");
    let exec = fixture.agent().execs.pop().unwrap();
    let tui_pid = fixture.evidence("tui.json")["pid"].as_i64().unwrap();
    let server_pid = fixture.evidence("server.json")["pid"].as_i64().unwrap();
    let grandchild_pid = fixture.evidence("grandchild.json")["pid"].as_i64().unwrap();
    let grandchild_identity =
        omt_exec::executor::process_start_identity(grandchild_pid as u32).unwrap();
    unsafe {
        libc::kill(exec.pid.unwrap() as i32, libc::SIGTERM);
    }
    // The TUI exiting while the stubborn backend remains alive establishes
    // that the supervisor already left its main loop and is draining children.
    let deadline = Instant::now() + Duration::from_secs(2);
    while pid_alive(tui_pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!pid_alive(tui_pid));
    assert!(pid_alive(server_pid));
    assert_eq!(
        fixture.evidence("backend-shutdown.json")["stdinClosed"],
        true
    );
    unsafe {
        libc::kill(exec.shim_pid.unwrap() as i32, libc::SIGKILL);
    }
    let deadline = Instant::now() + Duration::from_secs(6);
    while pid_alive(grandchild_pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let survived = pid_alive(grandchild_pid);
    // Keep red runs from leaking the deliberately stubborn fake child.
    if survived
        && omt_exec::executor::process_start_identity(grandchild_pid as u32)
            .ok()
            .as_ref()
            == Some(&grandchild_identity)
    {
        unsafe {
            libc::kill(grandchild_pid as i32, libc::SIGKILL);
        }
    }
    assert!(
        !survived,
        "grandchild survived shim death during supervisor shutdown"
    );
    fixture.assert_children_gone();
}
