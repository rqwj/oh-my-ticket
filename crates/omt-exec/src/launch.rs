//! launcher（设计 §3.2「启动」+ 计划 P-3 / P-5）：发起方进程内执行派发链的
//! daemon 侧步骤（①–⑥ 由 `executor::dispatch_daemon_side` 提供，含补偿
//! 表），写 spec，以 setsid 拉起 `omt exec-shim`，等 shim 报告就绪后返回。
//! 发起方此后可以退出，执行继续。

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use omt_harness::atomic_json::OpenOptionsUnix;
use omt_harness::harness;

use crate::agents::{self, AgentRecordStatus};
use crate::executor::{
    compensate_new_run, dispatch_daemon_side, fail_and_compensate, DaemonRpc, ExecStartOutcome,
};
use crate::layout::{self, ExecFile};
use crate::spec::{LaunchSpec, SPEC_SCHEMA_VERSION};

const READY_TIMEOUT: Duration = Duration::from_secs(30);

pub struct LaunchRequest<'a> {
    pub runtime_dir: &'a Path,
    /// `omt` 二进制：既是 shim，也是注入给 harness 的 MCP 桥
    pub omt_bin: &'a Path,
    pub home_id: &'a str,
    /// `.omt` 目录（Q-3：CLI/MCP 发起时取自 daemon 的 homeId→path 映射）
    pub home_path: &'a Path,
    /// Q-9：派发目标（取代原 node_id）
    pub target: crate::executor::LaunchTarget<'a>,
    /// Q-2 / Q-4：发起方；非 Desktop 时跳过 node/execute 并受 policy 约束（A3）
    pub origin: crate::policy::LaunchOrigin,
    pub harness: &'a str,
    pub unattended: bool,
    pub model: Option<&'a str>,
    pub resume_session: Option<&'a str>,
    pub target_agent_id: Option<&'a str>,
    /// KTD8：父 agent（master 派发时由服务端从已校验身份推导；仅新建
    /// agent 时写入，续跑沿用既有父关系）
    pub parent: Option<crate::agents::AgentParent>,
    /// KTD5：`None` = 不限时（desktop.json 里对应项为 null 时）
    pub max_duration: Option<Duration>,
    /// KTD4：承载形态（interactive 携带初始 cols/rows；默认 headless）
    pub mode: crate::spec::LaunchMode,
    /// KTD4：角色（默认 worker）。
    pub role: crate::agents::ExecRole,
    /// KTD7：Mcp 来源且调用方是**已校验**的终端主 agent 身份（local::exec_start
    /// 完成 KTD6 校验后置 true）——launch 闸门的授权读 desktop.json 的
    /// terminalMasterDispatch 而非 allowFromMcp。
    pub master_dispatch: bool,
}

enum Ready {
    Spawned,
    Failed(String),
    /// §41：harness 拉起前 agent 已被停止（Killed）——只补偿 run，不落 Failed
    Stopped,
    Timeout,
}

const LAUNCH_LOCK_TIMEOUT: Duration = Duration::from_secs(60);

/// A3：policy 拒绝 / 无效时的错误文本前缀；LocalImpl 经
/// problem_from_launch_error 还原为结构化 Problem。
fn policy_err(problem: omt_domain::error::Problem) -> String {
    format!("{}:{}", problem.code, problem.message)
}

fn denial_err(d: crate::policy::PolicyDenial) -> String {
    format!("POLICY_DENIED:{}:{}", d.field, d.reason)
}

/// `"CODE:field:message"` / `"CODE:message"` / 其他 → ("LAUNCH_FAILED", 原文, None)。
pub fn problem_from_launch_error(err: &str) -> (&'static str, String, Option<String>) {
    if let Some(rest) = err.strip_prefix("POLICY_DENIED:") {
        if let Some((field, message)) = rest.split_once(':') {
            return (
                "POLICY_DENIED",
                message.to_string(),
                Some(field.to_string()),
            );
        }
    }
    if let Some(rest) = err.strip_prefix("POLICY_INVALID:") {
        return ("POLICY_INVALID", rest.to_string(), None);
    }
    ("LAUNCH_FAILED", err.to_string(), None)
}

/// Every launch checks shared capabilities before daemon/persistence effects.
/// Resume must check before stopping the existing exec.
pub(crate) fn ensure_execution_supported(
    mode: &crate::spec::LaunchMode,
    role: crate::agents::ExecRole,
    harness: &str,
) -> Result<(), String> {
    use crate::agents::ExecRole;
    use crate::spec::LaunchMode;
    use harness::HarnessExecution;
    let execution = match (mode, role) {
        (LaunchMode::GitHub, _) => return Err("请从本地 GitHub 预览确认派工".into()),
        (LaunchMode::Interactive { .. }, ExecRole::Master) => HarnessExecution::InteractiveMaster,
        (LaunchMode::Interactive { .. }, ExecRole::Takeover) => {
            HarnessExecution::InteractiveTakeover
        }
        // Legacy interactive workers must not bypass worker capabilities.
        _ => HarnessExecution::HeadlessWorker,
    };
    if let Some(d) = harness::descriptor_of(harness) {
        harness::check_execution_supported(d, execution)
            .map_err(|reason| format!("{harness} 不支持此执行模式：{reason}"))?;
    }
    Ok(())
}

pub fn start(rpc: DaemonRpc<'_>, req: &LaunchRequest<'_>) -> Result<ExecStartOutcome, String> {
    start_inner(rpc, req, false)
}

fn preflight_resume(req: &LaunchRequest<'_>, resume_prevalidated: bool) -> Result<(), String> {
    // U18 probes the interactive app-server session contract. Headless exec
    // resume uses the provider's exec protocol and must not start app-server.
    if req.harness == "codex" && req.mode.is_interactive() && !resume_prevalidated {
        if let Some(reference) = req.resume_session {
            crate::codex_session::probe(req.runtime_dir, req.home_path, reference)?;
        }
    }
    Ok(())
}

fn start_inner(
    rpc: DaemonRpc<'_>,
    req: &LaunchRequest<'_>,
    resume_prevalidated: bool,
) -> Result<ExecStartOutcome, String> {
    ensure_execution_supported(&req.mode, req.role, req.harness)?;
    if let Some(model) = req.model {
        harness::validate_model_id(model)?;
    }
    if let Some(session) = req.resume_session {
        harness::validate_model_id(session)?;
    }
    let runtime_dir = req.runtime_dir;
    let home_id = req.home_id;
    // Q-4：policy 只约束 CLI/MCP；先于任何 daemon 调用判定（被拒不留痕）。
    // KTD7 / §89 F-TERM-105：master 派发（调用方已完成 KTD6 校验，MCP 桥
    // 或 master 自己的 CLI）**不论来源**都读 terminalMasterDispatch；其余照旧。
    let policy = match req.origin {
        crate::policy::LaunchOrigin::Desktop if !req.master_dispatch => None,
        _ if req.master_dispatch => {
            let policy = crate::policy::load(runtime_dir).map_err(policy_err)?;
            let settings = crate::desktop_settings::load(runtime_dir).settings;
            crate::policy::check_launch_master(&settings, &policy, req.harness)
                .map_err(denial_err)?;
            Some(policy)
        }
        _ => {
            let policy = crate::policy::load(runtime_dir).map_err(policy_err)?;
            crate::policy::check_launch(&policy, req.origin, req.harness).map_err(denial_err)?;
            Some(policy)
        }
    };
    let max_duration = match &policy {
        // CLI / MCP：policy.maxDurationSec 恒有值，结果恒为 Some（policy
        // 上限不放大请求值）
        Some(p) => Some(crate::policy::effective_max_duration(p, req.max_duration)),
        // 桌面端：desktop.json 的 desktopMaxDurationSec（null = 不限时），
        // 调用方已读好放进来
        None => req.max_duration,
    };
    preflight_resume(req, resume_prevalidated)?;
    // Q-6：跨进程派发锁——并发计数与登记、spawn_shim、身份记录同在锁内；
    // wait_ready 之前释放（§39：锁不再覆盖 30s 就绪等待）
    let launch_lock = omt_harness::atomic_json::lock_exclusive(
        &layout::launch_lock_file(runtime_dir),
        LAUNCH_LOCK_TIMEOUT,
    )?;
    if let Some(p) = &policy {
        // §49「并发计数把读不出的 home 当 0」：计数失败（锁超时 / IO 错误）
        // 必须拒绝派发并点名原因——静默计 0 会在 maxConcurrent 下超额派发。
        // 退出确认框的宽松计数（active_exec_count）不受影响。
        let active = crate::control::try_active_exec_count(runtime_dir)
            .map_err(|err| format!("并发计数失败，拒绝派发（{err}）"))?;
        crate::policy::check_capacity(p, active).map_err(denial_err)?;
    }

    // ①–⑥ daemon 侧派发（executor.rs）：预检 → ensure-run → 注册/续接 →
    // 绑定，含补偿表。失败同步返回，不留半链状态。
    let plan = dispatch_daemon_side(
        rpc,
        runtime_dir,
        home_id,
        req.target,
        req.origin,
        req.harness,
        req.unattended,
        req.model,
        req.resume_session,
        req.target_agent_id,
        req.parent.clone(),
        req.mode,
        req.role,
    )?;
    // ⑤ 之后失败的补偿序列（补偿表：failure_detail 落档 + Agent 转 Failed +
    // 仅 cancel 本次新建 run）——⑦⑧ 两个失败点共用。
    let compensate = |err: String| {
        fail_and_compensate(
            rpc,
            runtime_dir,
            home_id,
            &plan.agent.id,
            &plan.exec_id,
            plan.run_id.as_deref(),
            plan.run_was_newly_created,
            err,
        )
    };

    // ⑦ spec 落盘（shim 按它重算 argv/env——P-4）
    let spec = LaunchSpec {
        schema_version: SPEC_SCHEMA_VERSION,
        home_id: home_id.to_string(),
        home_path: req.home_path.to_path_buf(),
        agent_id: plan.agent.id.clone(),
        exec_id: plan.exec_id.clone(),
        harness: req.harness.to_string(),
        node_id: req.target.node_id().map(str::to_string),
        run_id: plan.run_id.clone(),
        unattended: req.unattended,
        model: req.model.map(str::to_string),
        resume_session: req.resume_session.map(str::to_string),
        prompt: plan.prompt,
        max_duration_secs: max_duration.map(|d| d.as_secs()),
        omt_path: req.omt_bin.to_path_buf(),
        mode: req.mode,
        role: req.role,
    };
    if let Err(err) = spec.write(&layout::exec_file(
        &plan.agent_dir,
        &plan.exec_id,
        ExecFile::Spec,
    )) {
        return Err(compensate(err));
    }

    // ⑧ 拉起 shim 并记录其身份
    let shim_log = layout::exec_file(&plan.agent_dir, &plan.exec_id, ExecFile::ShimLog);
    let shim_pid = match spawn_shim(
        req.omt_bin,
        runtime_dir,
        home_id,
        &plan.agent.id,
        &plan.exec_id,
        &shim_log,
    ) {
        Ok(pid) => pid,
        Err(err) => return Err(compensate(err)),
    };
    // F-EXEC-2：身份落档改为关键步骤——读取失败（重试一次，覆盖 spawn 与
    // exec 间的瞬时窗口）或写失败都视同 ⑧ 失败：SIGTERM 刚拉起的 shim（若
    // 信号早于 shim 安装处理函数，默认终止语义同样达成；shim 已自行退出的
    // ESRCH 按已停止处理），走与 spawn 失败相同的补偿表。记录不了身份的
    // shim 无法被停止 / 存活检查安全追踪，只能不留它。shim 自己的第一动作
    // 也会写同一笔（自愈），但 launcher 无法区分「shim 已写好」与「记录
    // 损坏」，故本侧失败按失败处理。
    if let Err(err) = record_shim_identity(
        runtime_dir,
        home_id,
        &plan.agent.id,
        &plan.exec_id,
        shim_pid,
        &crate::executor::process_start_identity,
    ) {
        return Err(compensate(err));
    }

    // Q-6：⑧ 已完成（身份落档成功）——锁在此释放，wait_ready 的 30s 就绪
    // 等待不再占用派发锁（§39）。
    drop(launch_lock);

    // ⑨ 就绪握手（P-5）
    let mut warnings = plan.warnings;
    match wait_ready(
        runtime_dir,
        home_id,
        &plan.agent.id,
        &plan.exec_id,
        &shim_log,
        ready_timeout(),
    ) {
        Ready::Spawned => {}
        Ready::Failed(detail) => {
            // F-EXEC-4：Failed 有两个子来源——shim 的错误臂已把 Agent 落成
            // Failed（failure_detail 在），或 shim 未及收尾就消失（旧版 omt
            // 不认识 exec-shim verb、参数解析失败、panic——后者无人写终态）。
            // 统一走 fail_and_compensate：幂等——已 Failed 时 failure_detail
            // 不覆盖、状态无变化不落盘（与原先「只补 run」行为等价）；未
            // Failed 时补齐终态 + cancel 本次新建 run。
            return Err(compensate(detail));
        }
        Ready::Stopped => {
            compensate_new_run(
                rpc,
                home_id,
                plan.run_id.as_deref(),
                plan.run_was_newly_created,
            );
            return Err("执行在 harness 拉起前已被停止".into());
        }
        Ready::Timeout => warnings.push(format!(
            "exec-shim {}s 内未拉起 harness，执行仍在进行——稍后在 Agents 面板查看",
            READY_TIMEOUT.as_secs()
        )),
    }

    Ok(ExecStartOutcome {
        exec_id: plan.exec_id,
        agent_id: plan.agent.id,
        run_id: plan.run_id,
        warnings,
    })
}

fn terminal_resume_reference<'a>(
    agent: &'a agents::AgentRecord,
    exec: &'a agents::ExecRecord,
) -> Result<&'a str, String> {
    if agent.harness == "codex" {
        if agent.last_exec_id.as_deref() != Some(&exec.exec_id)
            || exec.mode != agents::ExecMode::Interactive
        {
            return Err("Codex 只能恢复当前交互主控 exec".into());
        }
        return crate::codex_session::reference(exec);
    }
    // Match start_inner's argv validation before stopping the old shim. Never
    // include a malformed persisted reference in the error.
    exec.harness_session_ref
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .or(agent.last_session_id.as_deref())
        .filter(|id| harness::validate_model_id(id).is_ok())
        .ok_or_else(|| "未记录有效会话引用，无法恢复会话".into())
}

/// Desktop hint only. Resume re-reads the record and runs authorization and
/// provider preflight before stopping the old shim.
pub fn terminal_resume_available(agent: &agents::AgentRecord, exec: &agents::ExecRecord) -> bool {
    exec.mode == agents::ExecMode::Interactive && terminal_resume_reference(agent, exec).is_ok()
}

/// U10 / R13 / AE5：恢复会话——旧 exec 的 shim 仍存活时先停掉（等待
/// finalize，任何时刻不出现两个活着的 exec），再以 interactive/master 在
/// **同一个 agent** 上追加一个 exec，resume 用最新的会话引用
/// （harnessSessionRef 优先，回落 last_session_id）。
#[allow(clippy::too_many_arguments)]
pub fn resume_terminal(
    rpc: DaemonRpc<'_>,
    runtime_dir: &Path,
    omt_bin: &Path,
    home_id: &str,
    home_path: &Path,
    agent_id: &str,
    exec_id: &str,
    cols: u16,
    rows: u16,
    // KTD5/F-TERM-47：恢复沿用交互式上限（desktop.json 的
    // interactiveMaxDurationSec 由调用方读入传入；None = 不限时）
    max_duration: Option<Duration>,
) -> Result<ExecStartOutcome, String> {
    let agent = agents::get_agent(runtime_dir, home_id, agent_id)?
        .ok_or_else(|| format!("agent {agent_id} 不存在（可能已被清理）"))?;
    let exec = agent
        .execs
        .iter()
        .find(|e| e.exec_id == exec_id)
        .ok_or_else(|| format!("exec {exec_id} 不存在"))?;
    // §89 F-TERM-106：恢复沿用被恢复 exec 的角色——takeover 恢复仍是
    // takeover（保留 OMT_EXEC_ID、受嵌套闸门约束，拿不到 master 派发身份）；
    // 恢复前查待裁决（裁决完成前不得再进入该 agent 的会话）
    let role = exec.role;
    if agent.execs.iter().any(|e| e.pending_status_decision) {
        return Err(format!(
            "agent {agent_id} 的接管会话已结束，等待用户裁决 ticket 状态后再恢复"
        ));
    }
    // F-TERM-214：交互支持判定必须在**停存活 shim 之前**——恢复被拒时
    // 存活的 headless exec 不能已经被停掉（terminal_resume 不校验 exec
    // 模式，这里是后端硬闸的顺序要求）
    ensure_execution_supported(
        &crate::spec::LaunchMode::Interactive {
            cols: cols.max(1),
            rows: rows.max(1),
        },
        role,
        &agent.harness,
    )?;
    let session_ref = terminal_resume_reference(&agent, exec)?;
    let _reservation = if agent.harness == "codex" {
        if let Err(error) = crate::codex_session::probe(runtime_dir, home_path, session_ref) {
            // U18：不改变选择/版本，也不覆盖并发写入的新结果。
            agents::update_agent(runtime_dir, home_id, agent_id, |record| {
                if record.last_exec_id.as_deref() != Some(exec_id) {
                    return false;
                }
                crate::codex_session::recover_startup_target(runtime_dir, home_id, record);
                let Some(current) = record.execs.last_mut() else {
                    return false;
                };
                if current.codex_session == exec.codex_session
                    && current.harness_session_ref == exec.harness_session_ref
                {
                    if let Some(state) = current.codex_session.as_mut() {
                        state.persistence = crate::codex_session::Persistence::Unavailable;
                        state.diagnostic = Some("preflightFailed".into());
                        return true;
                    }
                }
                false
            })?;
            return Err(error);
        }
        Some(crate::codex_session::ResumeGuard::acquire(
            runtime_dir,
            home_id,
            agent_id,
            exec,
        )?)
    } else {
        None
    };
    // shim 仍存活 → 先停止并等 finalize（快路径：已终态直接跳过）
    if crate::control::shim_alive(exec) {
        let _ = crate::control::stop_exec_signaled(runtime_dir, exec_id)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let agent = agents::get_agent(runtime_dir, home_id, agent_id)?
                .ok_or_else(|| format!("agent {agent_id} 不存在"))?;
            // finalize 判定 = 记录进入终态（shim 收尾先落终态再退出；「不出现
            // 两个活着的 exec」以记录口径成立——进程级的重叠是停止路径固有
            // 的收尾窗口）
            let settled = matches!(
                agent.status,
                agents::AgentRecordStatus::Exited
                    | agents::AgentRecordStatus::Failed
                    | agents::AgentRecordStatus::Killed
            );
            let dead = agent
                .execs
                .iter()
                .find(|e| e.exec_id == exec_id)
                .is_some_and(|e| !crate::control::shim_alive(e));
            if settled && (agent.harness != "codex" || dead) {
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!("旧 exec {exec_id} 未在 30s 内停止，恢复中止"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    start_inner(
        rpc,
        &LaunchRequest {
            runtime_dir,
            omt_bin,
            home_id,
            home_path,
            target: crate::executor::LaunchTarget::Workspace,
            origin: crate::policy::LaunchOrigin::Desktop,
            harness: &agent.harness,
            // R26：恢复的交互会话同样不带无人值守参数
            unattended: false,
            model: None,
            resume_session: Some(session_ref),
            target_agent_id: Some(agent_id),
            parent: None,
            max_duration,
            mode: crate::spec::LaunchMode::Interactive {
                cols: cols.max(1),
                rows: rows.max(1),
            },
            // §89 F-TERM-106：沿用被恢复 exec 的角色（master 终端恢复仍为
            // master；takeover 恢复仍为 takeover）
            role,
            master_dispatch: false,
        },
        true,
    )
}

/// U13 / R22：接管已停止的子 agent——以 interactive/takeover 在**同一个
/// agent** 上追加一个 exec，续接它的 harness 会话（`last_session_id`）。
/// cwd 是子 agent 自己的工作区（home_path 由调用方按 homeId 解析）；argv
/// 不带无人值守参数（R26），照常设置 OMT_EXEC_ID（受嵌套闸门约束，KTD6）。
/// 会话结束时由 shim 落 `pendingStatusDecision`（KTD18/R23）。
#[allow(clippy::too_many_arguments)]
pub fn takeover_agent(
    rpc: DaemonRpc<'_>,
    runtime_dir: &Path,
    omt_bin: &Path,
    home_id: &str,
    home_path: &Path,
    agent_id: &str,
    cols: u16,
    rows: u16,
    max_duration: Option<Duration>,
) -> Result<ExecStartOutcome, String> {
    let agent = agents::get_agent(runtime_dir, home_id, agent_id)?
        .ok_or_else(|| format!("agent {agent_id} 不存在（可能已被清理）"))?;
    // 忙碌硬校验先于一切（append_exec 还会再拦一次）：运行中 / 被接管中 /
    // 上一次接管待用户裁决（R22：裁决完成前任何派发都被拒绝）
    if matches!(
        agent.status,
        agents::AgentRecordStatus::Starting | agents::AgentRecordStatus::Running
    ) {
        return Err(format!("agent {agent_id} 正在运行或正被接管，不能进入会话"));
    }
    if agent.attachment == agents::AgentAttachment::Orphan {
        return Err(format!(
            "agent {agent_id} 不受控（执行进程已丢失），只能强制终止"
        ));
    }
    if agent
        .execs
        .iter()
        .rev()
        .find(|e| e.pending_status_decision)
        .is_some()
    {
        return Err(format!(
            "agent {agent_id} 的上一次接管还在等待 ticket 状态裁决，完成裁决后才能再次进入会话"
        ));
    }
    // §89 F-TERM-120(5)：主 agent 终端不是接管对象——它的会话用「恢复会话」
    // 续接（takeover 会把终端子 agent 的语义套到主 agent 上）
    if agent
        .execs
        .iter()
        .any(|e| e.role == crate::agents::ExecRole::Master)
    {
        return Err(format!(
            "agent {agent_id} 是终端主 agent——用「恢复会话」续接，不是接管对象"
        ));
    }
    // R22：会话引用来自子 agent 归档的 last_session_id（没有就无从续接——
    // 入口在前端置灰，这里是服务端兜底）
    let session_ref = agent
        .last_session_id
        .clone()
        .or_else(|| {
            agent
                .execs
                .iter()
                .rev()
                .find_map(|e| e.harness_session_ref.clone())
        })
        .ok_or_else(|| {
            format!("agent {agent_id} 没有可续接的 harness 会话（未记录会话 ID），无法进入会话")
        })?;
    start(
        rpc,
        &LaunchRequest {
            runtime_dir,
            omt_bin,
            home_id,
            home_path,
            target: crate::executor::LaunchTarget::Workspace,
            origin: crate::policy::LaunchOrigin::Desktop,
            harness: &agent.harness,
            // R26：接管不带无人值守参数——harness 自身的交互审批模式
            unattended: false,
            model: None,
            resume_session: Some(session_ref.as_str()),
            target_agent_id: Some(agent_id),
            parent: None,
            max_duration,
            mode: crate::spec::LaunchMode::Interactive {
                cols: cols.max(1),
                rows: rows.max(1),
            },
            role: crate::agents::ExecRole::Takeover,
            master_dispatch: false,
        },
    )
}

/// ⑧ 后半（F-EXEC-2 / §41）：记录 shim 身份。读取起始身份失败（重试一次，
/// 覆盖 spawn 与 exec 之间的瞬时窗口）或写不进记录，都 SIGTERM 刚拉起的
/// shim 并返回 Err，由调用方走补偿表。`update_exec` 得 Ok(false) 有两种
/// 含义：shim 已自写了同一身份（成功），或记录不存在（失败）——落档后复核
/// 区分。`read_identity` 是测试缝（生产 = `executor::process_start_identity`）。
fn record_shim_identity(
    runtime_dir: &Path,
    home_id: &str,
    agent_id: &str,
    exec_id: &str,
    shim_pid: u32,
    read_identity: &dyn Fn(u32) -> Result<String, String>,
) -> Result<(), String> {
    let start_id =
        match read_identity(shim_pid).or_else(|first| read_identity(shim_pid).map_err(|_| first)) {
            Ok(id) => id,
            Err(err) => {
                terminate_shim(shim_pid);
                return Err(format!("读取 exec-shim 起始身份失败: {err}"));
            }
        };
    let written = agents::update_exec(runtime_dir, home_id, agent_id, exec_id, |e| {
        e.shim_pid = Some(shim_pid);
        e.shim_start_id = Some(start_id.clone());
    });
    let recorded = match written {
        Ok(true) => true,
        Ok(false) => agents::get_agent(runtime_dir, home_id, agent_id)
            .ok()
            .flatten()
            .and_then(|agent| agent.execs.into_iter().find(|e| e.exec_id == exec_id))
            .is_some_and(|e| {
                e.shim_pid == Some(shim_pid)
                    && e.shim_start_id.as_deref() == Some(start_id.as_str())
            }),
        Err(_) => false,
    };
    if !recorded {
        terminate_shim(shim_pid);
        let detail = match written {
            Err(err) => err,
            _ => "exec 记录不存在".to_string(),
        };
        return Err(format!("记录 exec-shim 身份失败: {detail}"));
    }
    Ok(())
}

/// F-EXEC-2(2)：就绪握手里的「shim 已死」判定——shim_pid 已记**且起始身份
/// 也在**、但身份对不上，才算死；起始身份缺失（拉起时读取失败 / 旧记录）
/// 按「未知身份」处理，不算死（继续等到超时）。否则启动竞态 B：wait_ready
/// 的首个 poll 就把 start_id None 的健康 shim 判死，取消一次实际还在跑的
/// 执行。与 control 侧的保守判定（identity_alive 对 None 恒 false——发信号
/// 前必须确知身份）方向相反是有意的：这里是「不要误杀」，那里是「不要误发
/// 信号」。
fn shim_reported_dead(exec: &crate::agents::ExecRecord) -> bool {
    exec.shim_pid.is_some() && exec.shim_start_id.is_some() && !crate::control::shim_alive(exec)
}

/// F-EXEC-2：wait_ready 的等待上限。生产缺省 30s；环境变量
/// `OMT_LAUNCH_READY_TIMEOUT_MS` 覆盖（测试用，镜像 shim 侧
/// `OMT_SHIM_LEASE_TIMEOUT_MS` 的既有 seam 形态）。
fn ready_timeout() -> Duration {
    std::env::var("OMT_LAUNCH_READY_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(READY_TIMEOUT)
}

fn wait_ready(
    runtime_dir: &Path,
    home_id: &str,
    agent_id: &str,
    exec_id: &str,
    shim_log: &Path,
    timeout: Duration,
) -> Ready {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(Some(agent)) = agents::get_agent(runtime_dir, home_id, agent_id) {
            if let Some(exec) = agent.execs.iter().find(|e| e.exec_id == exec_id) {
                if exec.pid.is_some() {
                    return Ready::Spawned;
                }
                // §41：拉起前被停止（shim 落了 Killed、没有 pid）
                if agent.status == AgentRecordStatus::Killed && exec.pid.is_none() {
                    return Ready::Stopped;
                }
                if agent.status == AgentRecordStatus::Failed {
                    return Ready::Failed(
                        exec.failure_detail
                            .clone()
                            .unwrap_or_else(|| "exec-shim 启动失败".into()),
                    );
                }
                if shim_reported_dead(exec) {
                    return Ready::Failed(format!(
                        "exec-shim 意外退出，详见 {}",
                        shim_log.display()
                    ));
                }
            }
        }
        if Instant::now() >= deadline {
            return Ready::Timeout;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// F-TERM-139 / F-TERM-177：宿主 harness 的**会话类**环境变量名（精确
/// 清单）。台账只点名会话类——此前按 `CLAUDE_CODE_` 前缀整体剔除会把
/// 用户的配置类变量（`CLAUDE_CODE_USE_BEDROCK`、
/// `CLAUDE_CODE_OAUTH_TOKEN` 等）一并吞掉，从终端启动桌面端时它们对该
/// harness 是有效配置。OMT 经 interactive_env 的注入（如
/// `CLAUDE_CODE_NO_FLICKER`）同样不在清单内。
pub(crate) fn is_host_session_env(key: &str) -> bool {
    matches!(
        key,
        "CLAUDECODE"
            | "CODEX_THREAD_ID"
            | "CLAUDE_PID"
            | "CLAUDE_EFFORT"
            | "CLAUDE_CODE_SESSION_ID"
            | "CLAUDE_CODE_CHILD_SESSION"
            | "CLAUDE_CODE_MESSAGING_SOCKET"
            // F-TERM-178：真实 Claude Code 会话里的其余会话类变量——
            // MESSAGING_TOKEN 是凭据，ENTRYPOINT/EXECPATH/SESSION_ATTENDED
            // 描述宿主会话的启动形态
            | "CLAUDE_CODE_MESSAGING_TOKEN"
            | "CLAUDE_CODE_SESSION_ATTENDED"
            | "CLAUDE_CODE_ENTRYPOINT"
            | "CLAUDE_CODE_EXECPATH"
            // F-TERM-183：宿主会话形态变量——PROJECT_DIR 在跨工作区派发时
            // 指向主 agent 的项目而非子 agent 的工作区；AI_AGENT 标识
            // 宿主 agent 本身（不是 CLAUDE 前缀，单列）
            | "CLAUDE_PROJECT_DIR"
            | "AI_AGENT"
    )
}

/// 以新会话（setsid）拉起 shim；stdout/stderr 写 shim.log。发起方存活时由
/// 收割线程 wait，避免僵尸；发起方先退出则由 init/launchd 收割。
pub fn spawn_shim(
    omt_bin: &Path,
    runtime_dir: &Path,
    home_id: &str,
    agent_id: &str,
    exec_id: &str,
    log_path: &Path,
) -> Result<u32, String> {
    spawn_shim_inner(
        omt_bin,
        runtime_dir,
        home_id,
        agent_id,
        exec_id,
        log_path,
        None,
    )
}

/// The proof crosses one anonymous pipe. Block the receiving shim until its
/// kernel identity has been persisted, so a failed registration cannot launch.
pub(crate) fn spawn_shim_inner(
    omt_bin: &Path,
    runtime_dir: &Path,
    home_id: &str,
    agent_id: &str,
    exec_id: &str,
    log_path: &Path,
    proof: Option<&str>,
) -> Result<u32, String> {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode_if_unix(0o600)
        .open(log_path)
        .map_err(|e| format!("open shim log: {e}"))?;
    let log_err = log.try_clone().map_err(|e| format!("dup shim log: {e}"))?;
    let mut cmd = Command::new(omt_bin);
    if proof.is_some() {
        // The detached GitHub controller needs local config and the logged-in
        // gh profile, never CI tokens, model keys or arbitrary shell options.
        cmd.env_clear();
        for key in [
            "PATH",
            "HOME",
            "TMPDIR",
            "OMT_HOME",
            "GH_CONFIG_DIR",
            "XDG_CONFIG_HOME",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "NVM_DIR",
            "NPM_CONFIG_PREFIX",
            "npm_config_prefix",
            "PNPM_HOME",
            "BUN_INSTALL",
            "XDG_DATA_HOME",
        ] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
    }
    cmd.arg("--runtime-dir")
        .arg(runtime_dir)
        .args(["exec-shim", home_id, agent_id, exec_id])
        .env("OMT_RUNTIME_DIR", runtime_dir)
        // KTD6：身份标记不随 shim 下传——master 派出的子 agent 不得继承
        // OMT_MASTER_EXEC（launcher 可能跑在 master 的 mcp 进程里）；shim 的
        // 目标 exec 一律经 argv 传递，环境里的旧标记只会污染其 harness。
        .env_remove("OMT_MASTER_EXEC")
        .env_remove("OMT_EXEC_ID")
        .env_remove(crate::codex_master::TOKEN_ENV)
        .stdin(if proof.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(log)
        .stderr(log_err);
    // F-TERM-139：宿主 harness 的会话类环境变量不下传——桌面端若从运行着
    // Claude Code 的终端启动（或 launcher 跑在 master 的 mcp 进程里），
    // CLAUDECODE / CLAUDE_CODE_* / CLAUDE_PID / CLAUDE_EFFORT 漏给子
    // harness 会让它把 transcript 挂到宿主会话（/resume 失效）并指向宿主
    // 的消息 socket。剔除发生在 shim 之前；OMT 自己经 interactive_env
    // 注入的 CLAUDE_CODE_*（如 NO_FLICKER）在 shim 内 spawn harness 时
    // 才写入——先剔除、后注入，不受影响。
    for (key, _) in std::env::vars_os() {
        if is_host_session_env(&key.to_string_lossy()) {
            cmd.env_remove(&key);
        }
    }
    // SAFETY: setsid 只在 fork 与 exec 之间调用
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn exec-shim: {e}"))?;
    let pid = child.id();
    let registered = if let Some(proof) = proof {
        let input = child.stdin.take();
        record_shim_identity(
            runtime_dir,
            home_id,
            agent_id,
            exec_id,
            pid,
            &crate::executor::process_start_identity,
        )
        .and_then(|_| {
            input
                .ok_or_else(|| "派工确认管道不可用".to_string())?
                .write_all(proof.as_bytes())
                .map_err(|_| "派工确认管道中断".to_string())
        })
    } else {
        Ok(())
    };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    registered.map(|()| pid)
}

/// F-EXEC-2：⑧ 身份落档失败时终止刚拉起的 shim（与 spawn 失败同一语义）。
/// ESRCH = 它已自行退出（幂等，按已停止处理）；其余错误只能记日志——补偿表
/// 仍照走。
fn terminate_shim(pid: u32) {
    let Ok(pid_i) = i32::try_from(pid) else {
        return;
    };
    // SAFETY: 仅发送信号；pid 是本进程刚 spawn 的 shim 子进程
    let rc = unsafe { libc::kill(pid_i, libc::SIGTERM) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ESRCH) {
            eprintln!("launcher: 终止 exec-shim（pid {pid}）失败: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_host_session_env;

    /// F-TERM-139：宿主会话类变量名判定——claude 一族命中（含
    /// CLAUDE_CODE_ 前缀），其余变量不命中。
    #[test]
    fn host_session_env_predicate_matches_session_vars_only() {
        // F-TERM-177：只剔除台账点名的会话类清单；配置类
        // （USE_BEDROCK / OAUTH_TOKEN / OMT 注入的 NO_FLICKER）不命中
        for hit in [
            "CODEX_THREAD_ID",
            "CLAUDECODE",
            "CLAUDE_PID",
            "CLAUDE_EFFORT",
            "CLAUDE_CODE_SESSION_ID",
            "CLAUDE_CODE_CHILD_SESSION",
            "CLAUDE_CODE_MESSAGING_SOCKET",
            // F-TERM-178：真实 Claude Code 会话里的另外四个会话类变量
            "CLAUDE_CODE_MESSAGING_TOKEN",
            "CLAUDE_CODE_SESSION_ATTENDED",
            "CLAUDE_CODE_ENTRYPOINT",
            "CLAUDE_CODE_EXECPATH",
            // F-TERM-183：宿主会话的另外两个形态变量——PROJECT_DIR 在跨
            // 工作区派发时指向主 agent 的项目而非子 agent 的工作区
            "CLAUDE_PROJECT_DIR",
            "AI_AGENT",
        ] {
            assert!(is_host_session_env(hit), "{hit} 应命中");
        }
        for miss in [
            "CODEX_HOME",
            "CLAUDE",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_NO_FLICKER",
            "ANTHROPIC_API_KEY",
            "OMT_RUNTIME_DIR",
            "HOME",
        ] {
            assert!(!is_host_session_env(miss), "{miss} 不应命中");
        }
    }

    use super::*;
    use crate::agents::{self, NewExec};

    fn register(runtime: &Path, exec_id: &str) -> agents::AgentRecord {
        agents::register_agent(
            runtime,
            "h_t",
            "pi",
            NewExec {
                exec_id: exec_id.into(),
                node_id: None,
                run_id: Some("RUN-1".into()),
                binary_path: None,
                binary_args: vec![],
                model: None,
                launched_by: None,
                parent: None,
                mode: crate::agents::ExecMode::Headless,
                role: crate::agents::ExecRole::Worker,
            },
        )
        .unwrap()
    }

    /// F-EXEC-2(2)：就绪握手不得把「shim_pid 已记但起始身份缺失」判成 shim
    /// 已死（场景 B：拉起时身份读取失败——start_id None 的首个 poll 会因
    /// identity_alive 恒 false 判死，把还在启动的健康执行误取消，而 shim 本体
    /// 继续跑）。身份缺失的记录配一个真存活的 sleep 进程冒充 shim：身份缺失
    /// 应按「未知」处理——继续等直到超时（Timeout），而不是 Failed。
    /// 超时参数直接注入 300ms（生产缺省 30s 不变）。
    #[test]
    fn wait_ready_treats_missing_shim_start_id_as_unknown_not_dead() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path();
        let agent = register(runtime, "exec-nostart");
        let mut shim = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        agents::update_exec(runtime, "h_t", &agent.id, "exec-nostart", |e| {
            e.shim_pid = Some(shim.id());
            e.shim_start_id = None; // 场景 B：身份缺失，但 shim 本体存活
        })
        .unwrap();
        let log = runtime.join("shim.log");
        let ready = wait_ready(
            runtime,
            "h_t",
            &agent.id,
            "exec-nostart",
            &log,
            Duration::from_millis(300),
        );
        assert!(
            matches!(ready, Ready::Timeout),
            "身份缺失应视为未知（继续等到超时），而非误报 shim 已死"
        );
        // 清理冒充 shim 的 sleep 进程
        unsafe {
            libc::kill(shim.id() as i32, libc::SIGKILL);
        }
        let _ = shim.wait();
    }

    /// F-EXEC-2(2) 的判定核心（shim_reported_dead）：起始身份在且不匹配 =
    /// 已死；身份缺失 = 未知（不算死）；身份在且匹配 = 存活；未记 pid =
    /// 尚在拉起（不算死）。
    #[test]
    fn shim_reported_dead_requires_start_identity() {
        let me = std::process::id();
        let my_start = crate::executor::process_start_identity(me).unwrap();
        let dead = agents::ExecRecord {
            shim_pid: Some(me),
            shim_start_id: Some("macos:0:0".into()), // 身份不匹配 → 已死
            ..Default::default()
        };
        assert!(shim_reported_dead(&dead));
        let unknown = agents::ExecRecord {
            shim_pid: Some(me),
            shim_start_id: None, // 身份缺失 → 未知，不算死
            ..Default::default()
        };
        assert!(!shim_reported_dead(&unknown));
        let alive = agents::ExecRecord {
            shim_pid: Some(me),
            shim_start_id: Some(my_start), // 本测试进程自身 → 存活
            ..Default::default()
        };
        assert!(!shim_reported_dead(&alive));
        let untracked = agents::ExecRecord::default(); // 尚未记录 shim pid
        assert!(!shim_reported_dead(&untracked));
    }

    fn sleeper() -> std::process::Child {
        std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap()
    }

    fn terminated_by_sigterm(child: &mut std::process::Child) -> bool {
        use std::os::unix::process::ExitStatusExt;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status.signal() == Some(libc::SIGTERM);
            }
            if Instant::now() >= deadline {
                unsafe { libc::kill(child.id() as i32, libc::SIGKILL) };
                let _ = child.wait();
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// §41（F-EXEC-2 的补偿分支）：读 shim 起始身份失败（含重试一次）→
    /// SIGTERM 刚拉起的 shim 并返回 Err（调用方随即走 fail_and_compensate）。
    #[test]
    fn identity_read_failure_terminates_the_shim() {
        let tmp = tempfile::tempdir().unwrap();
        let agent = register(tmp.path(), "exec-idfail");
        let mut shim = sleeper();
        let failing = |_: u32| -> Result<String, String> { Err("proc_pidinfo: EPERM".into()) };
        let err = record_shim_identity(
            tmp.path(),
            "h_t",
            &agent.id,
            "exec-idfail",
            shim.id(),
            &failing,
        )
        .expect_err("身份读不出必须失败");
        assert!(err.contains("读取 exec-shim 起始身份失败"), "{err}");
        assert!(terminated_by_sigterm(&mut shim), "shim 必须被 SIGTERM");
    }

    /// §41：身份写不进记录（记录已不存在——update_exec 得 Ok(false)）同样
    /// SIGTERM shim 并返回 Err；shim 已自写了同一身份（Ok(false) 但记录一致）
    /// 则视为成功、不发信号。
    #[test]
    fn identity_write_failure_terminates_the_shim_but_self_written_identity_is_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let mut shim = sleeper();
        let real = |pid: u32| crate::executor::process_start_identity(pid);
        let err = record_shim_identity(
            tmp.path(),
            "h_t",
            "agent-gone",
            "exec-gone",
            shim.id(),
            &real,
        )
        .expect_err("记录不存在必须失败");
        assert!(err.contains("记录 exec-shim 身份失败"), "{err}");
        assert!(terminated_by_sigterm(&mut shim));

        let agent = register(tmp.path(), "exec-self");
        let mut shim = sleeper();
        let start = crate::executor::process_start_identity(shim.id()).unwrap();
        agents::update_exec(tmp.path(), "h_t", &agent.id, "exec-self", |e| {
            e.shim_pid = Some(shim.id());
            e.shim_start_id = Some(start.clone());
        })
        .unwrap();
        record_shim_identity(tmp.path(), "h_t", &agent.id, "exec-self", shim.id(), &real)
            .expect("shim 已自写同一身份 = 成功");
        assert!(shim.try_wait().unwrap().is_none(), "成功路径不得发信号");
        unsafe { libc::kill(shim.id() as i32, libc::SIGKILL) };
        let _ = shim.wait();
    }
}

#[cfg(test)]
mod policy_gate_tests {
    use super::*;
    use crate::policy::{ExecPolicy, LaunchOrigin};

    fn req<'a>(
        rt: &'a Path,
        home: &'a Path,
        bin: &'a Path,
        origin: LaunchOrigin,
    ) -> LaunchRequest<'a> {
        LaunchRequest {
            runtime_dir: rt,
            omt_bin: bin,
            home_id: "h_test",
            home_path: home,
            target: crate::executor::LaunchTarget::Node("t1"),
            origin,
            harness: "pi",
            unattended: true,
            model: None,
            resume_session: None,
            target_agent_id: None,
            parent: None,
            max_duration: Some(crate::executor::DEFAULT_MAX_DURATION),
            mode: crate::spec::LaunchMode::Headless,
            role: crate::agents::ExecRole::Worker,
            master_dispatch: false,
        }
    }

    #[test]
    fn u17_codex_worker_and_takeover_rejected_before_rpc() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("omt");
        let calls = std::sync::Mutex::new(0);
        let rpc = |_: &str, _: serde_json::Value| {
            *calls.lock().unwrap() += 1;
            Err::<serde_json::Value, String>("unexpected RPC".into())
        };
        std::fs::create_dir_all(crate::layout::exec_dir(tmp.path())).unwrap();
        std::fs::write(
            crate::layout::policy_file(tmp.path()),
            r#"{"allowFromCli":true,"allowFromMcp":true,"harnesses":["codex"]}"#,
        )
        .unwrap();
        for origin in [LaunchOrigin::Desktop, LaunchOrigin::Cli, LaunchOrigin::Mcp] {
            let mut request = req(tmp.path(), tmp.path(), &bin, origin);
            request.harness = "codex";
            let error = start(&rpc, &request).unwrap_err();
            assert!(
                error.contains("Codex") && error.contains("worker"),
                "{error}"
            );
            request.mode = crate::spec::LaunchMode::Interactive { cols: 80, rows: 24 };
            request.role = crate::agents::ExecRole::Takeover;
            let error = start(&rpc, &request).unwrap_err();
            assert!(error.contains("Codex") && error.contains("接管"), "{error}");
        }
        assert_eq!(*calls.lock().unwrap(), 0);
        assert!(!tmp.path().join("agents").exists());
    }

    #[test]
    fn u17_codex_master_resume_is_not_silently_relaunched() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("omt");
        let rpc = |_: &str, _: serde_json::Value| {
            Err::<serde_json::Value, String>("unexpected RPC".into())
        };
        let mut request = req(tmp.path(), tmp.path(), &bin, LaunchOrigin::Desktop);
        request.harness = "codex";
        request.mode = crate::spec::LaunchMode::Interactive { cols: 80, rows: 24 };
        request.role = crate::agents::ExecRole::Master;
        request.resume_session = Some("thread-ref");
        let err = start(&rpc, &request).unwrap_err();
        assert!(err.contains("Codex") && err.contains("预检"), "{err}");
    }

    #[test]
    fn c5_codex_headless_resume_does_not_use_interactive_preflight() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("omt");
        // Pin a missing fake binary: the interactive branch must fail through
        // the actual probe, without discovering or starting an installed Codex.
        harness::upsert_config(
            tmp.path(),
            "codex",
            harness::HarnessUserConfig {
                enabled: true,
                binary: harness::BinarySource::Manual {
                    path: tmp.path().join("missing-codex").display().to_string(),
                },
                extra_args: vec![],
                env: Default::default(),
            },
        )
        .unwrap();
        let mut request = req(tmp.path(), tmp.path(), &bin, LaunchOrigin::Desktop);
        request.harness = "codex";
        request.resume_session = Some("c5-thread");
        assert!(preflight_resume(&request, false).is_ok());
        request.mode = crate::spec::LaunchMode::Interactive { cols: 80, rows: 24 };
        request.role = crate::agents::ExecRole::Master;
        let error = preflight_resume(&request, false).unwrap_err();
        assert!(error.contains("Codex"), "{error}");
        assert!(preflight_resume(&request, true).is_ok());
        request.resume_session = None;
        assert!(preflight_resume(&request, false).is_ok());
    }

    #[test]
    fn terminal_resume_reference_prefers_current_and_rejects_invalid_targets() {
        let mut agent = agents::AgentRecord {
            harness: "pi".into(),
            last_exec_id: Some("exec-current".into()),
            last_session_id: Some("archived".into()),
            ..Default::default()
        };
        let mut exec = agents::ExecRecord {
            exec_id: "exec-current".into(),
            mode: agents::ExecMode::Interactive,
            role: agents::ExecRole::Master,
            ..Default::default()
        };
        assert_eq!(
            terminal_resume_reference(&agent, &exec).unwrap(),
            "archived"
        );
        exec.harness_session_ref = Some("current".into());
        assert_eq!(terminal_resume_reference(&agent, &exec).unwrap(), "current");
        exec.harness_session_ref = Some("--invalid".into());
        assert!(!terminal_resume_available(&agent, &exec));
        exec.harness_session_ref = Some("  ".into());
        agent.last_session_id = Some(String::new());
        assert!(!terminal_resume_available(&agent, &exec));

        // Codex may retry the exact startup target, never the archived ID.
        agent.harness = "codex".into();
        agent.last_session_id = Some("archived".into());
        exec.harness_session_ref = None;
        assert!(!terminal_resume_available(&agent, &exec));
        exec.codex_session = Some(crate::codex_session::SessionState {
            resume_target: Some("exact-target".into()),
            ..Default::default()
        });
        assert_eq!(
            terminal_resume_reference(&agent, &exec).unwrap(),
            "exact-target"
        );
        agent.last_exec_id = Some("exec-newer".into());
        assert!(!terminal_resume_available(&agent, &exec));
    }

    #[test]
    fn terminal_resume_refusal_preserves_live_exec() {
        use agents::ExecMode::{Headless, Interactive};
        use agents::ExecRole::{Master, Takeover, Worker};
        // Only a disposable sleep process is used; no real harness is started.
        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        // Capability errors must still precede any session lookup.
        for (harness, mode, role, expected_reason) in [
            ("codex", Headless, Worker, "Codex worker 后台派发尚未验收"),
            ("codex", Headless, Takeover, "Codex 接管尚未验收"),
            ("codex", Headless, Master, "Codex 只能恢复当前交互主控 exec"),
            ("pi", Interactive, Master, "未记录有效会话引用"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let mut child = ChildGuard(
                std::process::Command::new("/bin/sleep")
                    .arg("30")
                    .spawn()
                    .unwrap(),
            );
            let agent = agents::register_agent(
                tmp.path(),
                "h_test",
                harness,
                agents::NewExec {
                    exec_id: "exec-u17".into(),
                    node_id: None,
                    run_id: None,
                    binary_path: None,
                    binary_args: vec![],
                    model: None,
                    launched_by: None,
                    parent: None,
                    mode,
                    role,
                },
            )
            .unwrap();
            agents::update_exec(tmp.path(), "h_test", &agent.id, "exec-u17", |exec| {
                exec.shim_pid = Some(child.0.id());
                exec.shim_start_id =
                    Some(crate::executor::process_start_identity(child.0.id()).unwrap());
            })
            .unwrap();
            agents::mark_exec_spawned(
                tmp.path(),
                "h_test",
                &agent.id,
                "exec-u17",
                child.0.id(),
                Some(crate::executor::process_start_identity(child.0.id()).unwrap()),
            )
            .unwrap();
            let before = agents::get_agent(tmp.path(), "h_test", &agent.id)
                .unwrap()
                .unwrap();
            assert_eq!(before.status, agents::AgentRecordStatus::Running);
            assert!(crate::control::shim_alive(&before.execs[0]));
            let rpc = |_: &str, _: serde_json::Value| panic!("resume must not call daemon");
            let err = resume_terminal(
                &rpc,
                tmp.path(),
                &tmp.path().join("omt"),
                "h_test",
                tmp.path(),
                &agent.id,
                "exec-u17",
                80,
                24,
                None,
            )
            .unwrap_err();
            assert!(err.contains(expected_reason), "{err}");
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "refused resume must not stop the live exec"
            );
            let after = agents::get_agent(tmp.path(), "h_test", &agent.id)
                .unwrap()
                .unwrap();
            assert_eq!(after.status, agents::AgentRecordStatus::Running);
            assert_eq!(
                before, after,
                "refused resume must not mutate the existing record"
            );
        }
    }

    /// U14：F-TERM-56 的 claude headless 闸门已移除——headless 派发不再
    /// 以「后台派发」拒绝（原断言反向：拒绝发生在后续 daemon 调用的
    /// unreachable 上，而非闸门文案）。
    #[test]
    fn headless_claude_no_longer_gated_before_daemon_calls() {
        let tmp = tempfile::tempdir().unwrap();
        let calls = std::sync::Mutex::new(Vec::<String>::new());
        let rpc = |m: &str, _p: serde_json::Value| {
            calls.lock().unwrap().push(m.to_string());
            Err::<serde_json::Value, String>("unreachable".into())
        };
        let bin = tmp.path().join("omt");
        let mut request = req(tmp.path(), tmp.path(), &bin, LaunchOrigin::Desktop);
        request.harness = "claude";
        let err = start(&rpc, &request).unwrap_err();
        assert!(
            !err.contains("后台派发"),
            "U14 后 headless claude 不再有前置闸门：{err}"
        );
        assert!(
            !calls.lock().unwrap().is_empty(),
            "应继续走 daemon 调用（失败来自 unreachable 而非闸门）"
        );
        // 交互模式同样放行
        request.mode = crate::spec::LaunchMode::Interactive { cols: 80, rows: 24 };
        let err = start(&rpc, &request).unwrap_err();
        assert!(!err.contains("后台派发"), "{err}");
    }

    /// MCP 默认被拒，且被拒时不发出任何 daemon 调用。
    #[test]
    fn mcp_origin_denied_by_default_before_any_rpc() {
        let tmp = tempfile::tempdir().unwrap();
        let calls = std::sync::Mutex::new(Vec::<String>::new());
        let rpc = |m: &str, _p: serde_json::Value| {
            calls.lock().unwrap().push(m.to_string());
            Err::<serde_json::Value, String>("unreachable".into())
        };
        let bin = tmp.path().join("omt");
        let err = start(&rpc, &req(tmp.path(), tmp.path(), &bin, LaunchOrigin::Mcp)).unwrap_err();
        assert!(err.starts_with("POLICY_DENIED:"), "{err}");
        assert!(err.contains("allowFromMcp"), "{err}");
        assert!(calls.lock().unwrap().is_empty());
    }

    /// 无效 policy fail closed。
    #[test]
    fn invalid_policy_fails_closed_for_cli() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(crate::layout::exec_dir(tmp.path())).unwrap();
        std::fs::write(crate::layout::policy_file(tmp.path()), "{bad").unwrap();
        let rpc = |_m: &str, _p: serde_json::Value| Ok(serde_json::json!({}));
        let bin = tmp.path().join("omt");
        let err = start(&rpc, &req(tmp.path(), tmp.path(), &bin, LaunchOrigin::Cli)).unwrap_err();
        assert!(err.starts_with("POLICY_INVALID:"), "{err}");
    }

    /// 桌面端豁免：policy 拒绝 CLI/MCP 时桌面端仍走原链（这里以 rpc 第一次被调用为证）。
    #[test]
    fn desktop_origin_ignores_policy() {
        let tmp = tempfile::tempdir().unwrap();
        crate::policy::save(
            tmp.path(),
            &ExecPolicy {
                allow_from_cli: false,
                ..ExecPolicy::default()
            },
        )
        .unwrap();
        let first = std::sync::Mutex::new(None::<String>);
        let rpc = |m: &str, _p: serde_json::Value| {
            first.lock().unwrap().get_or_insert(m.to_string());
            Err::<serde_json::Value, String>("stop here".into())
        };
        let bin = tmp.path().join("omt");
        let err = start(
            &rpc,
            &req(tmp.path(), tmp.path(), &bin, LaunchOrigin::Desktop),
        )
        .unwrap_err();
        assert_eq!(err, "stop here");
        assert_eq!(first.lock().unwrap().as_deref(), Some("node/get"));
    }

    #[test]
    fn launch_error_round_trips_to_problem_parts() {
        let (code, message, field) =
            problem_from_launch_error("POLICY_DENIED:maxConcurrent:已有 4 个运行中的执行");
        assert_eq!(code, "POLICY_DENIED");
        assert_eq!(field.as_deref(), Some("maxConcurrent"));
        assert_eq!(message, "已有 4 个运行中的执行");
        let (code, _, field) = problem_from_launch_error("无未完成可执行成员");
        assert_eq!(code, "LAUNCH_FAILED");
        assert!(field.is_none());
    }

    /// §49「并发计数把读不出的 home 当 0」：容量检查此前的 active_exec_count
    /// 对 list_agents 的 Err 计 0（锁超时 / IO 错误）——可超额派发。修复：
    /// 容量检查传播错误并拒绝本次派发（错误文本点名原因），且不发起任何
    /// daemon 调用；退出确认框的宽松计数（control::active_exec_count）保留。
    #[test]
    fn capacity_check_refuses_launch_when_counting_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        std::fs::create_dir_all(crate::layout::exec_dir(rt)).unwrap();
        std::fs::write(crate::layout::policy_file(rt), r#"{"allowFromCli": true}"#).unwrap();
        // 让某个 home 的 list_agents 确定性失败：agent.json 损坏（触发锁内
        // 恢复路径）+ companion lock 文件不可打开（目录形态）
        let agent = crate::agents::register_agent(
            rt,
            "h_cnt",
            "pi",
            crate::agents::NewExec {
                exec_id: "exec-cnt".into(),
                node_id: None,
                run_id: None,
                binary_path: None,
                binary_args: vec![],
                model: None,
                launched_by: None,
                parent: None,
                mode: crate::agents::ExecMode::Headless,
                role: crate::agents::ExecRole::Worker,
            },
        )
        .unwrap();
        let agent_file = crate::layout::agent_file(rt, "h_cnt", &agent.id).unwrap();
        std::fs::write(&agent_file, "{ broken").unwrap();
        let lock_file = agent_file.with_file_name("agent.json.lock");
        std::fs::remove_file(&lock_file).ok(); // register_agent 已创建同伴锁文件
        std::fs::create_dir_all(&lock_file).unwrap();

        let calls = std::sync::Mutex::new(Vec::<String>::new());
        let rpc = |m: &str, _p: serde_json::Value| {
            calls.lock().unwrap().push(m.to_string());
            Err::<serde_json::Value, String>("unreachable".into())
        };
        let bin = rt.join("omt");
        let err = start(&rpc, &req(rt, rt, &bin, LaunchOrigin::Cli)).unwrap_err();
        assert!(
            err.contains("并发计数") && err.contains("拒绝派发"),
            "容量检查失败必须点名原因并拒绝: {err}"
        );
        assert!(err.contains("h_cnt"), "错误必须携带出错 home 的身份: {err}");
        assert!(
            calls.lock().unwrap().is_empty(),
            "拒绝派发时不得发起任何 daemon 调用: {:?}",
            calls.lock().unwrap()
        );
    }
}
