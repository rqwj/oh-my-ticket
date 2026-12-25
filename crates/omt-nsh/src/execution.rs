use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::{mpsc, OnceLock},
};

use omt_exec::{
    agents::{self, AgentRecord, AgentRecordStatus, ExecMode, ExecRole},
    control, daemon_link, desktop_settings,
    executor::{self, LaunchTarget},
    launch, local,
    policy::LaunchOrigin,
    spec::LaunchMode,
};
use omt_harness::sanitize::sanitize_stderr_tail;
use serde_json::{json, Value};

use crate::{
    daemon, field,
    terminal::{Terminal, COLS, ROWS},
    Bridge, Reply,
};

// Connector setup and lease release can block. One bridge serves one runtime.
// Coalesce polls during a slow pass, retaining a wakeup for newly lost shims.
fn release_in_background(dir: &Path) {
    static QUEUE: OnceLock<mpsc::SyncSender<PathBuf>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<PathBuf>(1);
        std::thread::spawn(move || {
            for dir in rx {
                let connector = daemon_link::admin_connector(
                    dir.clone(),
                    daemon::sidecar_path("omt-daemon").ok(),
                );
                executor::reconcile_with_connector(&connector, &dir);
            }
        });
        tx
    });
    let _ = queue.try_send(dir.to_owned());
}

fn settle_if_lost(dir: &Path, home_id: &str, agent: &AgentRecord) -> bool {
    if !matches!(
        agent.status,
        AgentRecordStatus::Starting | AgentRecordStatus::Running
    ) {
        return false;
    }
    let Some(exec) = agent
        .execs
        .iter()
        .find(|e| Some(&e.exec_id) == agent.last_exec_id.as_ref())
    else {
        return false;
    };
    // Never mark an uncertain identity dead. The shared settlement path
    // rechecks the latest exec, including the launch grace period, under
    // the same rules as the Tauri follower. NSH uses the persisted status.
    !control::shim_maybe_alive(exec)
        && control::settle_lost_exec(dir, home_id, &agent.id, &exec.exec_id, 0).is_some()
}

impl Bridge {
    pub fn execution(&mut self, method: &str, p: &Value) -> Reply {
        self.execution_with_release(method, p, release_in_background)
    }

    fn execution_with_release(
        &mut self,
        method: &str,
        p: &Value,
        release: impl FnOnce(&Path),
    ) -> Reply {
        let home_id = field(p, "homeId")?;
        let dir = &self.dir;
        let home = self
            .session
            .homes
            .as_array()
            .and_then(|homes| homes.iter().find(|h| h["homeId"] == home_id))
            .ok_or("请重新连接工作区")?;
        if method == "exec/stop-all" {
            let outcome = control::stop_all(dir, home_id)?;
            // Both stop paths can settle a missing shim without sending a
            // signal. Its next list snapshot is already terminal.
            release(dir);
            return Ok(json!({"signaled":outcome.signaled_count, "errors":outcome.errors}));
        }
        if method == "exec/list" {
            let (agents, corrupt) = agents::list_agents(dir, home_id)?;
            let mut rows = Vec::new();
            let mut pending = false;
            for mut agent in agents {
                if settle_if_lost(dir, home_id, &agent) {
                    let Some(updated) = agents::get_agent(dir, home_id, &agent.id)? else {
                        continue;
                    };
                    agent = updated;
                }
                for exec in &agent.execs {
                    let latest = agent.last_exec_id.as_deref() == Some(&exec.exec_id);
                    // Retry a failed connector or a busy reconciliation lock
                    // on the next poll. Legacy restart records have no spec.
                    pending |= agents::is_reconcile_target(exec)
                        && (exec.lease_release_pending
                            || exec.failure_detail.as_deref() == Some(agents::SHIM_LOST_MARKER));
                    rows.push(json!({
                        "name":agent.title.as_ref().unwrap_or(&agent.display_name),
                        "harness":agent.harness,"status":if latest {json!(agent.status)} else {json!("history")},
                        "execId":exec.exec_id, "mode":exec.mode, "role":exec.role, "nodeId":exec.node_id,
                        "canResume":launch::terminal_resume_available(&agent, exec),
                        "runId":exec.run_id, "model":exec.model, "startedAt":exec.started_at,
                        "tokens":exec.usage_tokens,"failureDetail":exec.failure_detail.as_deref().map(sanitize_stderr_tail), "exitCode":exec.exit_code,"killReason":exec.kill_reason,
                    }));
                }
            }
            if pending {
                release(dir);
            }
            rows.sort_by(|a, b| b["startedAt"].as_str().cmp(&a["startedAt"].as_str()));
            let mut result = json!({"corrupt":corrupt});
            result["execs"] = Value::Array(rows);
            return Ok(result);
        }
        let interactive = method.starts_with("terminal/");
        let mut resume = None;
        if !matches!(method, "exec/start" | "terminal/open") {
            let id = field(p, "execId")?;
            let loc = control::find_exec(dir, id)?
                .filter(|loc| loc.home_id == home_id)
                .ok_or("当前工作区没有此执行记录")?;
            match method {
                "exec/stop" => {
                    control::stop_exec(dir, id)?;
                    if loc.exec.run_id.is_some() {
                        release(dir);
                    }
                    return Ok(Value::Null);
                }
                "exec/tail" => {
                    let events = executor::transcript_tail_from(dir, home_id, id, Some(2000));
                    return Ok(crate::transcript::tail(&loc.agent.harness, events));
                }
                _ if loc.exec.mode != ExecMode::Interactive => {
                    return Err("该执行没有交互终端".into())
                }
                "terminal/attach" => {
                    self.terminal = Some(Terminal::attach(dir, id)?);
                    return Ok(Value::Null);
                }
                "terminal/resume" => resume = Some((loc.agent.id, id)),
                _ => return Err("不支持的操作".into()),
            }
        }
        let path = Path::new(field(home, "path")?);
        if interactive {
            let user_home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            if let Some(denial) =
                local::workspace_scope_denial(field(home, "kind")?, path, user_home.as_deref())
            {
                return Err(denial.reason);
            }
        }
        let bin = daemon::omt_sidecar_path()?;
        let settings = desktop_settings::load(dir).settings;
        let max_duration = if interactive {
            desktop_settings::interactive_max_duration(&settings)
        } else {
            desktop_settings::desktop_max_duration(&settings)
        };
        let path = path.to_owned();
        let session = RefCell::new(&mut self.session);
        let rpc = |m: &str, args| session.borrow_mut().call(dir, m, args);
        let mut result = if let Some((agent, id)) = resume {
            launch::resume_terminal(
                &rpc,
                dir,
                &bin,
                home_id,
                &path,
                &agent,
                id,
                COLS,
                ROWS,
                max_duration,
            )?
        } else {
            launch::start(
                &rpc,
                &launch::LaunchRequest {
                    runtime_dir: dir,
                    omt_bin: &bin,
                    home_id,
                    home_path: &path,
                    target: if interactive {
                        LaunchTarget::Workspace
                    } else {
                        LaunchTarget::Node(field(p, "nodeId")?)
                    },
                    origin: LaunchOrigin::Desktop,
                    harness: field(p, "harness")?,
                    unattended: !interactive && p["unattended"] == true,
                    model: p["model"]
                        .as_str()
                        .filter(|s| !interactive && !s.is_empty()),
                    resume_session: None,
                    target_agent_id: None,
                    parent: None,
                    max_duration,
                    mode: if interactive {
                        LaunchMode::Interactive {
                            cols: COLS,
                            rows: ROWS,
                        }
                    } else {
                        LaunchMode::Headless
                    },
                    role: if interactive {
                        ExecRole::Master
                    } else {
                        ExecRole::Worker
                    },
                    master_dispatch: false,
                },
            )?
        };
        // A preferences failure must never turn a started exec into a retry.
        if !interactive
            && self
                .remember_model(
                    home_id,
                    field(p, "harness")?,
                    p["model"].as_str().unwrap_or_default(),
                )
                .is_err()
        {
            result.warnings.push("已派发，但未能保存模型偏好".into());
        }
        Ok(json!(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omt_exec::layout::{self, ExecFile};
    use std::sync::{Arc, Mutex};

    fn bridge(dir: &Path) -> Bridge {
        Bridge {
            dir: dir.to_owned(),
            session: crate::Session {
                homes: json!([{"homeId":"h_test"}]),
                ..Default::default()
            },
            terminal: None,
        }
    }

    fn worker(dir: &Path, id: &str) -> String {
        agents::register_agent(
            dir,
            "h_test",
            "pi",
            agents::NewExec {
                exec_id: id.into(),
                node_id: Some("T-1".into()),
                run_id: Some("RUN-1".into()),
                binary_path: None,
                binary_args: vec![],
                model: None,
                launched_by: None,
                parent: None,
                mode: ExecMode::Headless,
                role: ExecRole::Worker,
            },
        )
        .unwrap()
        .id
    }

    #[test]
    fn terminal_resume_hint_tracks_each_exec_without_exposing_session_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let id = worker(dir, "exec-new");
        agents::update_agent(dir, "h_test", &id, |agent| {
            agent.status = AgentRecordStatus::Exited;
            let exec = &mut agent.execs[0];
            exec.mode = ExecMode::Interactive;
            exec.role = ExecRole::Master;
            exec.run_id = None;
            agent.execs.insert(
                0,
                agents::ExecRecord {
                    exec_id: "exec-old".into(),
                    mode: ExecMode::Interactive,
                    role: ExecRole::Master,
                    harness_session_ref: Some("previous-session".into()),
                    started_at: "0".into(),
                    ..Default::default()
                },
            );
            true
        })
        .unwrap();
        let list = bridge(dir)
            .execution_with_release("exec/list", &json!({"homeId":"h_test"}), |_| {
                panic!("no lease to release")
            })
            .unwrap();
        assert_eq!(list["execs"][0]["canResume"], false);
        assert_eq!(list["execs"][1]["canResume"], true);
        assert!(!list.to_string().contains("previous-session"));
    }

    #[test]
    fn poll_preserves_launch_grace_live_shims_and_history() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        worker(dir, "exec-new");
        let id = worker(dir, "exec-live");
        agents::update_agent(dir, "h_test", &id, |agent| {
            agent.status = AgentRecordStatus::Running;
            let pid = std::process::id();
            agent.execs[0].shim_pid = Some(pid);
            agent.execs[0].shim_start_id = Some(executor::process_start_identity(pid).unwrap());
            agent.execs.push(agents::ExecRecord {
                exec_id: "exec-old".into(),
                started_at: "0".into(),
                ..Default::default()
            });
            true
        })
        .unwrap();
        let list = bridge(dir)
            .execution_with_release("exec/list", &json!({"homeId":"h_test"}), |_| {
                panic!("no lease to release")
            })
            .unwrap();
        let rows = list["execs"].as_array().unwrap();
        for (id, status) in [
            ("exec-new", "starting"),
            ("exec-live", "running"),
            ("exec-old", "history"),
        ] {
            let row = rows.iter().find(|row| row["execId"] == id).unwrap();
            assert_eq!(row["status"], status);
            assert!(row["failureDetail"].is_null());
        }
    }

    #[test]
    fn poll_and_both_stop_paths_settle_lost_shims_and_retry_pending_release() {
        for method in ["exec/list", "exec/stop", "exec/stop-all"] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let mut bridge = bridge(dir);
            let id = worker(dir, "exec-lost");
            agents::update_agent(dir, "h_test", &id, |agent| {
                agent.status = AgentRecordStatus::Running;
                if method == "exec/list" {
                    agent.execs[0].shim_pid = Some(std::process::id());
                    agent.execs[0].shim_start_id = Some("stale-identity".into());
                } else {
                    agent.execs[0].started_at = "0".into();
                }
                true
            })
            .unwrap();
            let agent_dir = layout::agent_dir(dir, "h_test", &id).unwrap();
            std::fs::write(
                layout::exec_file(&agent_dir, "exec-lost", ExecFile::Spec),
                json!({"schemaVersion":2, "homePath":dir.join(".omt")}).to_string(),
            )
            .unwrap();
            let params = json!({"homeId":"h_test", "execId":"exec-lost"});
            let mut scheduled = false;
            let response = bridge
                .execution_with_release(method, &params, |rt| {
                    scheduled = true;
                    let down: daemon_link::Connector = Arc::new(|_, _| Err("offline".into()));
                    assert_eq!(executor::reconcile_with_connector(&down, rt), 0);
                })
                .unwrap();
            assert!(scheduled, "{method}");
            if method == "exec/list" {
                assert_eq!(response["execs"][0]["status"], "failed");
                assert_eq!(
                    response["execs"][0]["failureDetail"],
                    agents::SHIM_LOST_MARKER
                );
            } else if method == "exec/stop-all" {
                assert_eq!(response["signaled"], 0);
            }
            assert_eq!(agents::list_reconcile_targets(dir).unwrap().len(), 1);
            let calls = Arc::new(Mutex::new(Vec::new()));
            bridge
                .execution_with_release("exec/list", &params, |rt| {
                    let calls = calls.clone();
                    let up: daemon_link::Connector = Arc::new(move |_, home_id| {
                        assert_eq!(home_id, "h_test");
                        let calls = calls.clone();
                        Ok(Arc::new(move |m: &str, p: Value| {
                            calls.lock().unwrap().push(m.to_owned());
                            assert_eq!(p["runId"], "RUN-1");
                            if m == "run/get" {
                                return Ok(json!({"items":[{
                                    "state":"running", "nodeId":"T-1",
                                    "executorActor":"agent/exec:exec-lost"
                                }]}));
                            }
                            assert_eq!(p["nodeId"], "T-1");
                            Ok(Value::Null)
                        }))
                    });
                    assert_eq!(executor::reconcile_with_connector(&up, rt), 1);
                })
                .unwrap();
            assert_eq!(
                *calls.lock().unwrap(),
                ["run/get", "run/report", "run/control"]
            );
            assert!(agents::list_reconcile_targets(dir).unwrap().is_empty());
            bridge
                .execution_with_release("exec/list", &params, |_| panic!("already released"))
                .unwrap();
        }
    }
}
