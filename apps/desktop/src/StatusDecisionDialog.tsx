/**
 * U13 / R23 / KTD18：接管会话结束后的 ticket 状态裁决对话框。接管 exec
 * 终态时由 shim 落 `pendingStatusDecision`；桌面端在 agents 刷新时发现
 * 标记即弹出本对话框（含应用重启后的首次拉取——「接管期间关掉桌面端」
 * 的形态）。omt 不自动改 ticket 状态：由用户在这里选；对应节点已删除时
 * 跳过裁决并直接清除标记。
 */
import { useEffect, useRef, useState } from 'react'
import { takeoverDecisionClear } from './bridge'
import type { AgentRecord, NodeStatus, OmtNode } from './types'

/** 裁决可选的 ticket 状态（archived 不是裁决目标——那是归档动作）。 */
const DECISION_STATUSES: Array<{ value: NodeStatus; label: string }> = [
  { value: 'open', label: '待处理' },
  { value: 'in_progress', label: '进行中' },
  { value: 'done', label: '完成' },
  { value: 'blocked', label: '受阻' },
  { value: 'skipped', label: '跳过' },
]

interface PendingItem {
  agent: AgentRecord
  /** 带 pendingStatusDecision 的 exec（每 agent 取最新一个） */
  exec: AgentRecord['execs'][number]
  /** 该子 agent 最后一个 headless exec 所在的节点（裁决对象） */
  nodeId: string | null
}

/** 收集待裁决项：同 agent 多个 pending 只留最新（其余随该 agent 的下一次
 * 接管硬校验被拦，实际不会累积）。 */
export function collectPendingDecisions(agents: AgentRecord[]): PendingItem[] {
  const items: PendingItem[] = []
  for (const agent of agents) {
    const exec = [...agent.execs].reverse().find(e => e.pendingStatusDecision)
    if (!exec) continue
    const nodeId =
      [...agent.execs].reverse().find(e => e.mode !== 'interactive' && e.nodeId)?.nodeId ?? null
    items.push({ agent, exec, nodeId })
  }
  return items
}

/** §89 F-TERM-107：节点森林展平为 byId 表——node/tree 返回的是根节点
 * 森林，真实 ticket 嵌在 children 里；用根数组 some() 比对会把嵌套 ticket
 * 误判为「已删除」并静默清掉待裁决标记。 */
function flattenNodes(nodes: OmtNode[]): Map<string, OmtNode> {
  const byId = new Map<string, OmtNode>()
  const walk = (list: OmtNode[]) => {
    for (const node of list) {
      byId.set(node.id, node)
      if (node.children) walk(node.children)
    }
  }
  walk(nodes)
  return byId
}

// 每个待清除的 exec 独立重试。节点重现、标记消失或切换工作区会卸载该项，
// 取消下一次尝试；父组件刷新时即使 onResolved 换引用也不重置重试次数。
const CLEAR_DELAYS_MS = [0, 1000, 2000]

function DeletedTicketCleanup({ item, onResolved }: { item: PendingItem; onResolved: () => void }) {
  const { execId } = item.exec
  const [attempt, setAttempt] = useState(0)
  const onResolvedRef = useRef(onResolved)
  onResolvedRef.current = onResolved
  useEffect(() => {
    if (attempt >= CLEAR_DELAYS_MS.length) return
    let cancelled = false
    const timer = setTimeout(() => {
      if (cancelled) return
      void takeoverDecisionClear(execId).then(
        () => { if (!cancelled) onResolvedRef.current() },
        () => { if (!cancelled) setAttempt(n => n + 1) },
      )
    }, CLEAR_DELAYS_MS[attempt])
    return () => { cancelled = true; clearTimeout(timer) }
  }, [execId, attempt])

  if (attempt < CLEAR_DELAYS_MS.length) return null
  return (
    <p className="error" role="alert">
      {item.agent.title ?? item.agent.displayName} 的接管裁决标记清除失败。
      <button className="chip" onClick={() => setAttempt(0)}>重试清除</button>
    </p>
  )
}

export function StatusDecisionDialog({
  agents,
  nodes,
  nodesLoaded,
  onUpdateNodeStatus,
  onResolved,
}: {
  agents: AgentRecord[]
  nodes: OmtNode[]
  /** §89 F-TERM-107：node/tree 首次成功拉取之前不做「节点已删除」判定 */
  nodesLoaded: boolean
  /** store.updateNode 的形状：成功返回 null，失败返回错误文案 */
  onUpdateNodeStatus: (nodeId: string, status: string, revision?: number) => Promise<string | null>
  /** 裁决 / 自动清除后重拉（refreshAgents + refreshNodes 由调用方决定） */
  onResolved: () => void
}) {
  const pending = collectPendingDecisions(agents)
  const [error, setError] = useState<string | null>(null)
  const [deciding, setDeciding] = useState(false)
  // 节点已删除（或没有可裁决的节点）：跳过裁决、直接清除标记（KTD18）。
  // 节点未加载完成时不下「已删除」的结论——否则 agents 先回 / node/tree
  // 失败的窗口里所有标记都会被清掉，「重启后再弹」也随之失效。
  const byId = flattenNodes(nodes)
  const deletable =
    nodesLoaded && pending.length > 0
      ? pending.filter(item => !item.nodeId || !byId.has(item.nodeId))
      : []
  const visible = pending.filter(item => item.nodeId && byId.get(item.nodeId))

  const decide = async (item: PendingItem, status: NodeStatus, revision?: number) => {
    if (!item.nodeId) return
    setDeciding(true)
    setError(null)
    const err = await onUpdateNodeStatus(item.nodeId, status, revision)
    if (err) {
      setError(err)
      setDeciding(false)
      return
    }
    try {
      await takeoverDecisionClear(item.exec.execId)
    } catch (clearErr) {
      // 状态已更新——清除失败不阻塞，标记会在下一轮刷新重现并重试清除
      setError(String(clearErr))
      setDeciding(false)
      onResolved()
      return
    }
    setDeciding(false)
    onResolved()
  }

  const dialog = visible.length > 0 && (
    <div className="status-decision-dialog" role="dialog" aria-label="接管会话已结束——请裁决 ticket 状态">
      <p className="status-decision-title">
        接管会话已结束——请为对应 ticket 选择状态（omt 不会自动改动）：
      </p>
      {visible.map(item => {
        const node = byId.get(item.nodeId!)!
        return (
          <div key={item.exec.execId} className="status-decision-item">
            <span className="agent-name">{item.agent.title ?? item.agent.displayName}</span>
            <span className="mono node-ref" title={item.nodeId ?? undefined}>{item.nodeId}</span>
            <span className="muted">{node.title}</span>
            <span className="muted">（当前：{DECISION_STATUSES.find(s => s.value === node.status)?.label ?? node.status}）</span>
            <span className="row-spacer" />
            {DECISION_STATUSES.map(s => (
              <button
                key={s.value}
                className="chip"
                disabled={deciding}
                onClick={() => void decide(item, s.value, node.revision)}
              >
                {s.label}
              </button>
            ))}
          </div>
        )
      })}
      {error && <p className="error" role="alert">{error}</p>}
    </div>
  )
  return (
    <>
      {deletable.map(item => (
        <DeletedTicketCleanup key={item.exec.execId} item={item} onResolved={onResolved} />
      ))}
      {dialog}
    </>
  )
}
