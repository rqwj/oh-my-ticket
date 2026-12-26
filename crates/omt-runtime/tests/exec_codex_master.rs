//! Real CLI/shim/supervisor with fake Codex and worker harnesses.

#[test]
fn codex_auxiliary_mcp_disables_preserve_cli_transport_and_primary_reference() {
    let fixture = Fixture::start("u18_aux_mcp_config", None);
    assert_eq!(fixture.evidence("aux-mcp-result.json")["success"], true);
    let config = fixture.evidence("aux-mcp-config.json");
    assert!(config.get("mcp_servers").is_none());
    assert_eq!(config["mcp_servers.omt-exec.enabled"], false);
    assert_eq!(config["mcp_servers.other.enabled"], false);
    assert_eq!(config["model_reasoning_effort"], "low");
    let record = fixture.agent();
    assert_eq!(
        record.execs.last().unwrap().harness_session_ref.as_deref(),
        fixture.evidence("ready.json")["reference"].as_str()
    );
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Exited);
    fixture.assert_children_gone();
}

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
            "CLAUDE_CODE_MESSAGING_TOKEN",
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
        let worker_harness = if matches!(mode, "u18_worker" | "u18_scope") {
            Some("pi")
        } else {
            mode.strip_prefix("u19_")
        };
        ctx.home = ctx.dir.path().join(if worker_harness.is_some() {
            "workspace/.omt"
        } else {
            "home"
        });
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
            // evidence() parses the first readable file. Publish it atomically
            // so a poll between shell redirection and printf cannot see EOF.
            let ready = quote(evidence.join("shell-waiting.json").to_str().unwrap());
            let release = quote(evidence.join("shell-release").to_str().unwrap());
            std::fs::write(
                &shell,
                format!(
                    r#"#!/bin/sh
set -e
ready={ready}
printf '{{"waiting":true}}' > "$ready.tmp"
/bin/mv "$ready.tmp" "$ready"
while [ ! -f {release} ]; do sleep .02; done
exec /bin/sh "$@"
"#
                ),
            )
            .unwrap();
            std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::env::set_var("SHELL", shell);
        }
        let daemon = common::DaemonProcess::spawn(&ctx, &["--home", ctx.home_str()]);
        assert!(common::wait_for_descriptor(&ctx.runtime_dir, Duration::from_secs(10)).is_some());
        if let Some(harness) = worker_harness {
            let worker = ctx.dir.path().join(format!("fake-{harness}"));
            let body = if mode == "u18_worker" {
                "#!/bin/sh\nexec sleep 120\n".into()
            } else {
                format!(
                    "#!/bin/sh\nexec {} {} worker {} \"$@\"\n",
                    quote(&python),
                    quote(script.to_str().unwrap()),
                    quote(if mode == "u18_scope" {
                        "pi_wait"
                    } else {
                        harness
                    })
                )
            };
            std::fs::write(&worker, body).unwrap();
            std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
            omt_harness::harness::upsert_config(
                &ctx.runtime_dir,
                harness,
                HarnessUserConfig {
                    enabled: true,
                    binary: BinarySource::Manual {
                        path: worker.display().to_string(),
                    },
                    extra_args: vec![],
                    env: Default::default(),
                },
            )
            .unwrap();
            std::fs::create_dir_all(ctx.runtime_dir.join("exec")).unwrap();
            std::fs::write(
                ctx.runtime_dir.join("exec/desktop.json"),
                r#"{"terminalMasterDispatch":true}"#,
            )
            .unwrap();
            omt_exec::rail::save(&ctx.runtime_dir, std::slice::from_ref(&ctx.home)).unwrap();
            let mut parent = String::new();
            for kind in ["epic", "story", "ticket"] {
                let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_omt"));
                command.args([
                    "--runtime-dir",
                    ctx.runtime_dir_str(),
                    "--home",
                    ctx.home_str(),
                    "create",
                    "--type",
                    kind,
                    "--title",
                    "Codex worker lifecycle",
                ]);
                if !parent.is_empty() {
                    command.args(["--parent", &parent]);
                }
                let result = command.output().unwrap();
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
                parent = serde_json::from_slice::<Value>(&result.stdout).unwrap()["node"]["nodeId"]
                    .as_str()
                    .unwrap()
                    .to_string();
            }
            let descriptor = common::Descriptor::read(&ctx.runtime_dir).unwrap();
            let mut client = common::TestClient::connect(&descriptor.endpoint).unwrap();
            let response = client
                .call(
                    "handshake/request",
                    json!({"protocolVersion":"1.0","client":{"kind":"cli","name":"u18-test"}}),
                )
                .unwrap();
            std::fs::write(
                evidence.join(if mode == "u18_worker" {
                    "worker-task.json"
                } else {
                    "matrix-task.json"
                }),
                json!({"homeId":response["homes"][0]["homeId"],"nodeId":parent,"harness":harness})
                    .to_string(),
            )
            .unwrap();
        }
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
            if let Ok(error) = std::fs::read_to_string(self.evidence.join("matrix-error.json")) {
                panic!("{}: {error}", self.mode);
            }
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
        let current = self
            .agent()
            .last_exec_id
            .unwrap_or_else(|| self.outcome.exec_id.clone());
        let _ = omt_exec::control::stop_exec(&self.ctx.runtime_dir, &current);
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
        if let Ok(text) = std::fs::read_to_string(self.evidence.join("worker-result.json")) {
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                if let Some(id) = value["execId"].as_str() {
                    let _ = omt_exec::control::stop_exec(&self.ctx.runtime_dir, id);
                }
            }
        }
        self.daemon.take();
    }
}

#[test]
fn codex_current_reference_is_observed_before_any_turn() {
    let fixture = Fixture::start("normal", None);
    fixture.evidence("ready.json");
    let agent = fixture.terminal();
    assert_eq!(
        agent.execs.last().unwrap().harness_session_ref.as_deref(),
        Some("do-not-persist-u17")
    );
    let state = serde_json::to_value(agent.execs.last().unwrap()).unwrap();
    assert_eq!(state["codexSession"]["selection"], "selected");
    assert_eq!(state["codexSession"]["persistence"], "unverified");
    // The generic hook route must never be able to forge Codex protocol state.
    assert!(omt_exec::agents::set_harness_session_ref(
        &fixture.ctx.runtime_dir,
        "h_test",
        &agent.id,
        &fixture.outcome.exec_id,
        "forged-hook-reference"
    )
    .is_err());
}

fn resume(fixture: &Fixture) -> Result<omt_exec::executor::ExecStartOutcome, String> {
    let agent = fixture.agent();
    omt_exec::launch::resume_terminal(
        &|_, _| Ok(json!({})),
        &fixture.ctx.runtime_dir,
        Path::new(env!("CARGO_BIN_EXE_omt")),
        "h_test",
        &fixture.ctx.home,
        &agent.id,
        agent.last_exec_id.as_deref().unwrap(),
        80,
        24,
        None,
    )
}

#[test]
fn codex_exact_current_thread_resumes_twice_and_old_shim_is_dead() {
    let fixture = Fixture::start("u18_saved", None);
    let first_ref = fixture.evidence("ready.json")["reference"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(fixture.evidence.join("switch"), "").unwrap();
    let reference = fixture.evidence("switched.json")["reference"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(first_ref, reference);
    let mut children = Vec::new();
    for (id, parent) in [
        ("own-child", Some(fixture.outcome.agent_id.clone())),
        ("other-child", None),
    ] {
        let child = omt_exec::agents::register_agent(
            &fixture.ctx.runtime_dir,
            "h_test",
            "pi",
            omt_exec::agents::NewExec {
                exec_id: id.into(),
                node_id: None,
                run_id: None,
                binary_path: None,
                binary_args: vec![],
                model: None,
                launched_by: None,
                parent: parent.map(|agent_id| omt_exec::agents::AgentParent {
                    home_id: "h_test".into(),
                    agent_id,
                }),
                mode: omt_exec::agents::ExecMode::Headless,
                role: ExecRole::Worker,
            },
        )
        .unwrap();
        omt_exec::agents::update_agent_status(
            &fixture.ctx.runtime_dir,
            "h_test",
            &child.id,
            AgentRecordStatus::Exited,
            omt_exec::agents::AgentAttachment::None,
        )
        .unwrap();
        children.push(child);
    }
    std::fs::write(
        fixture.evidence.join("children.json"),
        json!({"own":"own-child","other":"other-child"}).to_string(),
    )
    .unwrap();
    for iteration in 1..=2 {
        let before = fixture.agent();
        let old = before.execs.last().unwrap().clone();
        std::fs::remove_file(fixture.evidence.join("ready.json")).unwrap();
        let outcome = resume(&fixture).unwrap();
        assert_eq!(outcome.agent_id, before.id);
        assert_ne!(outcome.exec_id, old.exec_id);
        assert!(!omt_exec::control::shim_alive(&old));
        assert_eq!(fixture.evidence("ready.json")["reference"], reference);
        let current = fixture.agent();
        assert_eq!(current.execs.len(), iteration + 1);
        assert_eq!(current.execs.last().unwrap().role, ExecRole::Master);
        assert_eq!(
            current.execs.last().unwrap().harness_session_ref.as_deref(),
            Some(reference.as_str())
        );
        assert_eq!(
            fixture.evidence("probe.json")["calls"],
            json!(["initialize", "initialized", "thread/read"])
        );
        let checks = fixture.evidence(&format!("children-{}.json", outcome.exec_id));
        assert_ne!(checks["3"]["result"]["isError"], true, "{checks}");
        assert_ne!(checks["4"]["result"]["isError"], true, "{checks}");
        assert_eq!(checks["5"]["result"]["isError"], true, "{checks}");
        assert!(
            checks["5"].to_string().contains("POLICY_DENIED")
                && checks["5"]
                    .to_string()
                    .contains("只能停止自己派出的子 agent"),
            "{checks}"
        );
        assert_ne!(checks["6"]["result"]["isError"], true, "{checks}");
        assert_eq!(
            omt_exec::agents::get_agent(&fixture.ctx.runtime_dir, "h_test", &children[0].id)
                .unwrap()
                .unwrap()
                .parent,
            children[0].parent
        );
    }
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Exited);
}

#[test]
fn codex_auxiliary_contradiction_fails_before_exact_resume_or_turn_side_effects() {
    let fixture = Fixture::start("u18_saved", None);
    fixture.evidence("ready.json");
    std::fs::write(fixture.evidence.join("aux-contradiction"), "").unwrap();
    let outcome = resume(&fixture).unwrap();
    assert_ne!(outcome.exec_id, fixture.outcome.exec_id);
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Failed);
    assert_eq!(
        fixture.evidence("aux-contradiction-sent.json")["ephemeral"],
        false
    );
    assert!(!fixture
        .evidence
        .join("aux-contradiction-accepted.json")
        .exists());
    assert!(!fixture.evidence.join("aux-primary-turn.json").exists());
}

#[test]
fn codex_auxiliary_capacity_reuses_closed_slots_and_preserves_primary_bridge() {
    let fixture = Fixture::start("u18_aux_lifecycle", None);
    let evidence = fixture.evidence("aux-lifecycle.json");
    assert_eq!(
        evidence,
        json!({"reused":70,"active":64,"locallyRejected":true})
    );
    assert!(!fixture
        .evidence
        .join("aux-overflow-forwarded.json")
        .exists());
    assert_eq!(fixture.evidence("aux-primary-turn.json")["forwarded"], true);
    let reference = fixture.evidence("ready.json")["reference"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        fixture
            .agent()
            .execs
            .last()
            .unwrap()
            .harness_session_ref
            .as_deref(),
        Some(reference.as_str())
    );
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Exited);
}

#[test]
fn codex_probe_strips_configured_only_host_identity_and_preserves_provider_auth() {
    let fixture = Fixture::start("u18_saved", None);
    fixture.evidence("ready.json");
    // U18/评审#6：两个宿主标记仅来自配置，证据只保留布尔值。
    for key in ["CODEX_THREAD_ID", "CLAUDE_CODE_MESSAGING_TOKEN"] {
        std::env::remove_var(key);
        assert!(std::env::var_os(key).is_none());
    }
    let mut config = omt_harness::harness::load_configs(&fixture.ctx.runtime_dir)
        .remove("codex")
        .unwrap();
    for (key, value) in [
        ("CODEX_THREAD_ID", "fake-configured-thread"),
        (
            "CLAUDE_CODE_MESSAGING_TOKEN",
            "fake-configured-message-token",
        ),
        ("OPENAI_API_KEY", "fake-provider-auth"),
    ] {
        config.env.insert(key.into(), value.into());
    }
    omt_harness::harness::upsert_config(&fixture.ctx.runtime_dir, "codex", config).unwrap();
    std::fs::remove_file(fixture.evidence.join("ready.json")).unwrap();
    resume(&fixture).unwrap();
    fixture.evidence("ready.json");
    let probe = fixture.evidence("probe.json");
    assert_eq!(probe["hostThread"], false);
    assert_eq!(probe["hostMessaging"], false);
    assert_eq!(probe["providerAuth"], true);
    assert_eq!(probe["worker"], false);
    assert_eq!(probe["master"], false);
    assert_eq!(probe["token"], false);
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Exited);
}

#[test]
fn codex_empty_or_unavailable_thread_preserves_live_exec_and_can_retry() {
    let fixture = Fixture::start("u18_empty", None);
    let reference = fixture.evidence("ready.json")["reference"]
        .as_str()
        .unwrap()
        .to_string();
    let before = fixture.agent();
    let error = resume(&fixture).unwrap_err();
    assert!(error.contains("尚未保存"), "{error}");
    let after = fixture.agent();
    assert_eq!(before.execs.len(), after.execs.len());
    assert!(omt_exec::control::shim_alive(after.execs.last().unwrap()));
    assert_eq!(
        after.execs.last().unwrap().harness_session_ref,
        before.execs.last().unwrap().harness_session_ref
    );
    assert!(!error.contains("SECRET_PROVIDER_ERROR"));
    let probe = fixture.evidence("probe.json");
    assert_eq!(probe["worker"], false);
    assert_eq!(probe["master"], false);
    assert_eq!(probe["token"], false);
    assert!(!pid_alive(probe["pid"].as_i64().unwrap()));
    // Persistence can change later; a failed probe must not permanently disable retry.
    std::fs::write(
        fixture.evidence.join("saved.json"),
        json!([reference]).to_string(),
    )
    .unwrap();
    std::fs::remove_file(fixture.evidence.join("ready.json")).unwrap();
    resume(&fixture).unwrap();
    fixture.evidence("ready.json");
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    fixture.terminal();
}

#[test]
fn codex_resume_can_retry_exact_target_after_tui_fails_before_connecting() {
    let fixture = Fixture::start("u18_saved", None);
    let reference = fixture.evidence("ready.json")["reference"].clone();
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Exited);
    std::fs::remove_file(fixture.evidence.join("quit")).unwrap();
    std::fs::write(fixture.evidence.join("resume-unconnected"), "").unwrap();
    resume(&fixture).unwrap();
    let failed = fixture.terminal();
    assert_eq!(failed.status, AgentRecordStatus::Failed);
    assert!(failed.execs.last().unwrap().harness_session_ref.is_none());
    let failed_exec = failed.execs.last().unwrap();
    assert_eq!(
        failed_exec.codex_session.as_ref().unwrap().selection,
        omt_exec::codex_session::Selection::Unknown
    );
    let dir = omt_exec::layout::agent_dir(&fixture.ctx.runtime_dir, "h_test", &failed.id).unwrap();
    let spec_path =
        omt_exec::layout::exec_file(&dir, &failed_exec.exec_id, omt_exec::layout::ExecFile::Spec);
    let mut spec = omt_exec::spec::LaunchSpec::read(&spec_path).unwrap();
    let target = spec.resume_session.clone();
    spec.resume_session = Some("unconfirmed-other-thread".into());
    spec.write(&spec_path).unwrap();
    assert!(
        resume(&fixture).is_err(),
        "must not fall back to older references for an unconfirmed target"
    );
    spec.resume_session = target;
    spec.write(&spec_path).unwrap();
    std::fs::write(fixture.evidence.join("probe-fail"), "").unwrap();
    assert!(resume(&fixture).is_err());
    let rejected = fixture.agent();
    let session = rejected
        .execs
        .last()
        .unwrap()
        .codex_session
        .as_ref()
        .unwrap();
    assert_eq!(
        session.persistence,
        omt_exec::codex_session::Persistence::Unavailable
    );
    assert_eq!(session.diagnostic.as_deref(), Some("preflightFailed"));
    std::fs::remove_file(fixture.evidence.join("probe-fail")).unwrap();
    std::fs::remove_file(fixture.evidence.join("resume-unconnected")).unwrap();
    std::fs::remove_file(fixture.evidence.join("ready.json")).unwrap();
    resume(&fixture).expect("a pre-connection failure must retain the exact resume target");
    assert_eq!(fixture.evidence("ready.json")["reference"], reference);
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Exited);
}

#[test]
fn codex_resume_error_is_failed_even_when_native_tui_exits_zero() {
    let fixture = Fixture::start("u18_saved", None);
    fixture.evidence("ready.json");
    std::fs::write(fixture.evidence.join("resume-fail"), "").unwrap();
    let outcome = resume(&fixture).unwrap();
    assert_ne!(outcome.exec_id, fixture.outcome.exec_id);
    let agent = fixture.terminal();
    assert_eq!(agent.status, AgentRecordStatus::Failed, "{agent:?}");
    assert_eq!(
        agent
            .execs
            .last()
            .unwrap()
            .codex_session
            .as_ref()
            .unwrap()
            .diagnostic
            .as_deref(),
        Some("selectionFailed")
    );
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
    assert_eq!(tui["config"]["check_for_update_on_startup"], false);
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
    assert_eq!(
        agent.execs.last().unwrap().harness_session_ref.as_deref(),
        Some("do-not-persist-u17")
    );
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
fn codex_reconciled_shim_loss_resumes_saved_thread_and_accepts_new_selection() {
    let fixture = Fixture::start("u18_saved", None);
    let ready = fixture.evidence("ready.json");
    let reference = ready["reference"].as_str().unwrap();
    let old = fixture.agent().execs.pop().unwrap();
    assert!(omt_exec::control::shim_alive(&old));
    assert_eq!(
        unsafe { libc::kill(old.shim_pid.unwrap() as i32, libc::SIGKILL) },
        0
    );
    fixture.assert_children_gone();
    // Simulate reopening after the supervisor's parent-death cleanup. Reconcile
    // distinguishes this case from a surviving orphan that needs explicit handling.
    let deadline = Instant::now() + Duration::from_secs(6);
    while omt_exec::control::shim_alive(&old)
        || omt_exec::control::identity_alive(old.pid, old.process_start_id.as_deref())
    {
        assert!(
            Instant::now() < deadline,
            "old execution survived shim loss"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        omt_exec::control::reconcile_on_startup(&fixture.ctx.runtime_dir),
        1
    );
    let reconciled = fixture.agent();
    assert_eq!(reconciled.status, AgentRecordStatus::Failed);
    assert_eq!(
        reconciled.attachment,
        omt_exec::agents::AgentAttachment::None
    );
    assert_eq!(
        reconciled
            .execs
            .last()
            .unwrap()
            .harness_session_ref
            .as_deref(),
        Some(reference)
    );

    std::fs::remove_file(fixture.evidence.join("ready.json")).unwrap();
    let recovered = resume(&fixture).unwrap();
    assert_eq!(recovered.agent_id, reconciled.id);
    assert_ne!(recovered.exec_id, old.exec_id);
    assert_eq!(fixture.evidence("ready.json")["reference"], reference);
    let current = fixture.agent();
    assert_eq!(current.execs.len(), 2);
    let live = current.execs.last().unwrap();
    assert_eq!(live.exec_id, recovered.exec_id);
    assert_eq!(live.harness_session_ref.as_deref(), Some(reference));
    assert!(omt_exec::control::shim_alive(live));
    std::fs::write(fixture.evidence.join("switch"), "").unwrap();
    let switched = fixture.evidence("switched.json");
    assert_ne!(switched["reference"], reference);
    assert_eq!(
        fixture
            .agent()
            .execs
            .last()
            .unwrap()
            .harness_session_ref
            .as_deref(),
        switched["reference"].as_str()
    );
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    assert_eq!(fixture.terminal().status, AgentRecordStatus::Exited);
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

#[test]
fn codex_two_masters_in_one_workspace_keep_independent_references() {
    let fixture = Fixture::start("u18_saved", None);
    let first = fixture.evidence("ready.json")["reference"].clone();
    let second_evidence = fixture.ctx.dir.path().join("second-evidence");
    std::fs::create_dir_all(&second_evidence).unwrap();
    let mut config = omt_harness::harness::load_configs(&fixture.ctx.runtime_dir)
        .remove("codex")
        .unwrap();
    config.env.insert(
        "OMT_U17_EVIDENCE".into(),
        second_evidence.display().to_string(),
    );
    omt_harness::harness::upsert_config(&fixture.ctx.runtime_dir, "codex", config).unwrap();
    let second = omt_exec::launch::start(
        &|_, _| Ok(json!({})),
        &omt_exec::launch::LaunchRequest {
            runtime_dir: &fixture.ctx.runtime_dir,
            omt_bin: Path::new(env!("CARGO_BIN_EXE_omt")),
            home_id: "h_test",
            home_path: &fixture.ctx.home,
            target: omt_exec::executor::LaunchTarget::Workspace,
            origin: omt_exec::policy::LaunchOrigin::Desktop,
            harness: "codex",
            unattended: false,
            model: None,
            resume_session: None,
            target_agent_id: None,
            parent: None,
            max_duration: None,
            mode: omt_exec::spec::LaunchMode::Interactive { cols: 80, rows: 24 },
            role: ExecRole::Master,
            master_dispatch: false,
        },
    )
    .unwrap();
    struct Stop<'a>(&'a Path, String);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = omt_exec::control::stop_exec(self.0, &self.1);
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline
                && omt_exec::control::find_exec(self.0, &self.1)
                    .ok()
                    .flatten()
                    .is_some_and(|e| omt_exec::control::shim_alive(&e.exec))
            {
                std::thread::sleep(Duration::from_millis(30));
            }
        }
    }
    let _stop = Stop(&fixture.ctx.runtime_dir, second.exec_id.clone());
    let deadline = Instant::now() + Duration::from_secs(30);
    while !second_evidence.join("ready.json").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(30));
    }
    let a = fixture.agent();
    let b = omt_exec::agents::get_agent(&fixture.ctx.runtime_dir, "h_test", &second.agent_id)
        .unwrap()
        .unwrap();
    assert_ne!(a.id, b.id);
    assert_ne!(a.last_exec_id, b.last_exec_id);
    assert_ne!(
        a.execs.last().unwrap().harness_session_ref,
        b.execs.last().unwrap().harness_session_ref
    );
    assert_eq!(
        serde_json::to_value(&a.execs.last().unwrap().harness_session_ref).unwrap(),
        first
    );
    assert!(omt_exec::control::shim_alive(a.execs.last().unwrap()));
    assert!(omt_exec::control::shim_alive(b.execs.last().unwrap()));
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    fixture.terminal();
}

#[test]
fn codex_foreign_master_mcp_stop_preserves_live_claimed_worker() {
    fn request(root: &Path, label: &str, calls: Value) -> Value {
        let pending = root.join("scope-request.tmp");
        std::fs::write(&pending, json!({"label":label,"calls":calls}).to_string()).unwrap();
        std::fs::rename(pending, root.join("scope-request.json")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(error) = std::fs::read_to_string(root.join("matrix-error.json")) {
                panic!("scripted MCP failed: {error}");
            }
            if let Ok(text) = std::fs::read_to_string(root.join(format!("scope-{label}.json"))) {
                return serde_json::from_str(&text).unwrap();
            }
            assert!(Instant::now() < deadline, "missing MCP response: {label}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    fn result(batch: &Value, index: usize) -> Value {
        let raw = &batch["results"][index];
        assert_eq!(raw["isError"], false, "MCP call {index} failed: {raw}");
        serde_json::from_str(raw["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    struct Stop<'a>(&'a Path, String);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = omt_exec::control::stop_exec(self.0, &self.1);
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline
                && omt_exec::control::find_exec(self.0, &self.1)
                    .ok()
                    .flatten()
                    .is_some_and(|e| omt_exec::control::shim_alive(&e.exec))
            {
                std::thread::sleep(Duration::from_millis(30));
            }
        }
    }

    // Only the model/TUI and Pi are stand-ins. Both masters, their injected
    // MCP processes, the worker claim, daemon and detached shims are real.
    let fixture = Fixture::start("u18_scope", None);
    fixture.evidence("ready.json");
    let task = fixture.evidence("matrix-task.json");
    let started = request(
        &fixture.evidence,
        "start",
        json!([{"tool":"exec__start","arguments":task}]),
    );
    let worker = result(&started, 0);
    // Reuse the fixture's panic-safe worker cleanup before any later assertion.
    std::fs::write(
        fixture.evidence.join("worker-result.json"),
        worker.to_string(),
    )
    .unwrap();
    let target = json!({"execId":worker["execId"]});
    let run_target = json!({"homeId":task["homeId"],"runId":worker["runId"]});
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut attempt = 0;
    loop {
        let observed = request(
            &fixture.evidence,
            &format!("claim-{attempt}"),
            json!([{"tool":"run__get","arguments":run_target}]),
        );
        if result(&observed, 0)["items"][0]["state"] == "running" {
            break;
        }
        assert!(Instant::now() < deadline, "Pi did not claim the run item");
        attempt += 1;
        std::thread::sleep(Duration::from_millis(50));
    }

    let second_root = fixture.ctx.dir.path().join("scope-second");
    std::fs::create_dir_all(&second_root).unwrap();
    let mut config = omt_harness::harness::load_configs(&fixture.ctx.runtime_dir)
        .remove("codex")
        .unwrap();
    config
        .env
        .insert("OMT_U17_EVIDENCE".into(), second_root.display().to_string());
    omt_harness::harness::upsert_config(&fixture.ctx.runtime_dir, "codex", config).unwrap();
    let second = omt_exec::launch::start(
        &|_, _| Ok(json!({})),
        &omt_exec::launch::LaunchRequest {
            runtime_dir: &fixture.ctx.runtime_dir,
            omt_bin: Path::new(env!("CARGO_BIN_EXE_omt")),
            home_id: "h_test",
            home_path: &fixture.ctx.home,
            target: omt_exec::executor::LaunchTarget::Workspace,
            origin: omt_exec::policy::LaunchOrigin::Desktop,
            harness: "codex",
            unattended: false,
            model: None,
            resume_session: None,
            target_agent_id: None,
            parent: None,
            max_duration: Some(Duration::from_secs(120)),
            mode: omt_exec::spec::LaunchMode::Interactive { cols: 80, rows: 24 },
            role: ExecRole::Master,
            master_dispatch: false,
        },
    )
    .unwrap();
    let _second_stop = Stop(&fixture.ctx.runtime_dir, second.exec_id.clone());
    let deadline = Instant::now() + Duration::from_secs(30);
    while !second_root.join("ready.json").exists() {
        assert!(Instant::now() < deadline, "second master did not start");
        std::thread::sleep(Duration::from_millis(30));
    }
    let other = omt_exec::agents::get_agent(&fixture.ctx.runtime_dir, "h_test", &second.agent_id)
        .unwrap()
        .unwrap();
    assert_ne!(other.id, fixture.agent().id);
    assert_ne!(
        other.execs.last().unwrap().harness_session_ref,
        fixture.agent().execs.last().unwrap().harness_session_ref
    );

    let checked = request(
        &second_root,
        "deny",
        json!([
            {"tool":"exec__status","arguments":target},
            {"tool":"run__get","arguments":run_target},
            {"tool":"exec__stop","arguments":target},
            {"tool":"exec__status","arguments":target},
            {"tool":"run__get","arguments":run_target}
        ]),
    );
    assert_eq!(
        checked["master"],
        format!("h_test/{}/{}", second.agent_id, second.exec_id)
    );
    let denied = &checked["results"][2];
    assert_eq!(denied["isError"], true);
    let message = denied["content"][0]["text"].as_str().unwrap();
    // This precise refusal is reached only after per-call master identity and
    // nearest-shim ancestry validation, rather than a nestedDispatch failure.
    assert!(message.starts_with("POLICY_DENIED:"), "{message}");
    assert!(message.contains("只能停止自己派出的子 agent"), "{message}");
    let expected_parent = json!({"homeId":"h_test","agentId":fixture.outcome.agent_id});
    for index in [0, 3] {
        let status = result(&checked, index);
        assert_eq!(status["agent"]["status"], "running");
        assert_eq!(status["active"], true);
        assert_eq!(status["agent"]["parent"], expected_parent);
        assert_eq!(status["exec"]["killReason"], Value::Null);
    }
    let before = result(&checked, 1);
    let after = result(&checked, 4);
    assert_eq!(before["run"]["status"], "running");
    assert_eq!(after["run"]["status"], "running");
    assert_eq!(before["items"][0]["state"], "running");
    assert_eq!(after["items"][0]["state"], "running");
    assert!(
        before["items"] == after["items"],
        "denied stop changed the claim"
    );
    assert!(omt_exec::control::shim_alive(
        fixture.agent().execs.last().unwrap()
    ));
    assert!(omt_exec::control::shim_alive(other.execs.last().unwrap()));

    let stopped = request(
        &fixture.evidence,
        "owned-stop",
        json!([{"tool":"exec__stop","arguments":target}]),
    );
    assert_eq!(
        result(&stopped, 0),
        json!({"execId":worker["execId"],"stopped":true})
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut attempt = 0;
    loop {
        let settled = request(
            &fixture.evidence,
            &format!("settled-{attempt}"),
            json!([
                {"tool":"exec__status","arguments":target},
                {"tool":"run__get","arguments":run_target}
            ]),
        );
        let status = result(&settled, 0);
        let run = result(&settled, 1);
        if status["active"] == false && run["items"][0]["state"] == "pending" {
            assert_eq!(status["agent"]["status"], "killed");
            assert_eq!(status["exec"]["killReason"], "user");
            assert_eq!(status["agent"]["parent"], expected_parent);
            assert_eq!(run["run"]["status"], "running");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "owned stop did not release the item"
        );
        attempt += 1;
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(omt_exec::control::shim_alive(
        fixture.agent().execs.last().unwrap()
    ));
    assert!(omt_exec::control::shim_alive(other.execs.last().unwrap()));
    eprintln!(
        "U19_STOP_SCOPE {}",
        json!({
            "transport":"real MCP/daemon/shim", "harnesses":"local fixtures",
            "differentMasters":true,"differentReferences":true,
            "foreignStop":{"isError":true,"message":message},
            "workerBefore":"running","workerAfterDeniedStop":"running",
            "claimUnchanged":true,"parentUnchanged":true,"mastersSurvived":true,
            "ownedStop":{"stopped":true,"status":"killed","active":false,
                "killReason":"user","runStatus":"running","itemState":"pending"}
        })
    );
    std::fs::write(second_root.join("quit"), "").unwrap();
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    fixture.terminal();
    fixture.assert_children_gone();
}

#[test]
fn codex_master_mcp_dispatches_supported_worker_matrix() {
    for (harness, expected_status) in [
        ("claude", "exited"),
        ("pi", "failed"),
        ("omp", "failed"),
        ("opencode", "killed"),
    ] {
        let fixture = Fixture::start(&format!("u19_{harness}"), None);
        let result = fixture.evidence("matrix-result.json");
        let worker = fixture.evidence("worker-result.json");
        let task = fixture.evidence("matrix-task.json");
        let status = &result["status"];
        let exec = &status["exec"];
        assert_eq!(result["discovered"]["state"], "ready", "{harness}");
        assert_eq!(result["discovered"]["enabled"], true);
        let models = &result["models"];
        match harness {
            "claude" => assert_eq!(models, &json!([])),
            "omp" => assert_eq!(models[0]["id"], "test-model"),
            _ => assert_eq!(models[0]["id"], "fixture/test-model"),
        }
        assert_eq!(result["policy"]["allowFromMcp"], false);
        assert_eq!(status["homeId"], task["homeId"]);
        assert_eq!(status["agent"]["id"], worker["agentId"]);
        assert_eq!(status["agent"]["harness"], harness);
        assert_eq!(
            status["agent"]["parent"],
            json!({"homeId":"h_test","agentId":fixture.outcome.agent_id})
        );
        assert_eq!(exec["role"], "worker");
        assert_eq!(exec["mode"], "headless");
        assert_eq!(exec["nodeId"], task["nodeId"]);
        assert_eq!(exec["runId"], worker["runId"]);
        assert_eq!(exec["execId"], worker["execId"]);
        assert_eq!(result["listed"]["agentId"], worker["agentId"]);
        assert_eq!(result["listed"]["launchedBy"], "mcp");
        assert_eq!(
            status["agent"]["status"], expected_status,
            "{harness}: {status}"
        );
        let run = &result["run"];
        assert_eq!(run["items"][0]["nodeId"], task["nodeId"]);
        if harness == "claude" {
            assert_eq!(run["run"]["status"], "completed");
            assert_eq!(run["items"][0]["state"], "done");
            assert!(result["tail"]["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["kind"] == "assistant_text"
                    && event["text"] == "U19 completed ticket"));
        } else {
            assert_eq!(run["run"]["status"], "running");
            assert_eq!(run["items"][0]["state"], "pending");
            match harness {
                "pi" => assert!(exec["failureDetail"]
                    .as_str()
                    .unwrap()
                    .contains("U19 simulated provider failure")),
                "omp" => assert!(exec["failureDetail"]
                    .as_str()
                    .unwrap()
                    .contains("未认领任何项即退出")),
                _ => {
                    assert_eq!(
                        result["stop"],
                        json!({"execId":worker["execId"],"stopped":true})
                    );
                    assert_eq!(exec["killReason"], "user");
                    assert_eq!(result["afterCancel"], "canceled");
                }
            }
        }
        assert_eq!(fixture.terminal().status, AgentRecordStatus::Exited);
    }
}

#[test]
fn codex_dispatched_real_fake_worker_survives_two_resumes_and_owned_stop() {
    let fixture = Fixture::start("u18_worker", None);
    fixture.evidence("ready.json");
    let worker = fixture.evidence("worker-result.json");
    let exec_id = worker["execId"].as_str().unwrap();
    let initial = omt_exec::control::find_exec(&fixture.ctx.runtime_dir, exec_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        initial.agent.parent,
        Some(omt_exec::agents::AgentParent {
            home_id: "h_test".into(),
            agent_id: fixture.outcome.agent_id.clone()
        })
    );
    assert!(omt_exec::control::shim_alive(&initial.exec));
    // Drop the UI-side socket and reconnect to the same running master while
    // its detached worker is alive, before any resume creates a new exec.
    let attach = || {
        use omt_exec::pty_proto::{self, FrameType, HelloClient};
        use std::os::unix::net::UnixStream;
        let path =
            omt_exec::pty_host::socket_path(&fixture.ctx.runtime_dir, &fixture.outcome.exec_id);
        let mut stream = UnixStream::connect(path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let hello = HelloClient {
            proto: pty_proto::PROTO_VERSION,
            last_offset: 0,
            cols: 80,
            rows: 24,
        };
        pty_proto::write_frame(
            &mut stream,
            FrameType::Hello,
            &pty_proto::encode_hello_client(&hello),
        )
        .unwrap();
        let (kind, reply) = pty_proto::read_frame(&mut stream).unwrap().unwrap();
        assert_eq!(kind, FrameType::Hello);
        assert_eq!(
            pty_proto::decode_hello_server(&reply).unwrap().exec_id,
            fixture.outcome.exec_id
        );
        stream
    };
    drop(attach());
    assert!(omt_exec::control::shim_alive(
        fixture.agent().execs.last().unwrap()
    ));
    assert!(omt_exec::control::shim_alive(&initial.exec));
    drop(attach());
    for iteration in 1..=2 {
        if iteration == 2 {
            std::fs::write(fixture.evidence.join("stop-worker"), "").unwrap();
        }
        std::fs::remove_file(fixture.evidence.join("ready.json")).unwrap();
        let resumed = resume(&fixture).unwrap();
        fixture.evidence("ready.json");
        let checks = fixture.evidence(&format!("worker-check-{}.json", resumed.exec_id));
        assert_ne!(checks["8"]["result"]["isError"], true, "{checks}");
        assert_ne!(checks["9"]["result"]["isError"], true, "{checks}");
        let current = omt_exec::control::find_exec(&fixture.ctx.runtime_dir, exec_id)
            .unwrap()
            .unwrap();
        assert_eq!(current.agent.id, initial.agent.id);
        assert_eq!(current.agent.parent, initial.agent.parent);
        if iteration == 1 {
            assert!(omt_exec::control::shim_alive(&current.exec));
        } else {
            assert_ne!(checks["10"]["result"]["isError"], true, "{checks}");
        }
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let current = omt_exec::control::find_exec(&fixture.ctx.runtime_dir, exec_id)
            .unwrap()
            .unwrap();
        if !omt_exec::control::shim_alive(&current.exec) {
            assert_eq!(current.agent.status, AgentRecordStatus::Killed);
            break;
        }
        assert!(Instant::now() < deadline, "worker did not stop");
        std::thread::sleep(Duration::from_millis(30));
    }
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    fixture.terminal();
}

#[test]
fn codex_missing_mismatched_ephemeral_and_timed_out_preflight_preserve_live_exec() {
    let fixture = Fixture::start("u18_saved", None);
    fixture.evidence("ready.json");
    let initial = fixture.agent();
    let original = initial.execs.last().unwrap();
    omt_exec::agents::update_exec(
        &fixture.ctx.runtime_dir,
        "h_test",
        &initial.id,
        &original.exec_id,
        |e| e.harness_session_ref = None,
    )
    .unwrap();
    assert!(resume(&fixture).unwrap_err().contains("引用缺失"));
    assert!(!fixture.evidence.join("probe.json").exists());
    omt_exec::agents::update_exec(
        &fixture.ctx.runtime_dir,
        "h_test",
        &initial.id,
        &original.exec_id,
        |e| e.harness_session_ref = original.harness_session_ref.clone(),
    )
    .unwrap();
    for mode in [
        "probe-fail",
        "probe-mismatch",
        "probe-ephemeral",
        "probe-timeout",
    ] {
        std::fs::write(fixture.evidence.join(mode), "").unwrap();
        let started = Instant::now();
        let error = resume(&fixture).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(12), "{error}");
        if mode == "probe-timeout" {
            assert!(error.contains("超时"), "{error}");
        }
        let current = fixture.agent();
        assert_eq!(current.execs.len(), 1);
        assert_eq!(
            current.execs.last().unwrap().harness_session_ref,
            original.harness_session_ref
        );
        assert!(omt_exec::control::shim_alive(current.execs.last().unwrap()));
        assert!(!pid_alive(
            fixture.evidence("probe.json")["pid"].as_i64().unwrap()
        ));
        std::fs::remove_file(fixture.evidence.join(mode)).unwrap();
    }
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    fixture.terminal();
}

#[test]
fn codex_new_empty_selection_never_resumes_previous_saved_thread() {
    let fixture = Fixture::start("u18_saved", None);
    let previous = fixture.evidence("ready.json")["reference"]
        .as_str()
        .unwrap()
        .to_string();
    omt_exec::agents::update_agent(
        &fixture.ctx.runtime_dir,
        "h_test",
        &fixture.outcome.agent_id,
        |a| {
            a.last_session_id = Some(previous.clone());
            true
        },
    )
    .unwrap();
    std::fs::write(fixture.evidence.join("empty-switch"), "").unwrap();
    std::fs::write(fixture.evidence.join("switch"), "").unwrap();
    let current = fixture.evidence("switched.json")["reference"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(previous, current);
    let error = resume(&fixture).unwrap_err();
    assert!(error.contains("尚未保存"), "{error}");
    let agent = fixture.agent();
    assert_eq!(agent.execs.len(), 1);
    assert_eq!(
        agent.execs.last().unwrap().harness_session_ref.as_deref(),
        Some(current.as_str())
    );
    assert!(omt_exec::control::shim_alive(agent.execs.last().unwrap()));
    std::fs::write(fixture.evidence.join("delay-clean-quit"), "").unwrap();
    std::fs::write(fixture.evidence.join("quit"), "").unwrap();
    let agent = fixture.terminal();
    assert_eq!(
        fixture.evidence("backend-shutdown.json")["stdinClosed"],
        true
    );
    assert_eq!(
        agent.status,
        AgentRecordStatus::Exited,
        "{}",
        fixture.screen()
    );
    assert_eq!(agent.execs.last().unwrap().exit_code, Some(0));
    fixture.assert_children_gone();
}

#[test]
fn codex_ambiguous_selection_cannot_be_successful_zero_exit() {
    let fixture = Fixture::start("u18_ambiguous", None);
    let agent = fixture.terminal();
    assert_eq!(agent.status, AgentRecordStatus::Failed, "{agent:?}");
    let exec = agent.execs.last().unwrap();
    assert!(exec.harness_session_ref.is_none());
    assert_eq!(
        exec.codex_session.as_ref().unwrap().selection,
        omt_exec::codex_session::Selection::Ambiguous
    );
}

// U18/评审#1：必须由真实 CLI/shim 收口失败，不能用 TUI 的零退出码掩盖当前引用未确认。
fn unresolved_selection_zero_exit(mode: &str) {
    let fixture = Fixture::start(mode, None);
    let quit = fixture.evidence("selection-quit.json");
    assert_eq!(quit["closeFrame"], mode.ends_with("_close"));
    assert_eq!(quit["exitCode"], 0);
    if mode.starts_with("u18_pending_") {
        assert_eq!(fixture.evidence("selection-pending.json")["requestId"], 3);
    }
    let agent = fixture.terminal();
    assert_eq!(agent.status, AgentRecordStatus::Failed, "{mode}: {agent:?}");
    let exec = agent.execs.last().unwrap();
    let state = exec.codex_session.as_ref().unwrap();
    assert_eq!(state.diagnostic.as_deref(), Some("incompleteSelection"));
    assert_eq!(
        state.persistence,
        omt_exec::codex_session::Persistence::Unavailable
    );
    assert_ne!(
        state.selection,
        omt_exec::codex_session::Selection::Selected
    );
    assert!(!fixture.screen().contains("SECRET_PROVIDER_ERROR"));
    fixture.assert_children_gone();
}

#[test]
fn codex_unresolved_selection_pending_close_fails() {
    unresolved_selection_zero_exit("u18_pending_close");
}

#[test]
fn codex_unresolved_selection_pending_eof_fails() {
    unresolved_selection_zero_exit("u18_pending_eof");
}

#[test]
fn codex_unresolved_selection_first_error_close_fails() {
    unresolved_selection_zero_exit("u18_first_error_close");
}

#[test]
fn codex_unresolved_selection_first_error_eof_fails() {
    unresolved_selection_zero_exit("u18_first_error_eof");
}

#[test]
fn codex_rejected_switch_retains_confirmed_selection_at_zero_exit() {
    for mode in ["u18_rejected_switch_close", "u18_rejected_switch_eof"] {
        let fixture = Fixture::start(mode, None);
        let previous = fixture.evidence("ready.json")["reference"]
            .as_str()
            .unwrap()
            .to_owned();
        fixture.evidence("selection-quit.json");
        let agent = fixture.terminal();
        assert_eq!(agent.status, AgentRecordStatus::Exited, "{mode}: {agent:?}");
        let exec = agent.execs.last().unwrap();
        assert_eq!(exec.harness_session_ref.as_deref(), Some(previous.as_str()));
        assert_eq!(
            exec.codex_session.as_ref().unwrap().selection,
            omt_exec::codex_session::Selection::Selected
        );
        fixture.assert_children_gone();
    }
}
