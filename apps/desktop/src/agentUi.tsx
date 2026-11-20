/**
 * U5 agents UI 叶模块：跨面板共享的最小展示原语——`agentDisplayName`
 * 展示名与 `ConfirmStopButton` 两段式终止控件。独立成叶（只依赖 react 与
 * types，不 import 任何面板模块）：TranscriptView / TreePanel /
 * ExecutionDialog 从这里取符号，避免此前「面板模块当工具枢纽」造成的
 * TranscriptView ↔ AgentsPanel 循环导入。
 */
import { useEffect, useRef, useState } from 'react'
import type { AgentRecord, LeaseNotice } from './types'

/** U18：已选引用允许重试，持久化或认证状态可能已改变。 */
export function codexResumeIssue(agent: AgentRecord): string | null {
  if (agent.harness !== 'codex') return null
  const exec = agent.execs.find(exec => exec.execId === agent.lastExecId)
  if (exec?.mode !== 'interactive' || exec.role !== 'master') return null
  const active = agent.status === 'starting' || agent.status === 'running'
  const selection = exec.codexSession?.selection
  if (active && (!selection || selection === 'unknown' || selection === 'pending')
    && !exec.codexSession?.diagnostic) return null
  if (selection === 'unknown' && exec.codexSession?.revision === 0
    && exec.codexSession.resumeTarget && !exec.harnessSessionRef) return null
  if (exec.codexSession?.selection !== 'selected' || !exec.harnessSessionRef) {
    return '当前 Codex 会话引用尚未确认，无法恢复；不会使用其他会话。'
  }
  if (exec.codexSession.persistence === 'unavailable') {
    return '当前会话尚未保存或预检失败；保存会话或修复配置后可再次恢复。'
  }
  return null
}

/** 两段式确认的自动还原窗口（ConfirmStopButton / ConfirmStopAllButton 与
 * F-EXEC-14(4) 删除的「放弃租约并删除」第二步共用）。 */
export const CONFIRM_RESET_MS = 3000

/** 展示名：harness 给出的 title 优先，回退记录 displayName（P0 即 Agent N）。 */
export function agentDisplayName(agent: AgentRecord): string {
  return agent.title ?? agent.displayName
}

/**
 * 两段式终止控件（原 §九-8）：首击变行内「确认终止：将释放 N 个已认领项」
 * （N 未知时省略计数），3s 无操作还原，二击执行。
 */
export function ConfirmStopButton({
  claimed,
  onConfirm,
  busy = false,
}: {
  claimed: number | null
  onConfirm: () => void
  /** F-TERM-140：exec_stop 在途——显示「停止中…」并禁用（优先于确认态） */
  busy?: boolean
}) {
  const [arming, setArming] = useState(false)
  useEffect(() => {
    if (!arming) return
    const timer = setTimeout(() => setArming(false), CONFIRM_RESET_MS)
    return () => clearTimeout(timer)
  }, [arming])
  if (busy) {
    return (
      <button className="chip agent-stop-btn" disabled onClick={event => event.stopPropagation()}>
        停止中…
      </button>
    )
  }
  if (!arming) {
    return (
      <button
        className="chip agent-stop-btn"
        onClick={event => {
          event.stopPropagation()
          setArming(true)
        }}
      >
        终止
      </button>
    )
  }
  return (
    <span className="confirm-stop" onClick={event => event.stopPropagation()}>
      确认终止{claimed !== null ? `：将释放 ${claimed} 个已认领项` : ''}
      <button
        className="chip active"
        onClick={event => {
          event.stopPropagation()
          onConfirm()
        }}
      >
        确认终止
      </button>
      <button
        className="chip"
        onClick={event => {
          event.stopPropagation()
          setArming(false)
        }}
      >
        取消
      </button>
    </span>
  )
}

/**
 * review F7/F14（P-10）：「停止全部」两段式确认（误点保护不弱于单个终止），
 * 进行中禁用；确认文案带运行数与已认领项总数。
 */
export function ConfirmStopAllButton({
  running,
  claimed,
  busy,
  onConfirm,
}: {
  running: number
  claimed: number | null
  busy: boolean
  onConfirm: () => void
}) {
  const [arming, setArming] = useState(false)
  // §39 fe-a11y-stopall：第二步出现时焦点落在「取消」（安全默认——回车不会
  // 误触确认）；第二步结束（确认、取消、3s 自动复位）后焦点回到「停止全部」
  // （确认时要等「停止中…」结束、按钮重新出现）；Esc 取消。
  // §49 stopall-reset-focus-steal：复位只把焦点还给「停止全部」当焦点仍落在
  // 确认区（区域随复位卸载，浏览器把焦点落回 body）或 body——用户已把焦点
  // 移到别处（其他按钮/输入）时不得抢回。
  const cancelRef = useRef<HTMLButtonElement | null>(null)
  const triggerRef = useRef<HTMLButtonElement | null>(null)
  const restoreFocusRef = useRef(false)
  useEffect(() => {
    if (!arming) return
    const timer = setTimeout(() => setArming(false), CONFIRM_RESET_MS)
    return () => clearTimeout(timer)
  }, [arming])
  useEffect(() => {
    if (arming) {
      restoreFocusRef.current = true
      cancelRef.current?.focus()
    } else if (!busy && restoreFocusRef.current) {
      restoreFocusRef.current = false
      const active = document.activeElement
      if (active === document.body || active === null) {
        triggerRef.current?.focus()
      }
    }
  }, [arming, busy])
  if (busy) {
    return (
      <button type="button" className="chip agents-stop-all" disabled>
        停止中…
      </button>
    )
  }
  if (!arming) {
    return (
      <button
        ref={triggerRef}
        type="button"
        className="chip agents-stop-all"
        title="只停止当前 workspace 中可控的 agent；不受控（orphan）的需单独强制终止"
        onClick={() => setArming(true)}
      >
        停止全部
      </button>
    )
  }
  return (
    <span
      className="confirm-stop agents-stop-all"
      onKeyDown={event => {
        if (event.key === 'Escape') {
          event.preventDefault()
          setArming(false)
        }
      }}
    >
      确认停止 {running} 个 agent{claimed !== null ? `，将释放 ${claimed} 个已认领项` : ''}
      <button
        type="button"
        className="chip active"
        onClick={() => {
          setArming(false)
          onConfirm()
        }}
      >
        确认
      </button>
      <button ref={cancelRef} type="button" className="chip" onClick={() => setArming(false)}>
        取消
      </button>
    </span>
  )
}

/**
 * review F8（P-10）：失败详情的展示文案。已知的内部标记（omt-exec 的
 * `SHIM_LOST_MARKER` 与重启对账标记）映射为可读说明，其余截断原文。
 * F-EXEC-5 residue（§41）：`canResume = false`（orphan——不受控、pid 仍
 * 存活，续跑会被服务端 append_exec 守卫拒绝）时不得承诺「可续跑」，改指
 * 路「先强制终止后重新派发」。
 */
export function describeFailure(detail: string, canResume = true): string {
  if (detail === 'exec shim exited before finishing') {
    return canResume
      ? '执行进程异常退出（运行项会在对账时释放，可续跑）'
      : '执行进程异常退出（运行项会在对账时释放，请先强制终止后重新派发）'
  }
  if (detail === 'app restarted before exec finished') {
    return canResume
      ? '应用重启时执行被中断（运行项会在对账时释放，可续跑）'
      : '应用重启时执行被中断（运行项会在对账时释放，请先强制终止后重新派发）'
  }
  return detail.length > 120 ? `${detail.slice(0, 120)}…` : detail
}

/**
 * §47 release-results-hidden：强制删除时被放弃的租约——应用级通知列表（任何
 * 页面都可见，直到逐条关闭）。每条带「前往 Runs」与「知道了」。
 * §49 lease-notice-switch-home：通知跨 home 保留，「前往 Runs」带该条的
 * homeId——App 侧先切到对应 home 再打开 Runs（此前只开当前 home 的 Runs，
 * 用户在别的 home 上找不到被放弃的 run）。
 */
export function LeaseNoticeBanner({
  notices,
  onDismiss,
  onOpenRuns,
}: {
  notices: LeaseNotice[]
  onDismiss: (agentId: string) => void
  onOpenRuns: (homeId: string) => void
}) {
  if (notices.length === 0) return null
  return (
    <div className="error-banner lease-notices" role="alert">
      {notices.map(notice => (
        <div className="lease-notice" key={notice.agentId}>
          <p>{notice.text}</p>
          <div className="chip-row">
            <button className="chip" onClick={() => onOpenRuns(notice.homeId)}>
              前往 Runs
            </button>
            <button className="chip" onClick={() => onDismiss(notice.agentId)}>
              知道了
            </button>
          </div>
        </div>
      ))}
    </div>
  )
}
