//! Private stdin/stdout bridge for the NSH desktop. One process per window,
//! one ordered daemon session. Model and GitHub replies use request IDs.
//! No listening socket or credentials in the UI.
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};

use omt_client::Enrollment;
use omt_exec::{daemon_link, desktop_settings, executor, grants::TempGrant, local};
use serde::Deserialize;
use serde_json::{json, Value};

// The existing lifecycle module is plain Rust. Share its discovery, enrollment,
// timeout and home identity checks without linking the Tauri shell.
#[path = "../../../apps/desktop/src-tauri/src/daemon.rs"]
pub mod daemon;
mod execution;
#[path = "../../../apps/desktop/src-tauri/src/github.rs"]
mod github;
mod preferences;
mod terminal;
mod transcript;

type Reply = Result<Value, String>;
type ModelRequest = (u64, &'static str);
type GitHubRequest = (u64, github::Request);

struct GitHubQueues {
    network: mpsc::SyncSender<GitHubRequest>,
    control: mpsc::SyncSender<GitHubRequest>,
}
impl GitHubQueues {
    fn enqueue(&self, id: u64, homes: &Value, params: Value) -> Result<(), String> {
        if std::env::var_os("OMT_NSH_SAMPLE").is_some() {
            return Err("演示模式不接入 GitHub".into());
        }
        let request = github::Request::for_home(homes, params)?;
        let queue = if request.local() {
            &self.control
        } else {
            &self.network
        };
        queue
            .try_send((id, request))
            .map_err(|_| "GitHub 请求繁忙，请稍后重试".into())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    id: u64,
    method: String,
    params: Value,
}

#[derive(Default)]
struct Session {
    connection: Option<Enrollment>,
    homes: Value,
}

impl Session {
    fn connect(&mut self, dir: &std::path::Path) -> Result<(), String> {
        let (conn, _) = daemon::discover_or_spawn_and_enroll(dir)?;
        let conn = daemon::restore_enrollment_homes(dir, conn, &self.homes)?;
        self.homes = conn.handshake["homes"].clone();
        self.connection = Some(conn);
        Ok(())
    }

    fn call(&mut self, dir: &std::path::Path, method: &str, params: Value) -> Reply {
        for attempt in 0..=1 {
            if self.connection.is_none() {
                self.connect(dir)?;
            }
            let conn = self.connection.as_mut().unwrap();
            // Do not replace a running Tauri desktop's grant. Privileged
            // operations get a short-lived grant, revoked even on error.
            let _grant = if matches!(method, "run/report" | "run/control" | "run/release") {
                let principal = field(&conn.handshake["credential"], "principalId")?;
                Some(TempGrant::add(dir, principal)?)
            } else {
                None
            };
            match conn.client.call(method, params.clone()) {
                Ok(value) => return Ok(value),
                Err(p) if daemon::is_transport_failure(&p) => {
                    self.connection = None;
                    daemon::allow_transport_retry(&p, method, attempt == 0)?;
                }
                Err(p)
                    if attempt == 0
                        && (omt_client::is_unknown_credential(&p)
                            || daemon::home_scope_rehandshake_hint(&p)) =>
                {
                    // Both denials precede execution. Reconnect through the
                    // usual home restoration path and retry at most once.
                    self.connection = None;
                }
                Err(p) => return Err(format!("{} ({})", p.message, p.code)),
            }
        }
        unreachable!()
    }
}

fn field<'a>(params: &'a Value, key: &str) -> Result<&'a str, String> {
    params[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("缺少参数 {key}"))
}

fn model_provider(dir: &Path, id: &str) -> Result<&'static str, String> {
    if std::env::var_os("OMT_NSH_SAMPLE").is_some() && id != "pi" {
        return Err("演示模式仅支持模拟 Pi".into());
    }
    if !omt_harness::harness::load_configs(dir)
        .get(id)
        .is_some_and(|c| c.enabled)
    {
        return Err("工具未启用".into());
    }
    Ok(omt_harness::harness::descriptor_of(id)
        .ok_or("未知执行工具")?
        .id)
}

fn response(id: u64, reply: Reply) -> Value {
    match reply {
        Ok(result) => {
            let mut reply = json!({"id":id});
            reply["result"] = result;
            reply
        }
        Err(error) => json!({"id":id,"error":error}),
    }
}

struct Bridge {
    dir: PathBuf,
    session: Session,
    terminal: Option<terminal::Terminal>,
}

impl Bridge {
    // Tauri owns this list. Declaring a home in NSH must never restore a
    // removed workspace or authorize a path supplied by the renderer.
    fn master_dispatch_ready(&self, params: &Value) -> bool {
        let Ok(id) = field(params, "homeId") else {
            return false;
        };
        self.session
            .homes
            .as_array()
            .and_then(|homes| homes.iter().find(|h| h["homeId"] == id))
            .filter(|h| h["kind"] == "workspace")
            .and_then(|h| h["path"].as_str())
            .is_some_and(|path| {
                omt_exec::rail::contains(&self.dir, std::path::Path::new(path)).unwrap_or(false)
            })
    }

    fn dispatch(&mut self, method: &str, params: Value) -> Reply {
        let dir = &self.dir;
        let sample = std::env::var_os("OMT_NSH_SAMPLE").map(PathBuf::from);
        if let Some(root) = &sample {
            if method == "home/declare" {
                let target = PathBuf::from(field(&params, "path")?)
                    .canonicalize()
                    .map_err(|_| "目录不存在")?;
                if !target.starts_with(root.canonicalize().map_err(|_| "演示目录不可用")?) {
                    return Err(
                        "演示模式只能打开临时工作区。请使用 pnpm nsh:dev 打开实际项目。".into(),
                    );
                }
            }
            if method == "harness/list" {
                let pi = omt_harness::harness::descriptor_of("pi").ok_or("模拟工具不可用")?;
                return Ok(
                    json!({"harnesses":[{"id":"pi","label":"Pi","installed":true,
                    "enabled":true,"unattendedFlag":pi.unattended_flag,"detectedVersion":"本地回显模拟器"}]}),
                );
            }
            if method == "harness/enable" {
                return Err("演示模式使用本地模拟工具".into());
            }
        }
        match method {
            "session/open" | "home/declare" => {
                let selected = if method == "home/declare" {
                    let result = self.session.call(dir, method, params)?;
                    Some(field(&result, "homeId")?.to_owned())
                } else {
                    None
                };
                self.session.connect(dir)?;
                Ok(json!({"homes": self.session.homes, "selected": selected,
                    "sample":sample.is_some(),"daemon":daemon::status(dir), "version":env!("CARGO_PKG_VERSION")}))
            }
            "node/get" => node_detail(self.session.call(dir, method, params)?),
            "run/get" => run_detail(self.session.call(dir, method, params)?),
            "policy/get" => omt_exec::policy::load(dir)
                .map(|policy| json!(policy))
                .map_err(|e| e.message),
            "policy/set" => {
                let policy = serde_json::from_value(params).map_err(|_| "派发策略格式无效")?;
                omt_exec::policy::save(dir, &policy)?;
                Ok(json!(policy))
            }
            "settings/get" => {
                let loaded = desktop_settings::load(dir);
                Ok(json!({"settings":loaded.settings,"warning":loaded.warning,
                    "masterDispatchReady":self.master_dispatch_ready(&params)}))
            }
            "settings/set" => {
                if params["terminalMasterDispatch"] == true && !self.master_dispatch_ready(&params)
                {
                    return Err(
                        "请先将当前工作区加入 Tauri 桌面端的工作区列表，再刷新设置。".into(),
                    );
                }
                let mut patch = params;
                if let Some(obj) = patch.as_object_mut() {
                    obj.remove("homeId");
                }
                desktop_settings::apply_patch(dir, &patch)
                    .map(|s| json!(s))
                    .map_err(|e| e.message)
            }
            "harness/preferences" => self.preferences(field(&params, "homeId")?),
            "harness/enable" => {
                let id = field(&params, "id")?;
                let enabled = params["enabled"].as_bool().ok_or("缺少启用状态")?;
                omt_harness::harness::set_enabled(dir, id, enabled)?;
                Ok(Value::Null)
            }
            "harness/list" => {
                let ctx = local::Ctx {
                    runtime_dir: dir.clone(),
                    omt_bin: daemon::omt_sidecar_path()?,
                    daemon_bin: daemon::sidecar_path("omt-daemon").ok(),
                };
                let mut list = local::harness_list(&ctx).map_err(|e| e.message)?;
                for entry in list["harnesses"].as_array_mut().into_iter().flatten() {
                    if let Some(obj) = entry.as_object_mut() {
                        obj.retain(|key, _| {
                            matches!(
                                key.as_str(),
                                "id" | "label"
                                    | "enabled"
                                    | "installed"
                                    | "unattendedFlag"
                                    | "detectedVersion"
                                    | "masterUnsupported"
                                    | "workerUnsupported"
                            )
                        });
                    }
                }
                Ok(list)
            }
            "exec/list" | "exec/stop-all" | "exec/stop" | "exec/tail" | "exec/start"
            | "terminal/open" | "terminal/attach" | "terminal/resume" => {
                if method == "exec/start" && params["unattended"] != true {
                    let harness = omt_harness::harness::descriptor_of(field(&params, "harness")?)
                        .ok_or("未知执行工具")?;
                    if harness.unattended_flag.is_empty() {
                        return Err("请先确认已知悉工具将自动执行文件和命令操作。".into());
                    }
                }
                self.execution(method, &params)
            }
            "terminal/detach" => {
                self.terminal = None;
                Ok(Value::Null)
            }
            "terminal/read" | "terminal/input" | "terminal/resize" => {
                let term = self
                    .terminal
                    .as_ref()
                    .filter(|t| Some(t.exec_id.as_str()) == params["execId"].as_str())
                    .ok_or("终端已断开")?;
                if method == "terminal/input" {
                    term.input(field(&params, "text")?)?;
                } else if method == "terminal/resize" {
                    term.resize(&params)?;
                } else {
                    return term.read();
                }
                Ok(Value::Null)
            }
            "node/update" if params["changes"]["body"].is_string() => {
                // The daemon replaces the whole Markdown body. Keep its managed
                // links out of the editor and restore them behind the revision gate.
                let mut params = params;
                let current = self.session.call(
                    dir,
                    "node/get",
                    json!({
                        "homeId":field(&params,"homeId")?, "nodeId":field(&params,"nodeId")?
                    }),
                )?;
                let raw = current["body"].as_str().unwrap_or_default();
                let draft = params["changes"]["body"].as_str().unwrap_or_default();
                params["changes"]["body"] = json!(with_children(raw, draft));
                self.session.call(dir, method, params)
            }
            "node/create" | "node/update" | "node/archive" | "run/create" | "run/control"
            | "run/report" => self.session.call(dir, method, params),
            "home/list-known" | "node/tree" | "run/list" => self.session.call(dir, method, params),
            _ => Err("不支持的操作".into()),
        }
    }

    fn handle(
        &mut self,
        line: &str,
        models: &mpsc::SyncSender<ModelRequest>,
        github: &GitHubQueues,
    ) -> Option<Value> {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return Some(json!({"id":null,"error":"请求格式无效"}));
        };
        let reply = if !req.params.is_object() {
            Err("参数必须是对象".into())
        } else if req.method == "github/operator" {
            match github.enqueue(req.id, &self.session.homes, req.params) {
                Ok(()) => return None,
                Err(e) => Err(e),
            }
        } else if req.method == "harness/models" {
            match field(&req.params, "harness").and_then(|id| model_provider(&self.dir, id)) {
                Ok(id) if models.try_send((req.id, id)).is_ok() => return None,
                Ok(_) => Err("模型列表请求繁忙，请稍后重试".into()),
                Err(e) => Err(e),
            }
        } else {
            self.dispatch(&req.method, req.params)
        };
        Some(response(req.id, reply))
    }
}

fn node_detail(mut detail: Value) -> Reply {
    use omt_domain::types::{hierarchy_children, is_run_member_node_type, NodeType};
    let kind: NodeType = field(&detail["node"], "type")?
        .parse()
        .map_err(|_| "未知工单类型")?;
    let raw = detail["body"].as_str().unwrap_or_default();
    detail["displayBody"] = json!(omt_domain::markdown::strip_children_block(raw));
    detail["allowedChildTypes"] = json!(hierarchy_children(kind));
    detail["canCreateRun"] =
        json!(detail["executionRestricted"] != true && is_run_member_node_type(kind));
    Ok(detail)
}

fn run_detail(mut detail: Value) -> Reply {
    use omt_domain::types::{run_transition_allowed, RunControlAction, RunItemState, RunStatus};
    let status: RunStatus = field(&detail["run"], "status")?
        .parse()
        .map_err(|_| "未知批次状态")?;
    // CompletedWithFailures can reopen only through an individual retry.
    let mut controls = Vec::new();
    match status {
        RunStatus::Pending => controls.push(RunControlAction::Start),
        RunStatus::Running => controls.push(RunControlAction::Pause),
        RunStatus::Paused | RunStatus::Interrupted => controls.push(RunControlAction::Resume),
        RunStatus::Completed | RunStatus::CompletedWithFailures | RunStatus::Canceled => {}
    }
    if run_transition_allowed(status, RunStatus::Canceled) {
        controls.push(RunControlAction::Cancel);
    }
    let restricted = detail["executionRestricted"] == true;
    if restricted {
        controls
            .retain(|action| *action == RunControlAction::Cancel && detail["canCancel"] == true);
    }
    detail["allowedControls"] = json!(controls);
    for item in detail["items"].as_array_mut().ok_or("缺少批次成员")? {
        let state: RunItemState = field(item, "state")?
            .parse()
            .map_err(|_| "未知批次成员状态")?;
        item["canReview"] = json!(
            !restricted
                && matches!(status, RunStatus::Running | RunStatus::Paused)
                && state == RunItemState::AwaitingConfirmation
        );
        item["canRetry"] = json!(
            !restricted
                && !matches!(status, RunStatus::Completed | RunStatus::Canceled)
                && matches!(state, RunItemState::Failed | RunItemState::Interrupted)
        );
    }
    Ok(detail)
}

fn with_children(raw: &str, draft: &str) -> String {
    use omt_domain::markdown::{replace_children_block, CHILDREN_BEGIN, CHILDREN_END};
    if let (Some(begin), Some(end)) = (raw.find(CHILDREN_BEGIN), raw.find(CHILDREN_END)) {
        if begin < end {
            return replace_children_block(draft, &raw[begin..end + CHILDREN_END.len()]);
        }
    }
    draft.to_owned()
}

fn main() -> io::Result<()> {
    let dir = daemon::runtime_dir();
    executor::startup_housekeeping(&dir);
    let bridge = Bridge {
        dir,
        session: Session::default(),
        terminal: None,
    };
    serve(
        bridge,
        io::stdin().lock(),
        io::stdout(),
        omt_harness::harness::models_value,
    )
}

fn serve(
    mut bridge: Bridge,
    input: impl BufRead,
    output: impl Write + Send,
    mut lookup: impl FnMut(&Path, &str) -> Reply + Send,
) -> io::Result<()> {
    let output = Mutex::new(output);
    let send = |reply: Value| {
        let mut out = output.lock().unwrap();
        writeln!(out, "{reply}")?;
        out.flush()
    };
    std::thread::scope(|scope| {
        // At most one running and one pending lookup. The worker never owns
        // session state, renderer parameters, or a snapshot of credentials.
        let (tx, rx) = mpsc::sync_channel::<ModelRequest>(1);
        let dir = bridge.dir.clone();
        let worker = scope.spawn(move || {
            for (request, provider) in rx {
                // A later harness/enable may have disabled a queued provider.
                let result = model_provider(&dir, provider).and_then(|id| lookup(&dir, id));
                send(response(request, result))?;
            }
            Ok(())
        });
        // Never put stop/disable behind remote HTTP or a slow model probe.
        // Queue worker requests are bounded, typed, and validated before send.
        let (network, remote_rx) = mpsc::sync_channel::<GitHubRequest>(1);
        let (control, local_rx) = mpsc::sync_channel::<GitHubRequest>(4);
        let github = GitHubQueues { network, control };
        let workers = [remote_rx, local_rx].map(|rx| {
            let dir = bridge.dir.clone();
            scope.spawn(move || -> io::Result<()> {
                for (id, request) in rx {
                    send(response(id, request.execute(&dir)))?;
                }
                Ok(())
            })
        });
        let mut started = false;
        for line in input.lines() {
            if let Some(reply) = bridge.handle(&line?, &tx, &github) {
                send(reply)?;
            }
            if !started && bridge.session.connection.is_some() {
                started = true;
                let rt = bridge.dir.clone();
                std::thread::spawn(move || {
                    let connector = daemon_link::admin_connector(
                        rt.clone(),
                        daemon::sidecar_path("omt-daemon").ok(),
                    );
                    executor::reconcile_with_connector(&connector, &rt);
                });
            }
        }
        drop(tx);
        drop(github);
        for handle in workers {
            handle
                .join()
                .map_err(|_| io::Error::other("GitHub 操作线程已退出"))??;
        }
        worker
            .join()
            .map_err(|_| io::Error::other("模型列表线程已退出"))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_preserves_managed_block() {
        let original = "before\n\n<!-- omt:children -->\n- child\n<!-- /omt:children -->\n";
        assert_eq!(
            with_children(original, "after"),
            original.replace("before", "after")
        );
        assert_eq!(with_children("plain", "new"), "new");
    }

    #[test]
    fn github_only_members_are_not_presented_for_generic_actions() {
        let ticket =
            node_detail(json!({"node":{"type":"ticket"},"executionRestricted":true})).unwrap();
        assert_eq!(ticket["canCreateRun"], false);
        let run=run_detail(json!({"run":{"status":"running"},"executionRestricted":true,"items":[{"state":"failed"},{"state":"awaiting_confirmation"}]})).unwrap();
        assert_eq!(run["allowedControls"], json!([]));
        assert_eq!(run["items"][0]["canRetry"], false);
        assert_eq!(run["items"][1]["canReview"], false);
        for status in ["pending", "running", "paused", "interrupted"] {
            let restricted = run_detail(json!({"run":{"status":status},"executionRestricted":true,
                "canCancel":true,"items":[{"state":"failed"},{"state":"awaiting_confirmation"}]}))
            .unwrap();
            assert_eq!(restricted["allowedControls"], json!(["cancel"]));
            assert_eq!(restricted["items"][0]["canRetry"], false);
            assert_eq!(restricted["items"][1]["canReview"], false);
        }
    }

    #[test]
    fn github_queue_is_bounded_and_never_delays_stop() {
        let homes = json!([{"homeId":"h_test"}]);
        let (network, remote) = mpsc::sync_channel(1);
        let (control, local) = mpsc::sync_channel(1);
        let queue = GitHubQueues { network, control };
        let read = json!({"homeId":"h_test","action":"inbox","repository":"acme/app"});
        queue.enqueue(1, &homes, read.clone()).unwrap();
        assert!(queue.enqueue(2, &homes, read).is_err());
        queue.enqueue(3,&homes,json!({"homeId":"h_test","action":"stop","previewId":"1".repeat(24),"confirm":true})).unwrap();
        assert_eq!(local.try_recv().unwrap().0, 3);
        assert_eq!(remote.try_recv().unwrap().0, 1);
    }

    #[test]
    fn malformed_requests_and_renderer_pid_never_authorize_control() {
        let dir = tempfile::tempdir().unwrap();
        let mut bridge = Bridge {
            dir: dir.path().to_owned(),
            session: Session {
                homes: json!([{"homeId":"one"}]),
                ..Session::default()
            },
            terminal: None,
        };
        assert_eq!(
            bridge
                .handle(
                    r#"{"id":1,"method":"node/tree","params":[]}"#,
                    &mpsc::sync_channel(1).0,
                    &GitHubQueues {
                        network: mpsc::sync_channel(1).0,
                        control: mpsc::sync_channel(1).0
                    },
                )
                .unwrap()["error"],
            "参数必须是对象"
        );
        assert!(bridge
            .dispatch("exec/stop", json!({"homeId":"one","pid":123}))
            .is_err());
        assert!(bridge
            .dispatch("exec/stop-all", json!({"homeId":"unknown"}))
            .is_err());
        assert!(bridge
            .dispatch("terminal/input", json!({"execId":"missing","text":"abc"}))
            .is_err());
        assert!(bridge.dispatch("daemon/stop", json!({})).is_err());
        // Internal read retries do not grant the renderer direct access.
        assert!(daemon::is_replayable_read("ui/filters-get"));
        assert_eq!(
            bridge.dispatch("ui/filters-get", json!({})).unwrap_err(),
            "不支持的操作"
        );
    }

    #[test]
    fn slow_model_lookup_does_not_block_control_or_queue_unbounded_work() {
        use std::{net::Shutdown, os::unix::net::UnixStream, time::Duration};

        let timeout = Duration::from_secs(5);
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().to_owned();
        let (client, server) = UnixStream::pair().unwrap();
        client.set_read_timeout(Some(timeout)).unwrap();
        let (started, running) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let bridge = std::thread::spawn(move || {
            serve(
                Bridge {
                    dir: runtime,
                    session: Session {
                        homes: json!([{"homeId":"one"}]),
                        ..Session::default()
                    },
                    terminal: None,
                },
                io::BufReader::new(server.try_clone().unwrap()),
                server,
                move |_, id| {
                    assert_eq!(id, "pi");
                    started.send(()).unwrap();
                    wait.recv_timeout(timeout).unwrap();
                    Ok(json!({"models":[{"id":"fake"}]}))
                },
            )
        });
        let mut lines = io::BufReader::new(&client).lines();
        let mut read = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
        let request = |id: u64, method: &str, params: Value| {
            let line = json!({"id":id,"method":method,"params":params});
            writeln!(&client, "{line}").unwrap();
        };
        let models = |id| request(id, "harness/models", json!({"harness":"pi"}));
        models(1);
        assert_eq!(read(), json!({"id":1,"error":"工具未启用"}));
        omt_harness::harness::set_enabled(dir.path(), "pi", true).unwrap();
        models(2);
        running.recv_timeout(timeout).unwrap();
        models(3);
        models(4);
        request(5, "exec/stop", json!({"homeId":"one","pid":123}));
        request(6, "terminal/detach", json!({}));
        assert_eq!(
            read(),
            json!({"id":4,"error":"模型列表请求繁忙，请稍后重试"})
        );
        assert_eq!(read(), json!({"id":5,"error":"缺少参数 execId"}));
        assert_eq!(read(), json!({"id":6,"result":null}));

        // Disable while request 3 is pending. Only request 2 can run.
        omt_harness::harness::set_enabled(dir.path(), "pi", false).unwrap();
        release.send(()).unwrap();
        assert_eq!(read(), json!({"id":2,"result":{"models":[{"id":"fake"}]}}));
        assert_eq!(read(), json!({"id":3,"error":"工具未启用"}));
        client.shutdown(Shutdown::Write).unwrap();
        bridge.join().unwrap().unwrap();
    }

    #[test]
    fn expired_nsh_credential_restores_homes_and_retries_write_once() {
        daemon::check_credential_renewal(|dir, enrollment| {
            let mut session = Session {
                homes: enrollment.handshake["homes"].clone(),
                connection: Some(enrollment),
            };
            session.call(dir, "node/create", json!({"homeId":"h_original"}))
        });
    }

    #[test]
    fn lost_response_discards_socket_and_does_not_replay_write() {
        let dir = tempfile::tempdir().unwrap();
        let (client, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let line = io::BufReader::new(peer).lines().next().unwrap().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap()["method"],
                "node/create"
            );
        });
        let mut session = Session {
            connection: Some(Enrollment {
                client: omt_client::Client::from_stream(client),
                handshake: json!({}),
            }),
            homes: json!([]),
        };
        let reason = session
            .call(dir.path(), "node/create", json!({}))
            .unwrap_err();
        server.join().unwrap();
        assert!(reason.contains("未自动重试"), "{reason}");
        assert!(reason.contains("结果未知"), "{reason}");
        assert!(session.connection.is_none());
    }

    #[test]
    fn ticket_actions_follow_hierarchy_and_membership_for_every_type() {
        for (kind, children, runnable) in [
            ("epic", json!(["story"]), false),
            ("story", json!(["substory", "ticket"]), false),
            ("substory", json!(["ticket"]), false),
            ("ticket", json!(["subticket"]), true),
            ("subticket", json!([]), true),
        ] {
            let result = node_detail(json!({"node": {"type": kind}, "body": "body"})).unwrap();
            assert_eq!(result["allowedChildTypes"], children, "{kind}");
            assert_eq!(result["canCreateRun"], runnable, "{kind}");
            assert_eq!(result["displayBody"], "body");
        }
    }

    #[test]
    fn automatic_worker_requires_acknowledgement_before_execution() {
        let dir = tempfile::tempdir().unwrap();
        let mut bridge = Bridge {
            dir: dir.path().to_owned(),
            session: Session::default(),
            terminal: None,
        };
        for params in [
            json!({"harness":"pi"}),
            json!({"harness":"pi","unattended":false}),
        ] {
            let reason = bridge.dispatch("exec/start", params).unwrap_err();
            assert!(reason.contains("自动执行"));
        }
        // Only the worker gate should run before the normal home validation.
        for (method, params) in [
            ("exec/start", json!({"harness":"pi","unattended":true})),
            ("exec/start", json!({"harness":"claude","unattended":false})),
            ("terminal/open", json!({"harness":"pi"})),
        ] {
            assert_eq!(
                bridge.dispatch(method, params).unwrap_err(),
                "缺少参数 homeId"
            );
        }
    }

    #[test]
    fn master_dispatch_requires_current_tauri_membership_and_can_always_be_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("workspace");
        let mut bridge = Bridge {
            dir: dir.path().to_owned(),
            session: Session {
                homes: json!([{"homeId":"one","kind":"workspace","path":home}]),
                ..Session::default()
            },
            terminal: None,
        };
        let get = json!({"homeId":"one"});
        let enable = json!({"homeId":"one","terminalMasterDispatch":true});
        let ready = |bridge: &mut Bridge| {
            bridge.dispatch("settings/get", get.clone()).unwrap()["masterDispatchReady"] == true
        };
        assert!(!ready(&mut bridge));
        let reason = bridge.dispatch("settings/set", enable.clone()).unwrap_err();
        assert!(reason.contains("Tauri"));
        assert!(!reason.contains(dir.path().to_str().unwrap()));
        assert!(omt_exec::rail::load(dir.path()).is_err());

        // Simulate Tauri adding a workspace, then removing it after the NSH
        // settings form was loaded.
        omt_exec::rail::save(dir.path(), &[home]).unwrap();
        assert!(ready(&mut bridge));
        bridge.dispatch("settings/set", enable.clone()).unwrap();
        omt_exec::rail::save(dir.path(), &[]).unwrap();
        assert!(bridge.dispatch("settings/set", enable).is_err());
        assert!(!ready(&mut bridge));
        let result = bridge
            .dispatch(
                "settings/set",
                json!({"homeId":"one","terminalMasterDispatch":false}),
            )
            .unwrap();
        assert_eq!(result["terminalMasterDispatch"], false);
        assert!(omt_exec::rail::load(dir.path()).unwrap().paths.is_empty());
    }

    #[test]
    fn run_actions_distinguish_retryable_failures_from_closed_history() {
        for (status, controls, review, retry) in [
            ("pending", json!(["start", "cancel"]), false, true),
            ("running", json!(["pause", "cancel"]), true, true),
            ("paused", json!(["resume", "cancel"]), true, true),
            ("interrupted", json!(["resume", "cancel"]), false, true),
            ("completed_with_failures", json!([]), false, true),
            ("completed", json!([]), false, false),
            ("canceled", json!([]), false, false),
        ] {
            let result = run_detail(json!({
                "run": {"status":status},
                "items": [
                    {"state":"awaiting_confirmation"}, {"state":"failed"},
                    {"state":"interrupted"}, {"state":"pending"}
                ]
            }))
            .unwrap();
            assert_eq!(result["allowedControls"], controls, "{status}");
            assert_eq!(result["items"][0]["canReview"], review, "{status}");
            assert_eq!(result["items"][1]["canRetry"], retry, "{status}");
            assert_eq!(result["items"][2]["canRetry"], retry, "{status}");
            assert_eq!(result["items"][3]["canRetry"], false, "{status}");
        }
    }
}
