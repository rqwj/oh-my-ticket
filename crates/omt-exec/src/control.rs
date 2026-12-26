//! 执行面控制（设计 §3.2「控制」）：定位 exec、存活判定（pid + 内核起始
//! 标识，防复用）、停止（SIGTERM → shim）、启动对账（P-8，替代 demote）。

use std::path::Path;
use std::time::Duration;

use crate::agents::{self, AgentAttachment, AgentRecord, AgentRecordStatus, ExecRecord};
use crate::layout;

/// 还没记下 shim pid 的 exec 在注册后多久内视为「可能正在拉起」。
const LAUNCH_GRACE: Duration = Duration::from_secs(60);

pub struct ExecLocation {
    pub home_id: String,
    pub agent: AgentRecord,
    pub exec: ExecRecord,
}

/// 全部 home 中按 exec id 定位。
pub fn find_exec(runtime_dir: &Path, exec_id: &str) -> Result<Option<ExecLocation>, String> {
    for home_id in layout::home_ids(runtime_dir) {
        if let Some((agent, exec)) = agents::find_exec_in_home(runtime_dir, &home_id, exec_id)? {
            return Ok(Some(ExecLocation {
                home_id,
                agent,
                exec,
            }));
        }
    }
    Ok(None)
}

/// pid 与内核起始标识都对得上才算同一个活进程。
pub fn identity_alive(pid: Option<u32>, start_id: Option<&str>) -> bool {
    match (pid, start_id) {
        (Some(pid), Some(expected)) => crate::executor::process_start_identity(pid)
            .map(|actual| actual == expected)
            .unwrap_or(false),
        _ => false,
    }
}

pub fn shim_alive(exec: &ExecRecord) -> bool {
    identity_alive(exec.shim_pid, exec.shim_start_id.as_deref())
}

/// §45/§47 double-release-false-negative：对账「是否跳过」用的保守判定——
/// 宁可把死 shim 当活的（目标留到下一轮），也不把活 shim 当死的（双重
/// 释放 + 陈旧快照的 admin report 误伤别的 exec 刚认领的 item）。与
/// `shim_alive`（发信号前必须确知身份，未知 = 否）方向相反：
/// - 无 shim_pid → 否；
/// - 身份可读：匹配 → 是，不匹配 → 否（确已换人，pid 复用不算假阴性）；
/// - 身份读失败为**权限类**（EPERM/EACCES）→ 否（F-SP2-2：shim 恒以当前
///   用户运行，pid 已属其他用户的进程 = 不是我们的 shim；否则被复用的 pid
///   会让租约无限期卡在对账跳过里）；
/// - start-id 缺失或其余读失败 → pid 仍存在即按「未知 → 存活」。
pub fn shim_maybe_alive(exec: &ExecRecord) -> bool {
    shim_maybe_alive_with(exec, crate::executor::process_start_identity_detailed)
}

/// `shim_maybe_alive` 的内芯（F-SP2-2 的可测缝：身份读取注入——跨用户
/// pid 的 EPERM 形态在 root/CI 机器上不可构造，见判定表测试）。
fn shim_maybe_alive_with(
    exec: &ExecRecord,
    read_identity: impl FnOnce(u32) -> Result<String, crate::executor::ProcessIdentityError>,
) -> bool {
    let Some(pid) = exec.shim_pid else {
        return false;
    };
    let pid_alive = || omt_client::pid_live(i64::from(pid));
    match exec.shim_start_id.as_deref() {
        None => pid_alive(),
        Some(expected) => match read_identity(pid) {
            Ok(actual) => actual == expected,
            Err(err) if err.is_permission() => false,
            Err(_) => pid_alive(),
        },
    }
}

fn is_active(agent: &AgentRecord) -> bool {
    matches!(
        agent.status,
        AgentRecordStatus::Starting | AgentRecordStatus::Running
    )
}

fn latest_exec(agent: &AgentRecord) -> Option<&ExecRecord> {
    let last = agent.last_exec_id.as_deref()?;
    agent.execs.iter().find(|e| e.exec_id == last)
}

fn within_launch_grace(exec: &ExecRecord) -> bool {
    let now = agents::now_epoch_ms().parse::<u128>().unwrap_or(0);
    let started = exec.started_at.parse::<u128>().unwrap_or(0);
    exec.shim_pid.is_none() && now.saturating_sub(started) < LAUNCH_GRACE.as_millis()
}

/// 尾随方用：exec 是否仍可能产出事件。review F9：只要 shim 还活着就算活跃，
/// 不看 agent 状态。shim 收尾时先写终态状态，再释放租约（连接 daemon、临时
/// 授权，可能耗时数秒），最后才追加 exit 行；按状态判断会让尾随方在 exit 行
/// 写出之前就放弃。
pub fn exec_active(runtime_dir: &Path, home_id: &str, agent_id: &str, exec_id: &str) -> bool {
    let Ok(Some(agent)) = agents::get_agent(runtime_dir, home_id, agent_id) else {
        return false;
    };
    let Some(exec) = agent.execs.iter().find(|e| e.exec_id == exec_id) else {
        return false;
    };
    shim_alive(exec) || (is_active(&agent) && within_launch_grace(exec))
}

/// review F6：退出确认用——所有 home 中仍在运行的 exec 计数，按 KTD9 拆分：
/// `terminals` = 交互式（内嵌终端），`others` = headless 派发。§49 保持宽松：
/// 读不出的 home 计 0（退出确认宁可少报也不拦着用户）；派发容量检查请用
/// `try_active_exec_count`（错误传播、拒绝派发，且不含终端——KTD9 交互式
/// exec 不占派发名额）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActiveExecCounts {
    pub terminals: usize,
    pub others: usize,
}

impl ActiveExecCounts {
    pub fn total(&self) -> usize {
        self.terminals + self.others
    }
}

pub fn active_exec_counts(runtime_dir: &Path) -> ActiveExecCounts {
    try_active_exec_counts(runtime_dir).unwrap_or_default()
}

// A GitHub shim gives each worker and validator its own group. A lost
// shim can leave that group alive even after startup marks the agent Failed.
// Count it once, without granting any authority to signal it.
fn github_orphan_active(agent: &AgentRecord, exec: &ExecRecord) -> bool {
    if exec.mode != agents::ExecMode::Headless
        || !(is_active(agent)
            || agent.attachment == AgentAttachment::Orphan
            || exec.kill_reason.as_deref() == Some("orphan")
            || exec.failure_detail.as_deref() == Some(agents::SHIM_LOST_MARKER))
        || !exec
            .exec_id
            .strip_prefix("exec-gh-")
            .is_some_and(omt_domain::github::dispatch::valid_attempt_id)
        || agent.id != layout::new_agent_id(&exec.exec_id)
    {
        return false;
    }
    let (Some(pid), Some(expected)) = (exec.pid, exec.process_start_id.as_deref()) else {
        return false;
    };
    let Ok(group) = i32::try_from(pid) else {
        return false;
    };
    if group <= 1 || expected.is_empty() {
        return false;
    }
    if let Ok(actual) = crate::executor::process_start_identity(pid) {
        // A reused leader PID is never an orphan from this execution.
        return actual == expected;
    }
    // Only a gone leader can leave a surviving group behind. An unreadable
    // identity on a still-present process is not evidence of ownership.
    // SAFETY: signal zero only probes the recorded PID and group.
    unsafe {
        libc::kill(group, 0) == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            && libc::kill(-group, 0) == 0
    }
}

fn try_active_exec_counts(runtime_dir: &Path) -> Result<ActiveExecCounts, String> {
    let mut counts = ActiveExecCounts::default();
    for home_id in layout::home_ids(runtime_dir) {
        let (agents, _) = agents::list_agents(runtime_dir, &home_id)
            .map_err(|err| format!("home {home_id}: {err}"))?;
        for agent in &agents {
            let Some(exec) = latest_exec(agent) else {
                continue;
            };
            let active = is_active(agent) && (shim_alive(exec) || within_launch_grace(exec));
            if !active && !github_orphan_active(agent, exec) {
                continue;
            }
            if exec.mode == crate::agents::ExecMode::Interactive {
                counts.terminals += 1;
            } else {
                counts.others += 1;
            }
        }
    }
    Ok(counts)
}

/// §49「并发计数把读不出的 home 当 0」：容量检查路径的严格版——任一 home 的
/// list_agents 失败（锁超时 / IO 错误）都传播错误（携带 home 身份），由调用方
/// 拒绝派发；静默计 0 会在并发上限下超额派发。KTD9：交互式 exec 不占派发
/// 名额，这里只数 headless。
pub fn try_active_exec_count(runtime_dir: &Path) -> Result<usize, String> {
    Ok(try_active_exec_counts(runtime_dir)?.others)
}

/// MCP 残留清扫用：launcher id（= exec id）对应的 exec 是否仍在运行。
pub fn exec_id_live(runtime_dir: &Path, exec_id: &str) -> bool {
    matches!(find_exec(runtime_dir, exec_id), Ok(Some(loc))
        if is_active(&loc.agent) && (shim_alive(&loc.exec) || within_launch_grace(&loc.exec)))
}

/// 向 shim 发 SIGTERM（F-EXEC-3 抽出的信号原语）。ESRCH = shim 在存活检查
/// 与发信号之间死亡——目标已停止，按 stop 的幂等语义视为成功；其余错误
/// （EPERM 等）如实上报。
fn signal_shim(pid: u32) -> Result<(), String> {
    let pid_i = i32::try_from(pid).map_err(|_| "shim pid 越界".to_string())?;
    // SAFETY: 仅发送信号；pid 来自已通过内核起始标识校验的持久化记录
    let rc = unsafe { libc::kill(pid_i, libc::SIGTERM) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(()); // 竞态窗口：目标刚消失——已停止
        }
        return Err(format!("kill({pid_i}, SIGTERM): {err}"));
    }
    Ok(())
}

/// 停止（幂等）：未知 / 已终态 → Ok；shim 存活 → SIGTERM；shim 已死 → 对账收尾。
pub fn stop_exec(runtime_dir: &Path, exec_id: &str) -> Result<(), String> {
    generic_stop(runtime_dir, exec_id).map(|_| ())
}

// The GitHub operator must revoke acceptance in the ledger before signalling.
// Both desktop bridges and their bulk-stop paths share this guard.
fn generic_stop(runtime_dir: &Path, exec_id: &str) -> Result<bool, String> {
    if exec_id.starts_with("exec-gh-") {
        return Err("请在 GitHub 派工记录中核对并确认停止本次派工".into());
    }
    stop_exec_signaled(runtime_dir, exec_id)
}

/// stop_exec 的内芯：Ok(true) = 已向目标的 shim 发出停止（含 ESRCH 竞态——
/// 目标在存活检查与信号之间消失，同样算已停止）；Ok(false) = 无需发信号
/// （未知 exec / 非活跃或非最新 / shim 已死走对账收尾——没有信号发出，
/// 不计入 stop_all 的 signaled_count）。U10 的 resume_terminal 复用。
pub(crate) fn stop_exec_signaled(runtime_dir: &Path, exec_id: &str) -> Result<bool, String> {
    let Some(loc) = find_exec(runtime_dir, exec_id)? else {
        return Ok(false);
    };
    if !is_active(&loc.agent) || loc.agent.last_exec_id.as_deref() != Some(exec_id) {
        return Ok(false);
    }
    if shim_alive(&loc.exec) {
        signal_shim(loc.exec.shim_pid.unwrap_or(0))?;
        return Ok(true);
    }
    // §39 grace-stop-noop：拉起宽限期内（shim 还没记下身份）没有可发信号的
    // 目标，对账也会跳过它——此前直接返回 Ok，界面显示「已停止」而实际什么
    // 也没停
    if within_launch_grace(&loc.exec) {
        return Err("执行仍在拉起中，请稍后再停止".to_string());
    }
    reconcile_agent(runtime_dir, &loc.home_id, &loc.agent);
    Ok(false)
}

/// stop_all 的结果（F-EXEC-3）：实际发出停止信号的数量 + 逐 agent 收集的
/// 错误（单个失败不中止其余）。signaled_count 只计真正发了信号的 exec——
/// ESRCH 竞态（目标刚消失）计入；shim 已死走对账收尾的不计（没有信号
/// 发出，agent 被标 Failed 而非被停止）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StopAllOutcome {
    pub signaled_count: usize,
    pub errors: Vec<String>,
}

/// 停止某 home 的全部活跃 exec（P-10「停止全部」）。F-EXEC-3：逐 agent 处
/// 理——单个失败（记录损坏、信号失败等）收集进 errors 继续下一个，不再
/// 首错即中止。逐 agent 现读持久化记录（get_agent，与 kill_orphan 同一的
/// 身份安全读）：list_agents 对损坏记录是降级跳过，而这里要发信号，必须
/// 显式暴露「记录损坏、无法安全定位进程」的失败。
pub fn stop_all(runtime_dir: &Path, home_id: &str) -> Result<StopAllOutcome, String> {
    stop_all_with(runtime_dir, home_id, |exec| {
        generic_stop(runtime_dir, &exec.exec_id)
    })
}

/// stop_all 的内芯（F-EXEC-3 pin 的可测缝，§41）：循环本体——错误收集/
/// 继续下一个/只计真实信号——是生产逻辑；逐 agent 的停止操作由 `stop_one`
/// 注入（生产 = stop_exec_signaled；测试注入「身份可验但不可信号」的失败
/// 形态，见 stop_all_continues_after_unsignalable_live_shim_and_signals_the_rest）。
fn stop_all_with(
    runtime_dir: &Path,
    home_id: &str,
    stop_one: impl Fn(&ExecRecord) -> Result<bool, String>,
) -> Result<StopAllOutcome, String> {
    let mut outcome = StopAllOutcome::default();
    for agent_id in layout::agent_ids(runtime_dir, home_id)? {
        let agent = match agents::get_agent(runtime_dir, home_id, &agent_id) {
            Ok(Some(agent)) => agent,
            Ok(None) => continue,
            Err(err) => {
                outcome.errors.push(format!("agent {agent_id}: {err}"));
                continue;
            }
        };
        if !is_active(&agent) {
            continue;
        }
        let Some(exec) = latest_exec(&agent) else {
            continue;
        };
        match stop_one(exec) {
            Ok(signaled) => outcome.signaled_count += usize::from(signaled),
            // P3-b（§43）+ P3-2（§45）：逐 agent 错误必须携带 agent 身份，且
            // 用**展示名**（`Agent N`，与界面行首一致；缺失时回退内部 id）+
            // exec id（精确定位）——退出/停止全部的失败明细只进 stderr/通知
            // 条，内部 id（agent-<execId>）与界面显示名对不上。
            Err(err) => {
                let name = if agent.display_name.is_empty() {
                    &agent.id
                } else {
                    &agent.display_name
                };
                outcome
                    .errors
                    .push(format!("{name} ({}): {err}", exec.exec_id))
            }
        }
    }
    Ok(outcome)
}

/// 单个活跃 agent 的对账（P-8）。返回是否改成了终态。
///
/// §39 reconcile-snapshot-writeback：两个分支都是锁内 compare-and-write——
/// `agent` 是调用方读到的快照，shim 可能在快照之后已落终态。存活分支只在
/// 记录仍活跃时把 attachment 拉回 Live、绝不改 status（此前用快照的 status
/// 回写，可能把 Exited 覆盖回 Running）；已死分支在锁内复核「仍活跃且最新
/// exec 未变」后，才在同一事务里写 failure_detail + Failed + attachment。
fn reconcile_agent(runtime_dir: &Path, home_id: &str, agent: &AgentRecord) -> bool {
    let Some(exec) = latest_exec(agent) else {
        return false;
    };
    let exec_id = exec.exec_id.clone();
    if shim_alive(exec) {
        let _ = agents::update_agent(runtime_dir, home_id, &agent.id, |current| {
            if !is_active(current) || current.attachment == AgentAttachment::Live {
                return false;
            }
            current.attachment = AgentAttachment::Live;
            true
        });
        return false;
    }
    if within_launch_grace(exec) {
        return false;
    }
    let harness_alive = identity_alive(exec.pid, exec.process_start_id.as_deref());
    let attachment = if harness_alive {
        AgentAttachment::Orphan
    } else {
        AgentAttachment::None
    };
    agents::update_agent(runtime_dir, home_id, &agent.id, |current| {
        if !is_active(current) || current.last_exec_id.as_deref() != Some(exec_id.as_str()) {
            return false;
        }
        let Some(e) = current.execs.iter_mut().find(|e| e.exec_id == exec_id) else {
            return false;
        };
        // 拉起宽限期边界上，launcher 可能在快照之后才写入 shim 身份。
        if e.shim_pid != exec.shim_pid || e.shim_start_id != exec.shim_start_id {
            return false;
        }
        if e.failure_detail.is_none() {
            e.failure_detail = Some(agents::SHIM_LOST_MARKER.to_string());
        } else if e.run_id.is_some() && !e.reconciled {
            // shim 写完失败详情、还没写终态就退出：保留原始诊断，也要
            // 让 is_reconcile_target 发现该执行尚未释放的租约。
            e.lease_release_pending = true;
        }
        current.status = AgentRecordStatus::Failed;
        current.attachment = attachment;
        true
    })
    .unwrap_or(false)
}

/// 启动对账：替代 demote。返回改为终态的 agent 数。
pub fn reconcile_on_startup(runtime_dir: &Path) -> usize {
    let mut changed = 0;
    for home_id in layout::home_ids(runtime_dir) {
        let Ok((agents, _)) = agents::list_agents(runtime_dir, &home_id) else {
            continue;
        };
        for agent in &agents {
            // An orphan may outlive the first reconciliation. Retry on
            // subsequent startups even after its agent is terminal.
            for exec in &agent.execs {
                crate::github::candidate::reconcile(runtime_dir, &home_id, &agent.id, exec);
            }
            if is_active(agent) && reconcile_agent(runtime_dir, &home_id, agent) {
                changed += 1;
            }
        }
    }
    changed
}

/// F-EXEC-17：尾随方发现 exec 不再活跃、却始终没读到 exit 行（shim 崩溃 /
/// 被 kill -9）时就地收尾——与启动对账同一判定（`reconcile_agent`）把 agent
/// 落成终态（harness 仍活则 Orphan），并合成一条 exit 事件交给前端收尾。
/// 该 exec 已不是 agent 的最新 exec、或 shim 仍活 / 仍在拉起宽限期内时返回
/// None（不越权改写）。租约不在此释放：调用方走 shim 路径的
/// `executor::reconcile_with_connector`（与启动对账同一条）。
pub fn settle_lost_exec(
    runtime_dir: &Path,
    home_id: &str,
    agent_id: &str,
    exec_id: &str,
    next_seq: u64,
) -> Option<serde_json::Value> {
    let agent = agents::get_agent(runtime_dir, home_id, agent_id).ok()??;
    if latest_exec(&agent)?.exec_id != exec_id {
        return None;
    }
    if is_active(&agent) && !reconcile_agent(runtime_dir, home_id, &agent) {
        return None;
    }
    let agent = agents::get_agent(runtime_dir, home_id, agent_id).ok()??;
    let exec = agent.execs.iter().find(|e| e.exec_id == exec_id)?;
    let status = match agent.status {
        AgentRecordStatus::Exited => "exited",
        AgentRecordStatus::Failed => "failed",
        AgentRecordStatus::Killed => "killed",
        _ => return None,
    };
    let now = agents::now_epoch_ms();
    let duration_ms = now
        .parse::<u128>()
        .unwrap_or(0)
        .saturating_sub(exec.started_at.parse::<u128>().unwrap_or(0));
    Some(serde_json::json!({
        "execId": exec_id,
        "seq": next_seq,
        "ts": now,
        "kind": "exit",
        "status": status,
        "code": exec.exit_code,
        "killReason": exec.kill_reason,
        "durationMs": duration_ms as u64,
        "failureDetail": exec.failure_detail,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    use crate::agents::{register_agent, update_exec, AgentRecordStatus, NewExec};

    fn reg(runtime: &Path, exec_id: &str) -> String {
        reg_mode(runtime, exec_id, crate::agents::ExecMode::Headless)
    }

    /// KTD4：可指定 mode 的注册 helper——交互式 exec 的计数行为（KTD9）需要
    /// 两种形态的记录。
    fn reg_mode(runtime: &Path, exec_id: &str, mode: crate::agents::ExecMode) -> String {
        register_agent(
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
                mode,
                role: crate::agents::ExecRole::Worker,
            },
        )
        .unwrap()
        .id
    }

    fn backdate(runtime: &Path, agent_id: &str, exec_id: &str) {
        update_exec(runtime, "h_t", agent_id, exec_id, |e| {
            e.started_at = "1000000000000".into();
        })
        .unwrap();
    }

    #[test]
    fn github_capacity_tracks_verified_orphan_through_group_exit() {
        use std::os::unix::process::CommandExt;
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let exec = "exec-gh-0123456789abcdef01234567";
        let agent = reg(rt, exec);
        backdate(rt, &agent, exec);
        let mut leader = Command::new("/bin/sleep")
            .arg("10")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = leader.id();
        let mut sibling = Command::new("/bin/sleep")
            .arg("10")
            .process_group(pid as i32)
            .spawn()
            .unwrap();
        let record = |identity| {
            update_exec(rt, "h_t", &agent, exec, |e| {
                e.pid = Some(pid);
                e.process_start_id = identity;
            })
            .unwrap();
        };
        record(None);
        assert_eq!(try_active_exec_count(rt).unwrap(), 0);
        record(Some("reused".into()));
        assert_eq!(try_active_exec_count(rt).unwrap(), 0);
        record(Some(crate::executor::process_start_identity(pid).unwrap()));
        assert_eq!(try_active_exec_count(rt).unwrap(), 1);
        assert_eq!(reconcile_on_startup(rt), 1);
        assert_eq!(try_active_exec_count(rt).unwrap(), 1);
        leader.kill().unwrap();
        leader.wait().unwrap();
        assert_eq!(try_active_exec_count(rt).unwrap(), 1);
        sibling.kill().unwrap();
        sibling.wait().unwrap();
        assert_eq!(try_active_exec_count(rt).unwrap(), 0);
    }

    #[test]
    fn reconcile_retries_private_github_work_after_orphan_exit() {
        use std::fs;
        use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let exec = "exec-gh-0123456789abcdef01234567";
        let agent = reg(rt, exec);
        let dir = layout::agent_dir(rt, "h_t", &agent).unwrap();
        let work = dir.join(".github-work");
        fs::DirBuilder::new().mode(0o700).create(&work).unwrap();
        let mut shim = std::process::Command::new("/bin/sleep")
            .arg("10")
            .spawn()
            .unwrap();
        let id = crate::executor::process_start_identity(shim.id()).unwrap();
        let marker = dir.join(format!("{exec}-{}.lock", shim.id()));
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o400)
            .open(&marker)
            .unwrap();
        fs::write(work.join("private"), "candidate").unwrap();
        fs::write(dir.join("candidate.patch"), "patch").unwrap();
        update_exec(rt, "h_t", &agent, exec, |e| {
            e.shim_pid = Some(shim.id());
            e.shim_start_id = Some(id);
            e.pid = Some(std::process::id());
            e.process_start_id =
                Some(crate::executor::process_start_identity(std::process::id()).unwrap());
        })
        .unwrap();
        shim.kill().unwrap();
        shim.wait().unwrap();
        assert_eq!(reconcile_on_startup(rt), 1);
        assert!(work.join("private").exists(), "the child is still alive");
        update_exec(rt, "h_t", &agent, exec, |e| {
            e.pid = Some(shim.id());
            e.process_start_id = e.shim_start_id.clone();
        })
        .unwrap();
        let held = fs::File::open(&marker).unwrap();
        held.try_lock().unwrap();
        assert_eq!(reconcile_on_startup(rt), 0);
        assert!(work.exists(), "a new child may not be registered yet");
        drop(held);
        let elsewhere = dir.join("elsewhere");
        fs::rename(&work, &elsewhere).unwrap();
        symlink(&elsewhere, &work).unwrap();
        assert_eq!(reconcile_on_startup(rt), 0);
        assert!(work.is_symlink() && elsewhere.join("private").exists());
        fs::remove_file(&work).unwrap();
        fs::rename(&elsewhere, &work).unwrap();
        assert_eq!(reconcile_on_startup(rt), 0);
        assert!(
            !work.exists(),
            "retry cleanup even after agent reached Failed"
        );
        assert_eq!(fs::read(dir.join("candidate.patch")).unwrap(), b"patch");
    }

    /// F-EXEC-17：shim 已死、无 exit 行的 exec 被就地落成 Failed（SHIM_LOST），
    /// 并合成 exit 事件（seq 续接、status=failed）。
    #[test]
    fn settle_lost_exec_marks_failed_and_synthesizes_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let dead = reg(rt, "exec-lost");
        update_exec(rt, "h_t", &dead, "exec-lost", |e| {
            e.shim_pid = Some(std::process::id());
            e.shim_start_id = Some("macos:0:0".into());
        })
        .unwrap();
        backdate(rt, &dead, "exec-lost");

        let exit = settle_lost_exec(rt, "h_t", &dead, "exec-lost", 7).expect("应合成 exit");
        assert_eq!(exit["kind"], "exit");
        assert_eq!(exit["status"], "failed");
        assert_eq!(exit["seq"], 7);
        assert_eq!(exit["execId"], "exec-lost");
        assert!(exit["durationMs"].is_u64());
        let agent = crate::agents::get_agent(rt, "h_t", &dead).unwrap().unwrap();
        assert_eq!(agent.status, AgentRecordStatus::Failed);
        assert_eq!(
            agent.execs[0].failure_detail.as_deref(),
            Some(crate::agents::SHIM_LOST_MARKER)
        );
        assert!(
            crate::agents::is_reconcile_target(&agent.execs[0]),
            "落成终态后仍是对账目标——租约由 shim 路径对账释放"
        );
    }

    #[test]
    fn settle_lost_exec_preserves_existing_diagnostic_and_schedules_release() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let id = reg(rt, "exec-diagnostic");
        update_exec(rt, "h_t", &id, "exec-diagnostic", |e| {
            e.started_at = "0".into();
            e.failure_detail = Some("earlier diagnostic".into());
        })
        .unwrap();
        let exit = settle_lost_exec(rt, "h_t", &id, "exec-diagnostic", 0).unwrap();
        assert_eq!(exit["failureDetail"], "earlier diagnostic");
        assert_eq!(agents::list_reconcile_targets(rt).unwrap().len(), 1);
    }

    #[test]
    fn reconcile_rechecks_shim_identity_installed_after_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let id = reg(rt, "exec-launch");
        backdate(rt, &id, "exec-launch");
        let snapshot = agents::get_agent(rt, "h_t", &id).unwrap().unwrap();
        update_exec(rt, "h_t", &id, "exec-launch", |e| {
            let pid = std::process::id();
            e.shim_pid = Some(pid);
            e.shim_start_id = Some(crate::executor::process_start_identity(pid).unwrap());
        })
        .unwrap();
        assert!(!reconcile_agent(rt, "h_t", &snapshot));
        let current = agents::get_agent(rt, "h_t", &id).unwrap().unwrap();
        assert_eq!(current.status, AgentRecordStatus::Starting);
        assert!(current.execs[0].failure_detail.is_none());
    }

    /// 反例：shim 仍活（本进程冒充）→ 不改写、不合成；非最新 exec 同样不动。
    #[test]
    fn settle_lost_exec_leaves_live_or_stale_exec_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let live = reg(rt, "exec-alive");
        let me = std::process::id();
        let my_start = crate::executor::process_start_identity(me).unwrap();
        update_exec(rt, "h_t", &live, "exec-alive", |e| {
            e.shim_pid = Some(me);
            e.shim_start_id = Some(my_start.clone());
        })
        .unwrap();
        backdate(rt, &live, "exec-alive");
        assert!(settle_lost_exec(rt, "h_t", &live, "exec-alive", 1).is_none());
        assert_eq!(
            crate::agents::get_agent(rt, "h_t", &live)
                .unwrap()
                .unwrap()
                .status,
            AgentRecordStatus::Starting
        );
        assert!(settle_lost_exec(rt, "h_t", &live, "exec-other", 1).is_none());
    }

    #[test]
    fn startup_reconcile_marks_dead_shim_failed_and_keeps_live_shim() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        // 存活 shim：用本测试进程自己的 pid 与起始标识冒充
        let live = reg(rt, "exec-live");
        let me = std::process::id();
        let my_start = crate::executor::process_start_identity(me).unwrap();
        update_exec(rt, "h_t", &live, "exec-live", |e| {
            e.shim_pid = Some(me);
            e.shim_start_id = Some(my_start.clone());
        })
        .unwrap();
        // 已死 shim：起始标识对不上
        let dead = reg(rt, "exec-dead");
        update_exec(rt, "h_t", &dead, "exec-dead", |e| {
            e.shim_pid = Some(me);
            e.shim_start_id = Some("macos:0:0".into());
        })
        .unwrap();
        backdate(rt, &dead, "exec-dead");

        assert_eq!(reconcile_on_startup(rt), 1);
        let a = crate::agents::get_agent(rt, "h_t", &live).unwrap().unwrap();
        assert_eq!(a.status, AgentRecordStatus::Starting);
        assert_eq!(a.attachment, crate::agents::AgentAttachment::Live);
        let d = crate::agents::get_agent(rt, "h_t", &dead).unwrap().unwrap();
        assert_eq!(d.status, AgentRecordStatus::Failed);
        assert_eq!(
            d.execs[0].failure_detail.as_deref(),
            Some(crate::agents::SHIM_LOST_MARKER)
        );
        // 进入 U10 对账目标（释放租约）
        let targets = crate::agents::list_reconcile_targets(rt).unwrap();
        assert_eq!(
            targets
                .iter()
                .map(|t| t.exec_id.as_str())
                .collect::<Vec<_>>(),
            vec!["exec-dead"]
        );
    }

    #[test]
    fn startup_reconcile_spares_fresh_launch_without_shim_pid() {
        let tmp = tempfile::tempdir().unwrap();
        let fresh = reg(tmp.path(), "exec-fresh");
        assert_eq!(reconcile_on_startup(tmp.path()), 0);
        let a = crate::agents::get_agent(tmp.path(), "h_t", &fresh)
            .unwrap()
            .unwrap();
        assert_eq!(
            a.status,
            AgentRecordStatus::Starting,
            "可能有别的进程正在拉起，跳过"
        );
    }

    #[test]
    fn generic_stop_cannot_signal_a_github_attempt_before_ledger_revocation() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let id = "exec-gh-00112233445566778899aabb";
        reg(rt, id);
        assert!(stop_exec(rt, id).unwrap_err().contains("GitHub"));
        let result = stop_all(rt, "h_t").unwrap();
        assert_eq!(result.signaled_count, 0);
        assert_eq!(result.errors.len(), 1);
        assert!(result.errors[0].contains("GitHub"));
    }

    #[test]
    fn stop_exec_is_idempotent_for_unknown_and_finished() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(stop_exec(tmp.path(), "exec-nope").is_ok());
        let id = reg(tmp.path(), "exec-done");
        crate::agents::update_agent_status(
            tmp.path(),
            "h_t",
            &id,
            AgentRecordStatus::Exited,
            crate::agents::AgentAttachment::None,
        )
        .unwrap();
        assert!(stop_exec(tmp.path(), "exec-done").is_ok());
    }

    /// review F9：shim 还活着时，即使状态已是终态，也算活跃（exit 行可能还没写出）。
    #[test]
    fn exec_active_follows_shim_liveness_not_status() {
        let tmp = tempfile::tempdir().unwrap();
        let id = reg(tmp.path(), "exec-tail");
        let me = std::process::id();
        let start = crate::executor::process_start_identity(me).unwrap();
        update_exec(tmp.path(), "h_t", &id, "exec-tail", |e| {
            e.shim_pid = Some(me);
            e.shim_start_id = Some(start.clone());
        })
        .unwrap();
        crate::agents::update_agent_status(
            tmp.path(),
            "h_t",
            &id,
            AgentRecordStatus::Exited,
            crate::agents::AgentAttachment::None,
        )
        .unwrap();
        assert!(exec_active(tmp.path(), "h_t", &id, "exec-tail"));
        assert_eq!(
            active_exec_counts(tmp.path()).total(),
            0,
            "终态 agent 不计入退出确认"
        );
        update_exec(tmp.path(), "h_t", &id, "exec-tail", |e| {
            e.shim_start_id = Some("macos:0:0".into());
        })
        .unwrap();
        assert!(
            !exec_active(tmp.path(), "h_t", &id, "exec-tail"),
            "shim 不在且已终态 → 不活跃"
        );
    }

    #[test]
    fn stop_exec_signals_a_live_shim() {
        let tmp = tempfile::tempdir().unwrap();
        let id = reg(tmp.path(), "exec-sig");
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let start = crate::executor::process_start_identity(pid).unwrap();
        update_exec(tmp.path(), "h_t", &id, "exec-sig", |e| {
            e.shim_pid = Some(pid);
            e.shim_start_id = Some(start.clone());
        })
        .unwrap();
        stop_exec(tmp.path(), "exec-sig").unwrap();
        let status = child.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    /// F-EXEC-3：shim 在存活检查与发信号之间死亡 → kill 得 ESRCH → 视为已
    /// 停止（幂等）。spawn+kill+wait 收割后的 pid 不复存在，kill 必得 ESRCH。
    #[test]
    fn signal_shim_maps_esrch_to_success() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        let _ = child.wait(); // 收割——僵尸不复存在，后续 kill 得 ESRCH
        signal_shim(pid).expect("ESRCH 应映射为成功（目标已停止）");
    }

    /// F-EXEC-3：单个 agent 的记录损坏（get_agent 拒绝解析进程身份——发信号
    /// 前必须能安全定位进程）不得中止其余 agent 的停止；计数只含真正发了
    /// 信号的 exec。
    #[test]
    fn stop_all_continues_past_errors_and_counts_only_signaled() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        // agent-a：活跃 + 存活 shim（真 sleep 进程）——应被发信号并计数
        let good = reg(rt, "exec-good");
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let start = crate::executor::process_start_identity(child.id()).unwrap();
        update_exec(rt, "h_t", &good, "exec-good", |e| {
            e.shim_pid = Some(child.id());
            e.shim_start_id = Some(start);
        })
        .unwrap();
        // agent-b：同样活跃，但 agent.json 损坏 → 停止路径报错（不安全，不
        // 得静默跳过——shim 可能在跑）
        let bad = reg(rt, "exec-bad");
        std::fs::write(
            crate::layout::agent_file(rt, "h_t", &bad).unwrap(),
            "{ broken",
        )
        .unwrap();

        let outcome = stop_all(rt, "h_t").unwrap();
        assert_eq!(
            outcome.signaled_count, 1,
            "健康的 agent 仍被停止: {outcome:?}"
        );
        assert_eq!(outcome.errors.len(), 1, "损坏记录报错但不中止: {outcome:?}");
        assert!(outcome.errors[0].contains(&bad), "{}", outcome.errors[0]);

        // 发出的信号确实送达（SIGTERM）
        let status = child.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    /// F-EXEC-3 计数语义：shim 已死的活跃 agent 走对账收尾（标 Failed），
    /// 没有信号发出——不计入 signaled_count。
    #[test]
    fn stop_all_does_not_count_reconciled_dead_shims() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let dead = reg(rt, "exec-deadshim");
        update_exec(rt, "h_t", &dead, "exec-deadshim", |e| {
            e.shim_pid = Some(u32::MAX);
            e.shim_start_id = Some("macos:0:0".into()); // 身份不匹配 → shim 已死
        })
        .unwrap();
        backdate(rt, &dead, "exec-deadshim");

        let outcome = stop_all(rt, "h_t").unwrap();
        assert_eq!(outcome.signaled_count, 0, "{outcome:?}");
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        let a = crate::agents::get_agent(rt, "h_t", &dead).unwrap().unwrap();
        assert_eq!(a.status, AgentRecordStatus::Failed, "对账收尾仍生效");
    }

    /// F-EXEC-3 的**原始** bug 钉子（§41）：既有 continuation 测试的错误源是
    /// 「记录损坏」这一新分支——旧 `?` 代码用 list_agents（损坏被静默跳过），
    /// 该测试在旧代码同样通过，钉不住「首错即中止」。本测把错误源换成「活的
    /// 已记录 shim 无法发信号」——signal_shim 的 kill 失败（EPERM 等）在旧代
    /// 码同样如实 Err（`stop_exec(..)?` 处中止），只有新代码会继续停止其余。
    ///
    /// 真·「身份可验但不可信号」的进程（pid 1 launchd）在本机不可构造：普通
    /// 用户的 `proc_pidinfo(1, PROC_PIDTBSDINFO)` 得 EPERM（本机运行时验证），
    /// 身份校验先行失败、永远到不了 `kill(1, SIGTERM)` 的 EPERM；root 属主
    /// 进程同样不可读。按 §41 的诚实兜底：逐 agent 停止抽成可测缝
    /// （stop_all_with）——首个 agent 注入与 signal_shim 同形的 kill 失败，
    /// 第二个 agent 走**真实** stop_exec_signaled（真 sleep 进程 + 真身份），
    /// 断言其仍收到 SIGTERM。旧 `?` 形态下首 agent 的 Err 会中止循环、第二
    /// 个 agent 永不被停止——本测即红。
    #[test]
    fn stop_all_continues_after_unsignalable_live_shim_and_signals_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        // agent-a（目录序在前，先被迭代）：活跃 + 存活 shim 记录（pid 1
        // launchd 的形态）。真实世界里 identity_alive 校验通过、kill 得
        // EPERM；本机不可达（见上），经缝注入同形失败。
        let unsignalable = reg(rt, "exec-a-ep");
        update_exec(rt, "h_t", &unsignalable, "exec-a-ep", |e| {
            e.shim_pid = Some(1);
            // 占位身份：可读机器上由 process_start_identity(1) 给出；本测
            // 不经真实身份校验（失败由缝注入），重点在失败后的继续语义。
            e.shim_start_id = Some("macos:1:1".into());
        })
        .unwrap();
        // agent-b：活跃 + 真 sleep 进程的真实身份——必须仍被停止
        let real = reg(rt, "exec-b-sleep");
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let start = crate::executor::process_start_identity(child.id()).unwrap();
        update_exec(rt, "h_t", &real, "exec-b-sleep", |e| {
            e.shim_pid = Some(child.id());
            e.shim_start_id = Some(start);
        })
        .unwrap();

        let outcome = stop_all_with(rt, "h_t", |exec| {
            if exec.exec_id == "exec-a-ep" {
                // 与 signal_shim 的错误同形（kill EPERM 如实上报）——旧代码
                // 在 stop_exec 的 `?` 处即中止
                return Err(format!(
                    "kill(1, SIGTERM): {}",
                    std::io::Error::from_raw_os_error(libc::EPERM)
                ));
            }
            stop_exec_signaled(rt, &exec.exec_id)
        })
        .unwrap();

        assert_eq!(
            outcome.signaled_count, 1,
            "健康 agent 仍被停止: {outcome:?}"
        );
        assert_eq!(
            outcome.errors.len(),
            1,
            "不可信号的失败如实收集: {outcome:?}"
        );
        assert!(
            outcome.errors[0].contains("exec-a-ep"),
            "{}",
            outcome.errors[0]
        );
        // P3-b（§43）+ P3-2（§45）：失败明细必须携带 agent 身份，且用展示名
        // （`Agent N`，register_agent 分配）——界面显示的是展示名，内部 id
        // （agent-<execId>）与界面对不上；exec id 保留作精确定位。
        assert!(
            outcome.errors[0].contains("Agent 1"),
            "失败明细必须含展示名（P3-2）: {}",
            outcome.errors[0]
        );
        assert!(
            outcome.errors[0].contains("exec-a-ep"),
            "失败明细必须保留 exec id（P3-b）: {}",
            outcome.errors[0]
        );
        // 第二个 agent 确实收到 SIGTERM——旧代码（首错即中止）下它永不会被
        // 停止，wait 将一直等不到退出
        let status = child.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            status.signal(),
            Some(libc::SIGTERM),
            "首个 agent 不可信号后，其余 agent 仍必须被停止"
        );
    }

    /// §39 grace-stop-noop：拉起宽限期内（shim 还没记下 pid）没有可发信号
    /// 的目标——必须如实报错，而不是返回 Ok 让界面显示「已停止」。
    #[test]
    fn stop_during_launch_grace_reports_not_yet_stoppable() {
        let tmp = tempfile::tempdir().unwrap();
        let id = reg(tmp.path(), "exec-fresh");
        let err = stop_exec(tmp.path(), "exec-fresh").expect_err("宽限期内不得假装停止成功");
        assert!(err.contains("仍在拉起中"), "{err}");
        let a = crate::agents::get_agent(tmp.path(), "h_t", &id)
            .unwrap()
            .unwrap();
        assert_eq!(a.status, AgentRecordStatus::Starting, "记录不被改写");
        let outcome = stop_all(tmp.path(), "h_t").unwrap();
        assert_eq!(outcome.signaled_count, 0);
        assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
        assert!(outcome.errors[0].contains("exec-fresh"), "{outcome:?}");
    }

    /// §39 reconcile-snapshot-writeback：shim 存活分支不得用过时快照回写
    /// 状态——快照是 Running、磁盘上 shim 已落 Exited 时，对账后仍是 Exited。
    #[test]
    fn reconcile_alive_branch_does_not_write_back_a_stale_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let id = reg(rt, "exec-snap");
        let me = std::process::id();
        let start = crate::executor::process_start_identity(me).unwrap();
        update_exec(rt, "h_t", &id, "exec-snap", |e| {
            e.shim_pid = Some(me);
            e.shim_start_id = Some(start.clone());
        })
        .unwrap();
        crate::agents::update_agent_status(
            rt,
            "h_t",
            &id,
            AgentRecordStatus::Running,
            crate::agents::AgentAttachment::Orphan,
        )
        .unwrap();
        let snapshot = crate::agents::get_agent(rt, "h_t", &id).unwrap().unwrap();
        // 快照之后 shim 收尾写了终态
        crate::agents::update_agent_status(
            rt,
            "h_t",
            &id,
            AgentRecordStatus::Exited,
            crate::agents::AgentAttachment::None,
        )
        .unwrap();
        assert!(!reconcile_agent(rt, "h_t", &snapshot));
        let now = crate::agents::get_agent(rt, "h_t", &id).unwrap().unwrap();
        assert_eq!(
            now.status,
            AgentRecordStatus::Exited,
            "不得被快照覆盖回 Running"
        );
        assert_eq!(now.attachment, crate::agents::AgentAttachment::None);
    }

    /// 同一问题的 shim 已死分支：快照活跃、磁盘已是终态（shim 写完终态后才
    /// 退出）——锁内复核后不得改成 Failed + SHIM_LOST。
    #[test]
    fn reconcile_dead_branch_rechecks_status_under_the_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let id = reg(rt, "exec-done-late");
        update_exec(rt, "h_t", &id, "exec-done-late", |e| {
            e.shim_pid = Some(u32::MAX);
            e.shim_start_id = Some("macos:0:0".into());
        })
        .unwrap();
        backdate(rt, &id, "exec-done-late");
        let snapshot = crate::agents::get_agent(rt, "h_t", &id).unwrap().unwrap();
        crate::agents::update_agent_status(
            rt,
            "h_t",
            &id,
            AgentRecordStatus::Exited,
            crate::agents::AgentAttachment::None,
        )
        .unwrap();
        assert!(!reconcile_agent(rt, "h_t", &snapshot));
        let now = crate::agents::get_agent(rt, "h_t", &id).unwrap().unwrap();
        assert_eq!(now.status, AgentRecordStatus::Exited);
        assert!(now.execs[0].failure_detail.is_none());
    }

    /// shim_maybe_alive 判定表：无 pid → 否；身份匹配 → 是；身份不匹配 →
    /// 否；身份缺失但 pid 存在 → 是（未知按存活）；pid 已不存在 → 否。
    #[test]
    fn shim_maybe_alive_treats_unknown_identity_as_alive() {
        let me = std::process::id();
        let start = crate::executor::process_start_identity(me).unwrap();
        let rec = |pid: Option<u32>, start: Option<&str>| ExecRecord {
            shim_pid: pid,
            shim_start_id: start.map(str::to_string),
            ..Default::default()
        };
        assert!(!shim_maybe_alive(&rec(None, None)));
        assert!(shim_maybe_alive(&rec(Some(me), Some(&start))));
        assert!(!shim_maybe_alive(&rec(Some(me), Some("macos:0:0"))));
        assert!(shim_maybe_alive(&rec(Some(me), None)));
        let mut gone = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let gone_pid = gone.id();
        gone.wait().unwrap();
        assert!(!shim_maybe_alive(&rec(Some(gone_pid), None)));
    }

    /// F-SP2-2：start-id 在场、身份读失败且失败为权限类 → 判死。macOS 的
    /// proc_pidinfo(1, PROC_PIDTBSDINFO) 对其他用户进程（launchd）返回
    /// EPERM，kill(1,0) 同样 EPERM（pid_live 视为存活）——旧代码回落
    /// pid_live 把被复用的 pid 当「shim 可能存活」，对账永远跳过、租约
    /// 无限期卡住。shim 恒以当前用户运行：EPERM = pid 已属别人的进程 →
    /// 不是我们的 shim。前置核实本机形态（root 下 pid 1 可读则跳过）。
    #[test]
    fn shim_maybe_alive_treats_eperm_identity_failure_as_dead() {
        let err = match crate::executor::process_start_identity_detailed(1) {
            Ok(_) => return, // 本机可读 pid 1（如 root）——形态不可构造
            Err(err) => err,
        };
        assert!(
            err.is_permission(),
            "前置：pid 1 的身份读失败应为权限类（EPERM）：{err:?}"
        );
        assert!(
            omt_client::pid_live(1),
            "前置：kill(1,0) 得 EPERM → pid_live 视为存活"
        );
        let rec = ExecRecord {
            shim_pid: Some(1),
            shim_start_id: Some("macos:1:1".into()),
            ..Default::default()
        };
        assert!(
            !shim_maybe_alive(&rec),
            "EPERM（pid 属其他用户）= 不是我们的 shim → 判死，不得回落 pid_live"
        );
    }

    /// F-SP2-2 判定表（缝注入，跨平台确定）：权限类失败 → 死（即便
    /// pid_live 为真）；其余失败 → 维持「未知按存活」；start-id 缺失 →
    /// 不受影响。
    #[test]
    fn shim_maybe_alive_eperm_is_dead_other_errors_stay_maybe_alive() {
        use crate::executor::ProcessIdentityError;
        let me = std::process::id();
        assert!(omt_client::pid_live(i64::from(me)), "前置：本进程存活");
        let rec = ExecRecord {
            shim_pid: Some(me),
            shim_start_id: Some("macos:0:0".into()),
            ..Default::default()
        };
        let eperm = |_| {
            Err(ProcessIdentityError {
                message: "读取 pid 起始身份失败: Operation not permitted".into(),
                errno: Some(libc::EPERM),
            })
        };
        assert!(
            !shim_maybe_alive_with(&rec, eperm),
            "EPERM = pid 已属其他用户 → 判死"
        );
        let other = |_| {
            Err(ProcessIdentityError {
                message: "读取 pid 起始身份失败: nope".into(),
                errno: None,
            })
        };
        assert!(
            shim_maybe_alive_with(&rec, other),
            "其余失败维持「未知按存活」（§45/§47 保守方向）"
        );
        let no_start_id = ExecRecord {
            shim_pid: Some(me),
            shim_start_id: None,
            ..Default::default()
        };
        assert!(
            shim_maybe_alive_with(&no_start_id, eperm),
            "缺 start-id 的既有语义（接受的成本）不因 EPERM 改变"
        );
    }

    /// §49「并发计数把读不出的 home 当 0」：退出确认的 active_exec_count 保持
    /// 宽松（计 0，不拦用户退出）；容量检查的 try_active_exec_count 传播错误
    /// 并携带 home 身份。构造：agent.json 损坏（触发锁内恢复）+ companion lock
    /// 不可打开（目录形态）→ list_agents Err。
    #[test]
    fn active_exec_count_lenient_but_try_version_propagates() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let id = reg(rt, "exec-cnt-broken");
        let agent_file = crate::layout::agent_file(rt, "h_t", &id).unwrap();
        std::fs::write(&agent_file, "{ broken").unwrap();
        let lock_file = agent_file.with_file_name("agent.json.lock");
        std::fs::remove_file(&lock_file).ok();
        std::fs::create_dir_all(&lock_file).unwrap();

        assert_eq!(
            active_exec_counts(rt).total(),
            0,
            "退出确认保持宽松：读不出的 home 计 0"
        );
        let err = try_active_exec_count(rt).unwrap_err();
        assert!(err.contains("h_t"), "错误必须携带 home 身份: {err}");
        assert!(err.contains("lock"), "错误必须点名底层原因: {err}");
    }

    /// KTD9：交互式 exec 不占派发名额——`try_active_exec_count`（容量检查）
    /// 只数 headless；`active_exec_counts`（退出确认）分别返回终端与其他。
    /// 记录无 shim pid 且刚启动 → 拉起宽限期内视为活跃，无需真实进程。
    #[test]
    fn interactive_execs_do_not_consume_dispatch_capacity() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        for i in 0..4 {
            reg_mode(
                rt,
                &format!("exec-term-{i}"),
                crate::agents::ExecMode::Interactive,
            );
        }
        reg(rt, "exec-headless");
        reg_mode(rt, "exec-term-4", crate::agents::ExecMode::Interactive);
        let counts = active_exec_counts(rt);
        assert_eq!(counts.terminals, 5, "{counts:?}");
        assert_eq!(counts.others, 1, "{counts:?}");
        assert_eq!(counts.total(), 6);
        // 容量口径：只数 headless（1 个），maxConcurrent=4 时照常放行
        assert_eq!(try_active_exec_count(rt).unwrap(), 1);
        let policy = crate::policy::ExecPolicy {
            max_concurrent: 4,
            ..Default::default()
        };
        crate::policy::check_capacity(&policy, try_active_exec_count(rt).unwrap())
            .expect("4 个交互式终端 + maxConcurrent=4：MCP/CLI 派发容量检查照常放行（KTD9）");
    }
}
