//! U18：仅从单个已认证 exec 连接观察 Codex 当前会话选择。
//! 不保存请求正文或 provider 原始错误消息。
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionState {
    pub selection: Selection,
    pub persistence: Persistence,
    pub revision: u64,
    pub diagnostic: Option<String>,
    pub reservation: Option<Reservation>,
    /// An attempt with no observed selection retains its explicit, previously confirmed target.
    /// This is independent of the current connection's observed selection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_target: Option<String>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Selection {
    #[default]
    Unknown,
    Pending,
    Selected,
    Ambiguous,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Persistence {
    #[default]
    Unverified,
    Verified,
    Unavailable,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reservation {
    pub pid: u32,
    pub start_id: String,
}
impl Reservation {
    pub(crate) fn alive(&self) -> bool {
        crate::control::identity_alive(Some(self.pid), Some(&self.start_id))
    }
}

pub(crate) fn valid_ref(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Clone)]
pub(crate) struct Owner {
    pub runtime: PathBuf,
    pub home: String,
    pub agent: String,
    pub exec: String,
    pub pid: u32,
    pub start_id: String,
}
impl Owner {
    /// U18：仅由鉴权后的 supervisor 调用；原子写入还绑定最新活跃 exec 及其 PTY 身份。
    pub fn store(
        &self,
        state: &SessionState,
        reference: &Option<String>,
    ) -> Result<(), &'static str> {
        let mut accepted = false;
        crate::agents::update_agent(&self.runtime, &self.home, &self.agent, |agent| {
            if agent.harness != "codex"
                || agent.last_exec_id.as_deref() != Some(&self.exec)
                || !matches!(
                    agent.status,
                    crate::agents::AgentRecordStatus::Starting
                        | crate::agents::AgentRecordStatus::Running
                )
            {
                return false;
            }
            let Some(exec) = agent.execs.last_mut() else {
                return false;
            };
            if exec.exec_id != self.exec
                || exec.pid != Some(self.pid)
                || exec.process_start_id.as_ref() != Some(&self.start_id)
                || exec.role != crate::agents::ExecRole::Master
                || exec.mode != crate::agents::ExecMode::Interactive
            {
                return false;
            }
            if exec
                .codex_session
                .as_ref()
                .and_then(|s| s.reservation.as_ref())
                .is_some_and(Reservation::alive)
            {
                return false;
            }
            exec.codex_session = Some(state.clone());
            exec.harness_session_ref = reference.clone();
            accepted = true;
            true
        })
        .map_err(|_| "Codex 会话状态保存失败")?;
        if accepted {
            Ok(())
        } else {
            Err("Codex 会话已冻结或执行身份已失效")
        }
    }
    pub fn frozen(&self) -> bool {
        crate::agents::get_agent(&self.runtime, &self.home, &self.agent)
            .ok()
            .flatten()
            .and_then(|a| a.execs.into_iter().find(|e| e.exec_id == self.exec))
            .and_then(|e| e.codex_session)
            .and_then(|s| s.reservation)
            .is_some_and(|r| r.alive())
    }
}

#[derive(Clone)]
struct Pending {
    id: Value,
    expected: Option<String>,
    previous: Selection,
}
#[derive(Clone)]
pub(crate) struct Tracker {
    pub state: SessionState,
    pub reference: Option<String>,
    pending: Option<Pending>,
    expected_initial: Option<String>,
    inflight: Vec<Value>,
    auxiliary_pending: Vec<Value>,
    auxiliary_threads: Vec<String>,
    auxiliary_unsubscribe: Vec<(Value, String)>,
    // U18/评审#1：此标记仅放行首次确切恢复，不代表最新的会话选择已经收口。
    initial_resume_confirmed: bool,
}
impl Tracker {
    pub fn new(expected: Option<String>) -> Self {
        Self {
            state: SessionState::default(),
            reference: None,
            pending: None,
            initial_resume_confirmed: expected.is_none(),
            expected_initial: expected,
            inflight: Vec::new(),
            auxiliary_pending: Vec::new(),
            auxiliary_threads: Vec::new(),
            auxiliary_unsubscribe: Vec::new(),
        }
    }
    /// U18：拒绝时只向原生 TUI 返回错误，不转发该操作。
    pub fn request(
        &mut self,
        value: &Value,
        frozen: impl FnOnce() -> bool,
    ) -> Result<bool, &'static str> {
        let has_id = value.get("method").is_some() && value.get("id").is_some();
        let valid_id = value["id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= 256)
            || value["id"].as_i64().is_some()
            || value["id"].as_u64().is_some();
        if has_id && !valid_id {
            return Err("Codex 请求 ID 无效或超限");
        }
        if matches!(
            value["method"].as_str(),
            Some("thread/start" | "thread/resume")
        ) && !valid_id
        {
            return Err("Codex 会话请求缺少有效 ID");
        }
        if has_id && (self.inflight.len() >= 128 || self.inflight.contains(&value["id"])) {
            return Err("Codex 请求 ID 重复或待处理请求过多");
        }
        let result = self.request_inner(value, frozen);
        if result.is_ok() && has_id {
            self.inflight.push(value["id"].clone());
        }
        result
    }
    fn request_inner(
        &mut self,
        value: &Value,
        frozen: impl FnOnce() -> bool,
    ) -> Result<bool, &'static str> {
        let method = value["method"].as_str().unwrap_or("");
        let params = &value["params"];
        if method == "thread/fork" {
            return Err("OMT Codex 主控暂不支持 fork 会话");
        }
        if method == "thread/start" && params["ephemeral"] == true {
            // U18/评审#5：只限制活跃 ID 与待建请求；满额在转发前局部拒绝。
            if self.auxiliary_threads.len() + self.auxiliary_pending.len() >= 64 {
                return Err("Codex 辅助会话请求过多");
            }
            self.auxiliary_pending.push(value["id"].clone());
            return Ok(false);
        }
        if method == "thread/unsubscribe" && value.get("id").is_some() {
            if let Some(thread) = params["threadId"].as_str() {
                if self.auxiliary_threads.iter().any(|id| id == thread) {
                    self.auxiliary_unsubscribe
                        .push((value["id"].clone(), thread.to_string()));
                }
            }
        }
        if method == "turn/start"
            && !self
                .auxiliary_threads
                .iter()
                .any(|id| Some(id.as_str()) == params["threadId"].as_str())
            && (!self.initial_resume_confirmed
                || self.pending.is_some()
                || params["threadId"].as_str() != self.reference.as_deref())
        {
            return Err("OMT Codex 主控尚未确认此会话；拒绝提交");
        }
        if !matches!(method, "thread/start" | "thread/resume") {
            return Ok(false);
        }
        if method == "thread/resume" && params["ephemeral"] == true {
            return Err("OMT Codex 恢复不支持辅助会话");
        }
        if frozen() {
            return Err("OMT 正在恢复此会话；暂不能切换");
        }
        if self.pending.is_some() {
            return Err("OMT 不支持同时切换多个 Codex 会话");
        }
        let expected = if method == "thread/resume" {
            if params.get("path").is_some_and(|p| !p.is_null())
                || params.get("history").is_some_and(|p| !p.is_null())
            {
                return Err("OMT Codex 恢复仅支持确切 threadId");
            }
            let id = params["threadId"]
                .as_str()
                .filter(|id| valid_ref(id))
                .ok_or("Codex 恢复缺少有效 threadId")?;
            Some(id.to_string())
        } else {
            None
        };
        if !self.initial_resume_confirmed
            && (expected.is_none() || expected != self.expected_initial)
        {
            return Err("Codex 必须恢复指定会话；拒绝新建或切换");
        }
        self.pending = Some(Pending {
            id: value["id"].clone(),
            expected,
            previous: self.state.selection,
        });
        self.state.selection = Selection::Pending;
        self.state.revision += 1;
        self.state.diagnostic = None;
        Ok(true)
    }
    fn release_auxiliary(&mut self, thread: &str) {
        self.auxiliary_threads.retain(|id| id != thread);
        // U18/评审#5：旧生命周期迟到的退订响应不能释放同 ID 的新会话。
        self.auxiliary_unsubscribe.retain(|(_, id)| id != thread);
    }
    pub fn response(&mut self, value: &Value) -> Result<bool, &'static str> {
        // U18/评审#5：仅处理已认证服务连接的通知；通知永不改变主会话选择。
        if value["method"] == "thread/closed" && value.get("id").is_none() {
            if let Some(thread) = value["params"]["threadId"].as_str() {
                self.release_auxiliary(thread);
            }
        }
        if value.get("method").is_some() {
            return Ok(false);
        }
        let Some(position) = self.inflight.iter().position(|id| *id == value["id"]) else {
            return Ok(false);
        };
        self.inflight.remove(position);
        if let Some(index) = self
            .auxiliary_pending
            .iter()
            .position(|id| *id == value["id"])
        {
            self.auxiliary_pending.remove(index);
            if value.get("error").is_some() {
                if value.get("result").is_some() {
                    return Err("Codex 辅助会话响应互相矛盾");
                }
                return Ok(false);
            }
            let thread = &value["result"]["thread"];
            // U18/评审#4：兼容省略字段的响应，仅因关联请求已明确 ephemeral=true；
            // 这不等同于服务端验证，U19 须核对真实协议；任何显式矛盾均拒绝授权。
            if thread.get("ephemeral").is_some_and(|value| value != true) {
                return Err("Codex 辅助会话响应不是临时会话");
            }
            let id = thread["id"]
                .as_str()
                .filter(|id| valid_ref(id))
                .ok_or("Codex 辅助会话响应缺少有效引用")?;
            if !self.auxiliary_threads.iter().any(|active| active == id) {
                self.auxiliary_threads.push(id.to_string());
            }
            return Ok(false);
        }
        if let Some(index) = self
            .auxiliary_unsubscribe
            .iter()
            .position(|(id, _)| *id == value["id"])
        {
            let (_, thread) = self.auxiliary_unsubscribe.remove(index);
            if value.get("error").is_none()
                && matches!(
                    value["result"]["status"].as_str(),
                    Some("unsubscribed" | "notSubscribed" | "notLoaded")
                )
            {
                self.release_auxiliary(&thread);
            }
            return Ok(false);
        }
        if !self.pending.as_ref().is_some_and(|p| p.id == value["id"]) {
            return Ok(false);
        }
        let pending = self.pending.take().unwrap();
        self.state.revision += 1;
        if value.get("error").is_some() {
            self.state.selection = pending.previous;
            self.state.diagnostic = Some("selectionFailed".into());
            if !self.initial_resume_confirmed {
                return Err("Codex 指定会话恢复失败");
            }
            return Ok(true);
        }
        let reference = value["result"]["thread"]["id"]
            .as_str()
            .filter(|id| valid_ref(id));
        if value["result"]["thread"]["ephemeral"] == true
            || reference.is_none()
            || pending
                .expected
                .as_deref()
                .is_some_and(|id| Some(id) != reference)
        {
            self.state.selection = Selection::Ambiguous;
            self.state.diagnostic = Some("invalidSelection".into());
            return Err("Codex 会话响应无法确认指定引用");
        }
        self.reference = reference.map(str::to_string);
        self.state.selection = Selection::Selected;
        self.state.persistence = Persistence::Unverified;
        self.state.diagnostic = None;
        self.initial_resume_confirmed = true;
        Ok(true)
    }
    pub fn finish(&mut self) -> Result<(), &'static str> {
        // U18/评审#1：历史成功或新启动的授权默认值不能掩盖 Pending/首次选择失败。
        // 已拒绝的普通切换会回到 Selected，仍可正常退出并保留上一确切引用。
        if self.initial_resume_confirmed
            && self.pending.is_none()
            && self.state.selection == Selection::Selected
            && self.reference.as_deref().is_some_and(valid_ref)
        {
            return Ok(());
        }
        self.state.persistence = Persistence::Unavailable;
        self.state.diagnostic = Some("incompleteSelection".into());
        self.state.revision += 1;
        Err("Codex 当前会话选择未确认，无法成功结束")
    }
    pub fn rejection(value: &Value, reason: &str) -> Value {
        json!({"id": value["id"], "error": {"code": -32600, "message": reason}})
    }
}

pub(crate) fn reference(exec: &crate::agents::ExecRecord) -> Result<&str, String> {
    let state = exec
        .codex_session
        .as_ref()
        .ok_or("Codex 当前会话引用尚未确认，无法恢复")?;
    if state.reservation.as_ref().is_some_and(Reservation::alive) {
        return Err("Codex 会话正在恢复".into());
    }
    if state.selection == Selection::Unknown
        && state.revision == 0
        && exec.harness_session_ref.is_none()
    {
        if let Some(target) = state.resume_target.as_deref().filter(|id| valid_ref(id)) {
            return Ok(target);
        }
    }
    if state.selection != Selection::Selected {
        return Err("Codex 当前会话未确认或正在切换，无法恢复".into());
    }
    exec.harness_session_ref
        .as_deref()
        .filter(|id| valid_ref(id))
        .ok_or_else(|| "Codex 当前会话引用缺失或无效，无法恢复".into())
}

pub(crate) struct ResumeGuard {
    runtime: PathBuf,
    home: String,
    agent: String,
    exec: String,
    reservation: Reservation,
}
impl ResumeGuard {
    pub fn acquire(
        runtime: &Path,
        home: &str,
        agent: &str,
        expected: &crate::agents::ExecRecord,
    ) -> Result<Self, String> {
        let reservation = Reservation {
            pid: std::process::id(),
            start_id: crate::executor::process_start_identity(std::process::id())?,
        };
        let mut accepted = false;
        crate::agents::update_agent(runtime, home, agent, |a| {
            if a.last_exec_id.as_deref() != Some(&expected.exec_id) {
                return false;
            }
            recover_startup_target(runtime, home, a);
            let Some(exec) = a.execs.last_mut() else {
                return false;
            };
            if exec.codex_session != expected.codex_session
                || exec.harness_session_ref != expected.harness_session_ref
            {
                return false;
            }
            let Some(state) = exec.codex_session.as_mut() else {
                return false;
            };
            state.reservation = Some(reservation.clone());
            state.persistence = Persistence::Verified;
            state.diagnostic = None;
            accepted = true;
            true
        })?;
        if !accepted {
            return Err("Codex 当前会话已变化，请重新尝试恢复".into());
        }
        Ok(Self {
            runtime: runtime.into(),
            home: home.into(),
            agent: agent.into(),
            exec: expected.exec_id.clone(),
            reservation,
        })
    }
}
impl Drop for ResumeGuard {
    fn drop(&mut self) {
        let _ =
            crate::agents::update_exec(&self.runtime, &self.home, &self.agent, &self.exec, |e| {
                if let Some(s) = e.codex_session.as_mut() {
                    if s.reservation.as_ref() == Some(&self.reservation) {
                        s.reservation = None;
                    }
                }
            });
    }
}

/// Recover only a failed attempt with no observed selection, using its own explicit target.
/// The bridge stores each selection request before forwarding it to the app-server.
/// Older confirmed executions prove that target's provenance, never select a fallback.
pub(crate) fn recover_startup_target(
    runtime: &Path,
    home: &str,
    agent: &mut crate::agents::AgentRecord,
) {
    use crate::agents::{AgentRecordStatus, ExecMode, ExecRole};
    if agent.harness != "codex" || agent.status != AgentRecordStatus::Failed {
        return;
    }
    let Some((exec, previous_execs)) = agent.execs.split_last_mut() else {
        return;
    };
    if agent.last_exec_id.as_deref() != Some(&exec.exec_id)
        || exec.mode != ExecMode::Interactive
        || exec.role != ExecRole::Master
        || exec.codex_session.is_some()
        || exec.harness_session_ref.is_some()
    {
        return;
    }
    let confirmed_refs = || {
        previous_execs
            .iter()
            .filter(|previous| {
                previous.exec_id != exec.exec_id
                    && previous.mode == ExecMode::Interactive
                    && previous.role == ExecRole::Master
                    && previous
                        .codex_session
                        .as_ref()
                        .is_some_and(|state| state.selection == Selection::Selected)
            })
            .filter_map(|previous| previous.harness_session_ref.as_deref())
            .filter(|id| valid_ref(id))
    };
    if confirmed_refs().next().is_none() {
        return;
    }
    let Ok(dir) = crate::layout::agent_dir(runtime, home, &agent.id) else {
        return;
    };
    if crate::layout::validate_segment("exec id", &exec.exec_id).is_err() {
        return;
    }
    let path = crate::layout::exec_file(&dir, &exec.exec_id, crate::layout::ExecFile::Spec);
    let Ok(spec) = crate::spec::LaunchSpec::read(&path) else {
        return;
    };
    if spec.home_id != home
        || spec.agent_id != agent.id
        || spec.exec_id != exec.exec_id
        || spec.harness != "codex"
        || spec.role != ExecRole::Master
        || !spec.mode.is_interactive()
    {
        return;
    }
    let Some(target) = spec.resume_session.filter(|id| valid_ref(id)) else {
        return;
    };
    if !confirmed_refs().any(|reference| reference == target) {
        return;
    }
    exec.codex_session = Some(SessionState {
        resume_target: Some(target),
        diagnostic: Some("resumeNotSelected".into()),
        ..SessionState::default()
    });
}

/// U18：只读已存数据，不加载或恢复 thread；不注入 OMT MCP/hook 或执行身份。
/// 只读边界依赖 provider API 契约，不能靠配置覆盖推断。
pub(crate) fn probe(runtime: &Path, home: &Path, reference: &str) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    if !valid_ref(reference) {
        return Err("Codex 会话引用无效".into());
    }
    let plan = omt_harness::harness::resolve_launch(runtime, "codex")
        .map_err(|_| "Codex 恢复预检配置不可用")?;
    struct Probe(std::process::Child);
    impl Drop for Probe {
        fn drop(&mut self) {
            // U18：组长先退出时也清理探针专属组；目标从自建子进程取得，不接受调用方 PID。
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
            let _ = self.0.wait();
        }
    }
    let mut command = Command::new(&plan.program);
    command
        .args(crate::codex_master::config_overrides(&plan)?)
        .args(["app-server", "--listen", "stdio://"])
        .current_dir(crate::executor::workspace_root_of(home))
        // U18/评审#6：配置独有的宿主标记也必须剔除，不能只遍历继承环境。
        .envs(
            plan.sanitized_env()
                .into_iter()
                .filter(|(key, _)| !crate::launch::is_host_session_env(key)),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    for (key, _) in std::env::vars_os() {
        if crate::launch::is_host_session_env(&key.to_string_lossy()) {
            command.env_remove(key);
        }
    }
    for key in [
        "OMT_MASTER_EXEC",
        "OMT_EXEC_ID",
        "OMT_CODEX_REMOTE_TOKEN",
        "OMT_RUNTIME_DIR",
    ] {
        command.env_remove(key);
    }
    let mut process = Probe(command.spawn().map_err(|_| "Codex 恢复预检启动失败")?);
    let output = process.0.stdout.take().ok_or("Codex 恢复预检输出不可用")?;
    let (send, recv) = std::sync::mpsc::sync_channel(4);
    std::thread::spawn(move || {
        let mut reader = BufReader::new(output);
        loop {
            let mut line = String::new();
            let read = reader.by_ref().take(1024 * 1024).read_line(&mut line);
            let value = match read {
                Ok(0) | Err(_) => None,
                Ok(_) if !line.ends_with('\n') => None,
                Ok(_) => serde_json::from_str::<Value>(&line).ok(),
            };
            let ended = value.is_none();
            if send.send(value).is_err() || ended {
                break;
            }
        }
    });
    let mut input = process.0.stdin.take().ok_or("Codex 恢复预检输入不可用")?;
    let write = |input: &mut std::process::ChildStdin, value: Value| -> Result<(), String> {
        writeln!(input, "{value}").map_err(|_| "Codex 恢复预检输入失败".into())
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    let reply = |id: i64| -> Result<Value, String> {
        loop {
            if Instant::now() >= deadline {
                return Err("Codex 恢复预检超时".into());
            }
            let value = recv
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| "Codex 恢复预检超时")?
                .ok_or("Codex 恢复预检服务已关闭")?;
            if value.get("method").is_some() {
                continue;
            }
            if value["id"] == id {
                return Ok(value);
            }
        }
    };
    write(
        &mut input,
        json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "omt-resume-check", "version": "1"}}}),
    )?;
    if reply(1)?.get("error").is_some() {
        return Err("Codex 恢复预检初始化失败".into());
    }
    write(&mut input, json!({"method": "initialized"}))?;
    write(
        &mut input,
        json!({"id": 2, "method": "thread/read", "params": {"threadId": reference}}),
    )?;
    let value = reply(2)?;
    if value.get("error").is_some() {
        return Err("Codex 当前会话尚未保存或已不可用，无法恢复".into());
    }
    if value["result"]["thread"]["id"].as_str() != Some(reference)
        || value["result"]["thread"]["ephemeral"] != false
    {
        return Err("Codex 恢复预检未返回指定会话".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn start(id: i64) -> Value {
        json!({"id":id,"method":"thread/start","params":{"ephemeral":false}})
    }
    fn selected(id: i64, thread: &str) -> Value {
        json!({"id":id,"result":{"thread":{"id":thread}}})
    }
    fn auxiliary_start(id: i64) -> Value {
        json!({"id":id,"method":"thread/start","params":{"ephemeral":true}})
    }
    fn turn(id: i64, thread: &str) -> Value {
        json!({"id":id,"method":"turn/start","params":{"threadId":thread}})
    }
    fn unsubscribe(id: i64, thread: &str) -> Value {
        json!({"id":id,"method":"thread/unsubscribe","params":{"threadId":thread}})
    }
    #[test]
    fn auxiliary_contradictions_never_authorize_before_exact_resume() {
        for ephemeral in [json!(false), json!(null), json!("true"), json!(1)] {
            let mut t = Tracker::new(Some("exact".into()));
            t.request(&auxiliary_start(1), || false).unwrap();
            assert!(t
                .response(&json!({"id":1,"result":{"thread":{"id":"other","ephemeral":ephemeral}}}))
                .is_err());
            assert!(t.request(&turn(2, "other"), || false).is_err());
            assert!(!t.initial_resume_confirmed);
            assert!(t.reference.is_none());
        }
        let mut t = Tracker::new(Some("exact".into()));
        t.request(&auxiliary_start(1), || false).unwrap();
        assert!(t.response(&json!({"id":1,"error":{"code":-1},"result":{"thread":{"id":"other","ephemeral":true}}})).is_err());
        assert!(t.request(&turn(2, "other"), || false).is_err());
    }
    #[test]
    fn auxiliary_missing_ephemeral_requires_correlated_explicit_request() {
        let mut t = Tracker::new(Some("exact".into()));
        t.response(&selected(1, "other")).unwrap();
        assert!(t.request(&turn(2, "other"), || false).is_err());
        t.request(&auxiliary_start(1), || false).unwrap();
        t.response(&selected(1, "other")).unwrap();
        assert!(t.request(&turn(2, "other"), || false).is_ok());
        assert!(!t.initial_resume_confirmed);
        assert!(t.request(&turn(3, "exact"), || false).is_err());
    }
    #[test]
    fn auxiliary_closed_and_unsubscribed_slots_can_be_reused_over_lifetime() {
        let mut t = Tracker::new(None);
        t.request(&start(1000), || false).unwrap();
        t.response(&selected(1000, "primary")).unwrap();
        for n in 0..150 {
            let thread = format!("aux-{n}");
            t.request(&auxiliary_start(1), || false).unwrap();
            t.response(&selected(1, &thread)).unwrap();
            if n % 2 == 0 {
                t.response(&json!({"method":"thread/closed","params":{"threadId":thread}}))
                    .unwrap();
            } else {
                t.request(&unsubscribe(2, &thread), || false).unwrap();
                let status = ["unsubscribed", "notSubscribed", "notLoaded"][n as usize % 3];
                t.response(&json!({"id":2,"result":{"status":status}}))
                    .unwrap();
            }
            assert!(t.request(&turn(3, &thread), || false).is_err());
            assert!(t.auxiliary_threads.is_empty());
            assert_eq!(t.reference.as_deref(), Some("primary"));
        }
    }
    #[test]
    fn auxiliary_capacity_counts_live_distinct_plus_pending_and_rejects_locally() {
        let mut t = Tracker::new(None);
        t.request(&start(1000), || false).unwrap();
        t.response(&selected(1000, "primary")).unwrap();
        for n in 0..63 {
            t.request(&auxiliary_start(n), || false).unwrap();
            t.response(&selected(n, &format!("aux-{n}"))).unwrap();
        }
        t.request(&auxiliary_start(70), || false).unwrap();
        assert!(t.request(&auxiliary_start(71), || false).is_err());
        assert!(!t.inflight.contains(&json!(71)));
        t.response(&selected(70, "aux-0")).unwrap();
        assert_eq!(t.auxiliary_threads.len(), 63);
        t.request(&auxiliary_start(71), || false).unwrap();
        t.response(&selected(71, "aux-63")).unwrap();
        assert!(t.request(&auxiliary_start(72), || false).is_err());
        assert!(t.request(&turn(73, "primary"), || false).is_ok());
        assert!(t.finish().is_ok());
    }
    #[test]
    fn auxiliary_release_requires_correlated_success_or_server_notification() {
        let mut t = Tracker::new(None);
        for (id, thread) in [(1, "aux-a"), (2, "aux-b")] {
            t.request(&auxiliary_start(id), || false).unwrap();
            t.response(&selected(id, thread)).unwrap();
        }
        t.response(&json!({"id":3,"result":{"status":"unsubscribed"}}))
            .unwrap();
        t.request(&unsubscribe(3, "aux-a"), || false).unwrap();
        t.response(&json!({"id":3,"error":{"code":-1},"result":{"status":"unsubscribed"}}))
            .unwrap();
        t.request(&unsubscribe(4, "aux-a"), || false).unwrap();
        t.response(&json!({"id":4,"result":{"status":"unknown"}}))
            .unwrap();
        t.response(&json!({"id":5,"method":"thread/closed","params":{"threadId":"aux-a"}}))
            .unwrap();
        assert_eq!(t.auxiliary_threads.len(), 2);
        t.request(&unsubscribe(5, "aux-a"), || false).unwrap();
        t.response(&json!({"id":5,"result":{"status":"unsubscribed"}}))
            .unwrap();
        assert_eq!(t.auxiliary_threads, vec!["aux-b"]);
        t.request(&unsubscribe(6, "aux-b"), || false).unwrap();
        t.response(&json!({"method":"thread/closed","params":{"threadId":"aux-b"}}))
            .unwrap();
        t.request(&auxiliary_start(7), || false).unwrap();
        t.response(&selected(7, "aux-b")).unwrap();
        t.response(&json!({"id":6,"result":{"status":"unsubscribed"}}))
            .unwrap();
        assert_eq!(t.auxiliary_threads, vec!["aux-b"]);
    }
    #[test]
    fn completion_requires_a_settled_current_selection() {
        // U18/评审#1：新启动的初始恢复闸门已放行，但完全没有选择也不能成功完成。
        let mut fresh = Tracker::new(None);
        assert!(fresh.finish().is_err());
        assert_eq!(fresh.state.persistence, Persistence::Unavailable);
        assert_eq!(
            fresh.state.diagnostic.as_deref(),
            Some("incompleteSelection")
        );

        let mut t = Tracker::new(Some("exact".into()));
        t.request(
            &json!({"id":1,"method":"thread/resume","params":{"threadId":"exact"}}),
            || false,
        )
        .unwrap();
        t.response(&selected(1, "exact")).unwrap();
        assert!(t.finish().is_ok());
        t.request(&start(2), || false).unwrap();
        assert!(t.clone().finish().is_err());
        t.response(&json!({"id":2,"error":{"message":"SECRET"}}))
            .unwrap();
        assert!(t.finish().is_ok());
        assert_eq!(t.reference.as_deref(), Some("exact"));
    }
    #[test]
    fn correlated_selection_excludes_notifications_prefetch_auxiliary_and_errors() {
        let mut t = Tracker::new(None);
        t.request(&start(1), || false).unwrap();
        assert!(!t.response(&selected(2, "foreign")).unwrap());
        assert!(!t
            .response(&json!({"method":"thread/started","params":{"thread":{"id":"foreign"}}}))
            .unwrap());
        assert!(t.request(&start(2), || false).is_err());
        t.response(&selected(1, "primary")).unwrap();
        assert!(!t
            .request(
                &json!({"id":2,"method":"thread/read","params":{"threadId":"foreign"}}),
                || false
            )
            .unwrap());
        t.response(&selected(2, "foreign")).unwrap();
        t.request(
            &json!({"id":3,"method":"thread/start","params":{"ephemeral":true}}),
            || false,
        )
        .unwrap();
        t.response(&selected(3, "auxiliary")).unwrap();
        assert!(t
            .request(
                &json!({"id":4,"method":"turn/start","params":{"threadId":"auxiliary"}}),
                || false
            )
            .is_ok());
        assert_eq!(t.reference.as_deref(), Some("primary"));
        t.request(&start(5), || false).unwrap();
        t.response(&json!({"id":5,"error":{"message":"SECRET"}}))
            .unwrap();
        assert_eq!(t.reference.as_deref(), Some("primary"));
        assert_eq!(t.state.selection, Selection::Selected);
        assert_eq!(t.state.diagnostic.as_deref(), Some("selectionFailed"));
        t.state.persistence = Persistence::Verified;
        t.request(&start(6), || false).unwrap();
        t.response(&selected(6, "empty-new")).unwrap();
        assert_eq!(t.reference.as_deref(), Some("empty-new"));
        assert_eq!(t.state.persistence, Persistence::Unverified);
    }
    #[test]
    fn initial_resume_cannot_submit_start_change_id_or_use_history_and_fork() {
        let mut t = Tracker::new(Some("exact".into()));
        assert!(t.request(&start(1), || false).is_err());
        for method in ["turn/start", "thread/fork"] {
            assert!(t
                .request(
                    &json!({"id":1,"method":method,"params":{"threadId":"exact"}}),
                    || false
                )
                .is_err());
        }
        assert!(t.request(&json!({"id":1,"method":"thread/resume","params":{"threadId":"exact","path":"/somewhere"}}), || false).is_err());
        t.request(
            &json!({"id":1,"method":"thread/resume","params":{"threadId":"exact"}}),
            || false,
        )
        .unwrap();
        assert!(t
            .request(&json!({"id":1,"method":"thread/read"}), || false)
            .is_err());
        assert!(t.response(&selected(1, "other")).is_err());
        assert_eq!(t.state.selection, Selection::Ambiguous);
        assert!(!t.initial_resume_confirmed);
    }
    #[test]
    fn malformed_and_oversized_request_ids_and_option_like_refs_are_rejected() {
        for id in [json!(null), json!(true), json!(1.5), json!("x".repeat(257))] {
            let mut tracker = Tracker::new(None);
            assert!(tracker
                .request(
                    &json!({"id":id,"method":"thread/start","params":{"ephemeral":true}}),
                    || false
                )
                .is_err());
        }
        for reference in ["-last", "---", "_", ""] {
            assert!(!valid_ref(reference));
        }
        let mut tracker = Tracker::new(None);
        assert!(tracker.request(&json!({"id":1,"method":"thread/resume","params":{"threadId":"primary","ephemeral":true}}), || false).is_err());
    }
    fn seeded() -> (tempfile::TempDir, crate::agents::AgentRecord) {
        let tmp = tempfile::tempdir().unwrap();
        let agent = crate::agents::register_agent(
            tmp.path(),
            "h_test",
            "codex",
            crate::agents::NewExec {
                exec_id: "exec-one".into(),
                node_id: None,
                run_id: None,
                binary_path: None,
                binary_args: vec![],
                model: None,
                launched_by: None,
                parent: None,
                mode: crate::agents::ExecMode::Interactive,
                role: crate::agents::ExecRole::Master,
            },
        )
        .unwrap();
        crate::agents::update_exec(tmp.path(), "h_test", &agent.id, "exec-one", |e| {
            e.harness_session_ref = Some("exact".into());
            e.codex_session = Some(SessionState {
                selection: Selection::Selected,
                ..Default::default()
            });
            e.pid = Some(std::process::id());
            e.process_start_id = crate::executor::process_start_identity(std::process::id()).ok();
        })
        .unwrap();
        let agent = crate::agents::get_agent(tmp.path(), "h_test", &agent.id)
            .unwrap()
            .unwrap();
        (tmp, agent)
    }
    #[test]
    fn reservation_is_exclusive_rolls_back_and_reclaims_dead_owner() {
        let (tmp, a) = seeded();
        let e = a.execs.last().unwrap();
        let owner = Owner {
            runtime: tmp.path().into(),
            home: "h_test".into(),
            agent: a.id.clone(),
            exec: e.exec_id.clone(),
            pid: std::process::id(),
            start_id: e.process_start_id.clone().unwrap(),
        };
        let guard = ResumeGuard::acquire(tmp.path(), "h_test", &a.id, e).unwrap();
        assert!(ResumeGuard::acquire(tmp.path(), "h_test", &a.id, e).is_err());
        assert!(owner
            .store(e.codex_session.as_ref().unwrap(), &e.harness_session_ref)
            .is_err());
        assert!(Tracker::new(None)
            .request(&start(1), || owner.frozen())
            .is_err());
        drop(guard);
        let a = crate::agents::get_agent(tmp.path(), "h_test", &a.id)
            .unwrap()
            .unwrap();
        assert!(reference(a.execs.last().unwrap()).is_ok());
        crate::agents::update_exec(tmp.path(), "h_test", &a.id, "exec-one", |e| {
            e.codex_session.as_mut().unwrap().reservation = Some(Reservation {
                pid: std::process::id(),
                start_id: "dead-process-identity".into(),
            })
        })
        .unwrap();
        let a = crate::agents::get_agent(tmp.path(), "h_test", &a.id)
            .unwrap()
            .unwrap();
        assert!(reference(a.execs.last().unwrap()).is_ok());
        let _guard =
            ResumeGuard::acquire(tmp.path(), "h_test", &a.id, a.execs.last().unwrap()).unwrap();
    }
    #[test]
    fn stale_or_other_exec_writer_and_changed_selection_cannot_win() {
        let (tmp, a) = seeded();
        let e = a.execs.last().unwrap();
        let mut owner = Owner {
            runtime: tmp.path().into(),
            home: "h_test".into(),
            agent: a.id.clone(),
            exec: e.exec_id.clone(),
            pid: std::process::id(),
            start_id: e.process_start_id.clone().unwrap(),
        };
        owner.exec = "other-exec".into();
        assert!(owner
            .store(e.codex_session.as_ref().unwrap(), &Some("forged".into()))
            .is_err());
        owner.exec = e.exec_id.clone();
        crate::agents::update_exec(tmp.path(), "h_test", &a.id, &e.exec_id, |e| {
            e.codex_session.as_mut().unwrap().revision += 1
        })
        .unwrap();
        assert!(ResumeGuard::acquire(tmp.path(), "h_test", &a.id, e).is_err());
        crate::agents::update_agent(tmp.path(), "h_test", &a.id, |a| {
            a.last_exec_id = Some("new-exec".into());
            true
        })
        .unwrap();
        assert!(owner
            .store(e.codex_session.as_ref().unwrap(), &Some("forged".into()))
            .is_err());
        assert!(ResumeGuard::acquire(tmp.path(), "h_test", &a.id, e).is_err());
    }
}
