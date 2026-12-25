/**
 * U5 (R-E): Agents 面板 —— agent 列表（运行中 + 历史，跨重启保留）+
 * 选中 agent 的 TranscriptView。列表按 status 分组（Running/Starting 在
 * 前，Exited/Failed/Killed 次之）；Orphan 行带「不受控·只读」角标：执行
 * 进程已丢失、harness 仍活，只能强制终止，不可 exec_stop，仅提供「强制
 * kill pid」（§3.2）。
 *
 * run item 统计走 run/get 单 run 拉取（§四：不挂 run/list 全量刷新），
 * 按 runId 缓存避免重复拉取；claimed 判定 =
 * executorActor.endsWith('/exec:<execId>')（嵌套命名空间，KD 定稿）。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { omtCall, type ExecStartOutcome, type StopAllOutcome, type TranscriptEvent } from './bridge'
import type {
  AgentRecord,
  CorruptAgent,
  ExecRecord,
  LegacyUnmigrated,
  OmtNode,
  RunDetail,
  RunItemView,
  TerminalSessionState,
  CrossHomeChild,
} from './types'
import type { HarnessEntry } from './store'
import { harnessList, takeoverUnsupportedReason } from './store'
import { claimedCountForExec, danglingBindingsOf, nodeTitlesById } from './store'
import {
  agentDisplayName,
  ConfirmStopAllButton,
  ConfirmStopButton,
  describeFailure,
  codexResumeIssue,
} from './agentUi'
import { TranscriptView } from './TranscriptView'
import { TerminalPane, type TerminalConn } from './TerminalPane'
import { StatusDecisionDialog } from './StatusDecisionDialog'
import { DeleteIcon } from './icons'
import { ask } from '@tauri-apps/plugin-dialog'

// §41：无降级时的稳定空表（默认参数；避免每渲染新建数组击穿下游 memo）
const EMPTY_CORRUPT: CorruptAgent[] = []
// F-TERM-147/151：同上——run 统计 effect 依赖 crossHomeChildren，默认参数
// 每渲染新建数组会让 effect 反复 teardown，在途 pull 的结果被 cancelled
// 挡在 state 门外（统计永不显示）
const EMPTY_CROSS_CHILDREN: CrossHomeChild[] = []
/** F-TERM-140：stoppingExecs 的稳定空表（同上） */
const EMPTY_STOPPING: string[] = []
/** F-TERM-150：knownWorkspaces 的稳定空表（同上） */
const EMPTY_KNOWN_WS: Array<{ homeId: string; name: string }> = []

/** 最新 exec：lastExecId 指针优先，缺失时回退 execs[] 末位。 */
function latestExecOf(agent: AgentRecord): ExecRecord | null {
  if (agent.execs.length === 0) return null
  return agent.execs.find(e => e.execId === agent.lastExecId) ?? agent.execs[agent.execs.length - 1]
}

/** A8：发起方标签——按来源分别说明（cli / mcp）；desktop 与旧记录不显示 */
export function originLabel(origin: 'cli' | 'mcp'): { text: string; title: string } {
  return origin === 'mcp'
    ? { text: 'MCP', title: '由 MCP（主控 agent）发起' }
    : { text: 'CLI', title: '由 CLI 发起' }
}

/**
 * A8 发起方小标签：只标 cli / mcp（desktop 派发是桌面自身的常规路径、旧
 * 记录无该字段——两者都不标）。标签反映的是**当前显示的那次 exec**：
 * 经 MCP 拉起、后来在桌面端续跑的 agent 标签会消失——如实反映「当前
 * 这次执行由谁发起」。
 */
function OriginChip({ origin }: { origin?: 'desktop' | 'cli' | 'mcp' | null }) {
  if (origin !== 'cli' && origin !== 'mcp') return null
  const { text, title } = originLabel(origin)
  return <span className="chip origin-chip" title={title} aria-label={title}>{text}</span>
}

/**
 * F-TERM-40(1)(2)：终端会话状态的推导口径——会话条目优先；无条目（重启后
 * /面板没看过）时从 agent 记录推导：运行中 = 重连中（attach 后升级为已连
 * 接），终态按 exitCode/killReason 分正常退出 / 异常退出，不再一律
 * 「已连接」或误报「无法恢复」。exit 信息一并带给面板。
 */
export function derivedTerminalConn(
  agent: AgentRecord,
  sessions: Record<string, TerminalSessionState>,
): { conn: TerminalSessionState['conn']; exit: { code: number | null; killReason: string | null } | undefined } {
  const exec = latestExecOf(agent)
  const session = exec ? sessions[exec.execId] : undefined
  const code = exec?.exitCode ?? null
  const killReason = exec?.killReason ?? null
  // F-TERM-77：exec 记录的终态永远赢过会话条目——面板不在场时没人收
  // exit 帧，会话里的 attached 会把已退出的会话永远显示成「已连接」，
  // 再选中时按 attached attach 得到 stale，又把正常退出误报成「无法恢复」。
  const terminal = agent.status === 'exited' || agent.status === 'killed' || agent.status === 'failed'
  if (terminal) {
    // U18：不可恢复时不投影 exit，避免迟到的 stale 回应把状态改回正常退出。
    if (codexResumeIssue(agent)) return { conn: 'unrecoverable', exit: undefined }
    // F-TERM-90：killReason 只把 user（用户主动停止）算正常退出，其余
    //（maxduration / external-N / orphan 的 SIGKILL 等）都是异常终止；
    // agent 记录的 failed（含 exitCode null、failureDetail 形态）同理。
    const failed = agent.status === 'failed'
      || (killReason !== null && killReason !== 'user')
      || (code !== null && code !== 0)
    if (failed) {
      return { conn: 'failed', exit: { code, killReason } }
    }
    return { conn: 'exited', exit: { code, killReason } }
  }
  if (agent.status === 'running' || agent.status === 'starting') {
    // 活跃：面板在场（attached/evicted 等）时会话条目说了算；缺位 = 后台
    // 运行、尚未被本窗口跟随
    if (session) return { conn: session.conn, exit: session.exit }
    return { conn: 'reconnecting', exit: undefined }
  }
  return { conn: session?.conn ?? 'reconnecting', exit: session?.exit }
}

/** R28：终端连接状态的列表行文案（与面板 statusText 同源语义）。 */
const TERMINAL_CONN_LABEL: Record<TerminalSessionState['conn'], string> = {
  starting: '启动中',
  attached: '已连接',
  reconnecting: '重连中',
  evicted: '已在别处连接',
  exited: '正常退出',
  failed: '异常退出',
  unrecoverable: '无法恢复',
}

/** 列表分组：活跃在前、Orphan（不受控）居中、终态殿后。 */
function groupAgents(agents: AgentRecord[]): {
  active: AgentRecord[]
  orphan: AgentRecord[]
  finished: AgentRecord[]
} {
  const active: AgentRecord[] = []
  const orphan: AgentRecord[] = []
  const finished: AgentRecord[] = []
  for (const agent of agents) {
    if (agent.attachment === 'orphan') orphan.push(agent)
    else if (agent.status === 'running' || agent.status === 'starting') active.push(agent)
    else finished.push(agent)
  }
  return { active, orphan, finished }
}

interface RunStat {
  done: number
  failed: number
  items: RunItemView[]
}

function statsOf(detail: RunDetail): RunStat {
  const items = detail.items ?? []
  return {
    done: items.filter(i => i.state === 'done').length,
    failed: items.filter(i => i.state === 'failed').length,
    items,
  }
}

/** F-TERM-161：统计重扫的定时器周期（与 agents 的 5s 静默轮询同节奏；
 * 只在还有无 agent 的 running run / 待重试拉取 / 待确认项时工作）。 */
const RUN_SCAN_INTERVAL_MS = 5000
/** F-TERM-165：失败重拉的指数退避——连续失败 N 次后延迟
 * `INTERVAL * 2^(N-1)`，封顶 60s（跨工作区 home 未打开等长期失败形态
 * 不再每 5s 一次 run/get）。 */
const RUN_RETRY_BACKOFF_CAP_MS = 60_000

/** F-TERM-151：run 统计的缓存键——run 编号与工单编号都是每个 home 各自
 * 计数，键必须带 homeId，跨工作区的同号 run 才不会串到一起。 */
const statKey = (homeId: string, runId: string) => `${homeId}/${runId}`
const splitStatKey = (key: string): { homeId: string; runId: string } => {
  const slash = key.indexOf('/')
  return { homeId: key.slice(0, slash), runId: key.slice(slash + 1) }
}

/**
 * §41 legacy-degraded-permanent：降级横幅如实说明来源——旧版 home 级文件
 * 未迁移（损坏 / 尚未迁移 / 只剩留证）与单个 agent 记录损坏分别呈现。旧文案
 * 「已降级为空列表（损坏文件已留证 .corrupt-*）」与事实不符：列表并不为空，
 * 旧文件也没有被改名。
 * - 旧文件不可解析：两步控件「确认并归档」→「确认归档」/「取消」（与
 *   ConfirmStopAllButton 同形），进行中禁用；失败就地显示在按钮旁（不依赖
 *   全局 error——其他刷新会清掉它）。成功提示由面板持有（横幅随降级解除消失）。
 * - 单个 agent 损坏：写明目录与留证文件名，以及解冻办法。
 */
export function DegradedBanner({
  legacy,
  corruptAgents,
  onArchive,
}: {
  legacy: LegacyUnmigrated | null
  corruptAgents: CorruptAgent[]
  onArchive?: () => Promise<void>
}) {
  const [step, setStep] = useState<'idle' | 'armed' | 'busy'>('idle')
  const [archiveError, setArchiveError] = useState<string | null>(null)
  const lines: string[] = []
  if (legacy && legacy.parseable) {
    lines.push(
      `旧版 agents.json 尚未迁移（${legacy.path}）：重启桌面端会自动迁移；迁移完成前绑定清理已冻结。`,
    )
  } else if (legacy) {
    const evidence =
      legacy.corruptEvidence.length > 0 ? `；损坏留证：${legacy.corruptEvidence.join('、')}` : ''
    lines.push(
      legacy.present
        ? `旧版 agents.json 已损坏、未能迁移（${legacy.path}${evidence}）：其中的 agent 不在下方列表中，为防误删，绑定清理已冻结。`
        : `旧版 agents.json 曾损坏，留证尚未处理（${legacy.path}${evidence}）：为防误删，绑定清理已冻结。`,
    )
  }
  for (const corrupt of corruptAgents) {
    const evidence =
      corrupt.evidence.length > 0 ? `留证 ${corrupt.evidence.join('、')}` : 'agent.json 无法解析'
    lines.push(
      `agent 记录已损坏：${corrupt.dir}（${evidence}），该 agent 未在列表中显示，绑定清理已冻结。删除该留证文件，或修复后改名回 agent.json，下次刷新即解冻。`,
    )
  }
  if (lines.length === 0) lines.push('部分 agent 记录读取失败；绑定清理已冻结。')
  const archivable = legacy !== null && !legacy.parseable && onArchive !== undefined
  const runArchive = async () => {
    if (!onArchive) return
    setStep('busy')
    setArchiveError(null)
    try {
      await onArchive()
    } catch (err) {
      setArchiveError(err instanceof Error ? err.message : String(err))
    } finally {
      setStep('idle')
    }
  }
  return (
    <div className="error-banner degraded-banner" role="alert">
      {lines.map(line => (
        <p key={line}>{line}</p>
      ))}
      {archivable && (
        <>
          <p className="hm-hint">
            「确认并归档」会把旧文件与留证移入同目录的 .recovered/，绑定清理随之解冻——指向这些旧 agent
            的绑定会被视为失效。
          </p>
          <div className="chip-row">
            {step === 'idle' && (
              <button
                className="chip"
                onClick={() => {
                  setArchiveError(null)
                  setStep('armed')
                }}
              >
                确认并归档
              </button>
            )}
            {step === 'armed' && (
              <>
                <button className="chip active" onClick={() => void runArchive()}>
                  确认归档
                </button>
                <button className="chip" onClick={() => setStep('idle')}>
                  取消
                </button>
              </>
            )}
            {step === 'busy' && (
              <button className="chip" disabled>
                归档中…
              </button>
            )}
            {archiveError && <span className="archive-error">归档失败：{archiveError}</span>}
          </div>
        </>
      )}
    </div>
  )
}

interface Props {
  agents: AgentRecord[]
  parseFailed: boolean
  /** §41：旧版存储未迁移的说明（缺省 null） */
  legacyUnmigrated?: LegacyUnmigrated | null
  /** §41：agent.json 已损坏的 agent（缺省空） */
  corruptAgents?: CorruptAgent[]
  /** §41：「确认并归档」（App → store.archiveLegacyAgents），返回移走的文件名；失败抛出 */
  onArchiveLegacy?: () => Promise<string[]>
  selectedAgentId: string | null
  nodes: OmtNode[]
  /** U9：显式绑定表 + 降级标志——悬空绑定计数与清理按钮的数据源 */
  bindings?: Record<string, string>
  bindingsDegraded?: boolean
  /** F-TERM-151：可选 homeId 指明 run 所属的工作区（缺省 = 当前 home，
   * RunsPanel 不受影响）——run 编号每个 home 各自计数，跨工作区子 agent
   * 的统计必须发往它自己的 home。 */
  fetchRun: (runId: string, homeId?: string) => Promise<RunDetail>
  eventsOf: (execId: string) => TranscriptEvent[]
  homeId: string
  /** F-PI-3：历史尾部回载（窗口空且非 live 时从 raw.log 拉取） */
  loadHistoryTail: (execId: string, homeId: string) => void
  /** P-10：选中仍在运行、但本会话无事件的 agent 时接回实时流（桌面重启后） */
  attachTranscript?: (execId: string, homeId: string) => void
  /** P-10：停止全部运行中 exec（替代桌面退出即终止）。返回 F-EXEC-12 的
   * `{ signaled, failed }`（部分失败供提示「M 个停止失败」）；失败为 null。 */
  onStopAll?: () => Promise<StopAllOutcome | null>
  onSelectAgent: (id: string) => void
  onStopAgent: (execId: string) => void
  /** U10：空闲 agent 一键续跑（App → store.resumeAgent） */
  onResumeAgent: (agent: AgentRecord) => Promise<void>
  /** F-DEL / F-EXEC-14(4)：删除 agent（确认弹窗在面板内；终态守卫在服务端）。
   * `force=true` = 常规删除被「待对账租约」守卫拒绝后的「放弃租约并删除」
   * （第二步确认提供该入口；force 只绕过租约守卫，其余守卫仍在服务端）。 */
  onDeleteAgent: (agent: AgentRecord, force?: boolean) => Promise<void>
  onKillOrphan: (agentId: string, execId: string) => void
  onOpenHarnessSettings: () => void
  /** U9：一键清理悬空绑定（bindings_gc，成功后 App/store 侧重拉绑定表） */
  onGcBindings?: () => void
  /** U8/R10/R12：KTD19——能否打开终端以后端 workspace_session_counts 的
   * terminalCapable 为准（全局 home 等无项目目录的工作区为 false） */
  terminalCapable?: boolean
  /** U8：终端会话状态（R28：列表行/面板一致显示） */
  terminalSessions?: Record<string, TerminalSessionState>
  /** U8/R10：打开终端（选择 harness 后调用；Agents 面板与空状态共用） */
  onOpenTerminal?: (harness: string, cols: number, rows: number) => Promise<ExecStartOutcome | null>
  /** U8：TerminalPane 的 R28 状态回报 */
  onTerminalConn?: (execId: string, conn: TerminalConn, exit?: { code: number | null; killReason: string | null }) => void
  /** U10/R13：「恢复会话」（terminal_resume：停旧 exec、同 agent 追加） */
  onResumeTerminalSession?: (execId: string) => Promise<boolean>
  /** U12/KTD8：跨 home 子 agent（其他 home 里 parent 指向本 home） */
  crossHomeChildren?: CrossHomeChild[]
  /** U12/R29：图标栏里的 homeId 集合——跨 home 子行的「工作区不在列表中」标注 */
  knownHomeIds?: string[]
  /** F-TERM-150：图标栏工作区（homeId → 名字）——跨工作区行的名字与标注 */
  knownWorkspaces?: Array<{ homeId: string; name: string }>
  /** U13/R22：接管已停止的子 agent（store.openTakeover） */
  onTakeoverAgent?: (agent: AgentRecord) => Promise<boolean>
  /** U13/R23：裁决对话框更新节点状态（store.updateNode） */
  onUpdateNodeStatus?: (nodeId: string, status: string, revision?: number) => Promise<string | null>
  /** U13/KTD18：裁决完成 / 自动清除后重拉 agents */
  onRefreshAgents?: () => void
  /** §89 F-TERM-107：当前 home 的节点树是否已加载（裁决对话框的守卫） */
  nodesLoaded?: boolean
  /** F-TERM-140：exec_stop 在途的 execId（行内「停止中…」反馈） */
  stoppingExecs?: string[]
}

export function AgentsPanel({
  agents,
  parseFailed,
  legacyUnmigrated = null,
  corruptAgents = EMPTY_CORRUPT,
  onArchiveLegacy,
  selectedAgentId,
  nodes,
  bindings = {},
  bindingsDegraded = false,
  fetchRun,
  eventsOf,
  homeId,
  loadHistoryTail,
  attachTranscript,
  onStopAll,
  onSelectAgent,
  onStopAgent,
  onResumeAgent,
  onDeleteAgent,
  onKillOrphan,
  onOpenHarnessSettings,
  onGcBindings,
  terminalCapable = true,
  terminalSessions = {},
  onOpenTerminal,
  onTerminalConn,
  onResumeTerminalSession,
  crossHomeChildren = EMPTY_CROSS_CHILDREN,
  knownHomeIds = [],
  knownWorkspaces = EMPTY_KNOWN_WS,
  onTakeoverAgent,
  onUpdateNodeStatus,
  onRefreshAgents,
  nodesLoaded = false,
  stoppingExecs = EMPTY_STOPPING,
}: Props) {
  const [stats, setStats] = useState<Record<string, RunStat>>({})
  /** §41：归档成功提示（横幅随降级解除消失，提示由面板持有，手动关闭） */
  const [archiveNotice, setArchiveNotice] = useState<string | null>(null)
  /** U10：一键续跑失败的就地报错（成功无需提示——事件流自己会出现） */
  const [resumeError, setResumeError] = useState<string | null>(null)
  /** F-TERM-152：停止主 agent 的询问框失败时的明细（不得静默吞掉） */
  const [stopError, setStopError] = useState<string | null>(null)
  /** U14：信任门弹窗动作报错 */
  const [gateError, setGateError] = useState<string | null>(null)
  /** F-DEL：待确认删除的 agent（弹窗）；删除中/失败就地呈现 */
  const [deleteTarget, setDeleteTarget] = useState<AgentRecord | null>(null)
  const [deleting, setDeleting] = useState(false)
  const [deleteError, setDeleteError] = useState<string | null>(null)
  /** F-EXEC-14(4)：删除弹窗处于第二步（常规删除被待对账租约守卫拒绝后的
   * 「放弃租约并删除」确认）。
   * §45 P3-1：第二步是**不可逆**的两行警告——不做 3s 自动复位（旧实现
   * CONFIRM_RESET_MS 无操作还原第一步，既不适合不可逆操作，屏幕阅读器也
   * 不播报内容切换，违反 WCAG 2.2.1）；改为出现即聚焦确认按钮 +
   * aria-describedby 关联后果说明。CONFIRM_RESET_MS 仍用于停止全部/单个
   * 终止的 arming（agentUi 内部），那是可逆的防误点。 */
  const [forceArming, setForceArming] = useState(false)
  const forceConfirmRef = useRef<HTMLButtonElement | null>(null)
  // 进入第二步即聚焦确认按钮。`deleting` 也入 deps：进入第二步的首帧按钮
  // 可能仍是 disabled（deleting 在稍后的微任务里才复位——disabled 元素的
  // focus() 是 no-op），复位后补聚焦。
  useEffect(() => {
    if (forceArming && !deleting) forceConfirmRef.current?.focus()
  }, [forceArming, deleting])
  /** review F14（P-10）/ §39：停止全部的进行中状态与结果。
   * - 成功 / 无事可做：写入常驻挂载的 `role="status" aria-live="polite"` 区域，
   *   只换文字（重新挂载的 live region 不会被读屏软件播报），5 秒后清空；
   *   计时器按 seq 重置——同一文案连续出现时不会沿用上一次的计时器提前消失。
   * - 含失败（调用失败 / 全部失败 / 部分失败）：进需手动关闭的 alert，不随 5 秒消失。 */
  const [stoppingAll, setStoppingAll] = useState(false)
  const [stopAllNotice, setStopAllNotice] = useState<{ text: string; seq: number } | null>(null)
  // ── U8/R10：打开终端（harness 选择菜单）──────────────────────────────
  const [harnesses, setHarnesses] = useState<HarnessEntry[]>([])
  const [terminalMenuOpen, setTerminalMenuOpen] = useState(false)
  const [openingTerminal, setOpeningTerminal] = useState(false)
  const [terminalError, setTerminalError] = useState<string | null>(null)
  useEffect(() => {
    void harnessList().then(setHarnesses).catch(() => {/* 设置页可重试 */})
  }, [])
  const enabledHarnesses = harnesses.filter(h => h.enabled)
  const openTerminalWith = async (harness: string) => {
    if (!onOpenTerminal) return
    const entry = harnesses.find(h => h.id === harness)
    if (!entry?.enabled || entry.state !== 'ready' || entry.masterUnsupported) {
      setTerminalError(entry?.masterUnsupported ?? 'Harness 尚未启用或未就绪')
      return
    }
    setTerminalMenuOpen(false)
    setTerminalError(null)
    setOpeningTerminal(true)
    try {
      const outcome = await onOpenTerminal(harness, 80, 24)
      if (!outcome) setTerminalError('打开终端失败——请重试或查看错误提示')
    } catch (err) {
      setTerminalError(String(err))
    } finally {
      setOpeningTerminal(false)
    }
  }
  const terminalMenu = onOpenTerminal && terminalCapable ? (
    <div className="terminal-open">
      <button
        className="chip active"
        disabled={openingTerminal}
        aria-expanded={terminalMenuOpen}
        onClick={() => setTerminalMenuOpen(open => !open)}
      >
        {openingTerminal ? '打开中…' : '打开终端 ▾'}
      </button>
      {terminalMenuOpen && (
        <div className="terminal-open-menu" role="menu">
          {enabledHarnesses.length === 0 ? (
            <p className="empty-hint">先在 设置 → Harnesses 启用一个 harness</p>
          ) : (
            enabledHarnesses.map(h => {
              const ready = h.state === 'ready'
              // U14A C1：masterUnsupported 的 harness 不能开主 agent 终端
              //（后端 launch::start 的 Interactive 分支另有硬闸）
              const unsupported = h.masterUnsupported ?? null
              return (
                <button
                  key={h.id}
                  className="chip"
                  role="menuitem"
                  disabled={!ready || openingTerminal || unsupported !== null}
                  title={
                    unsupported !== null
                      ? unsupported
                      : ready
                        ? `以 ${h.label} 打开主 agent 终端`
                        : '未检测到——到 设置 → Harnesses 配置'
                  }
                  onClick={() => void openTerminalWith(h.id)}
                >
                  {h.label}
                  {!ready && <span className="muted">（未检测到）</span>}
                  {unsupported !== null && <span className="muted">（主 agent 暂不支持）</span>}
                </button>
              )
            })
          )}
        </div>
      )}
      {terminalError && <p className="error-banner">{terminalError}</p>}
    </div>
  ) : null
  // F-TERM-60：只在**明确** terminalCapable=false（全局 home 等）时提示；
  // undefined（首屏未知）不下结论
  const terminalHint = onOpenTerminal && terminalCapable === false ? (
    <p className="empty-hint">该工作区没有项目目录，不能打开终端</p>
  ) : null
  const [stopAllAlert, setStopAllAlert] = useState<string | null>(null)
  const noticeSeqRef = useRef(0)
  const showStopAllNotice = (text: string) => {
    noticeSeqRef.current += 1
    setStopAllNotice({ text, seq: noticeSeqRef.current })
  }
  const noticeSeq = stopAllNotice?.seq
  useEffect(() => {
    if (noticeSeq === undefined) return
    const timer = setTimeout(() => setStopAllNotice(null), 5000)
    return () => clearTimeout(timer)
  }, [noticeSeq])
  // §49 notices-leak-across-homes：停止失败警告 / 停止结果 / 归档结果都是
  // home 作用域的持久提示——切到别的 home 即清空（此前 A home 的失败警告
  // 在 B home 仍显示）。退出确认的并发计数（Rust 侧宽松计数）不在此列。
  useEffect(() => {
    setStopAllAlert(null)
    setStopAllNotice(null)
    setArchiveNotice(null)
  }, [homeId])
  // §51 in-flight-stop-all-archive：homeId 的「最新值」镜像——在途的停止全部
  // / 归档结果回来时比对发起时的 home，切了 home 就整个丢弃（此前 A home
  // 的结果会落到切换后的 B home 面板上）。渲染期赋值保证异步回调拿到的
  // 永远是当前 home。
  const homeIdRef = useRef(homeId)
  homeIdRef.current = homeId
  // 本地 run 也可能来自外部执行者。跨工作区只允许当前索引中指向本 home
  // 的子 agent 的最新 run；显示、轮询及迟到的响应共用这一范围。
  const scanInputs = useMemo(() => {
    const sigs = new Map<string, string>()
    const note = (owner: string, agent: AgentRecord) => {
      const exec = latestExecOf(agent)
      if (!exec?.runId) return
      const key = statKey(owner, exec.runId)
      sigs.set(key, `${sigs.get(key) ?? ''}|${exec.execId}:${agent.status}`)
    }
    for (const agent of agents) note(homeId, agent)
    for (const entry of crossHomeChildren) {
      if (entry.agent.parent?.homeId === homeId) note(entry.homeId, entry.agent)
    }
    const includesRun = (key: string) => key.startsWith(`${homeId}/`) || sigs.has(key)
    return { homeId, sigs, includesRun, fetchRun }
  }, [agents, crossHomeChildren, fetchRun, homeId])
  const scanInputsRef = useRef<typeof scanInputs | null>(null)
  // U14：全面板待裁决项（底部弹窗）——跨所有已拉取的 run 聚合。普通计算
  //（不得用 useMemo——须位于提前 return 之前且避免 hooks 位点抖动；stats 规模小）
  // F-TERM-151：键带 homeId 后每项保留所属 home——裁决必须发往那个 home。
  const awaitingItems: Array<{ homeId: string; runId: string; nodeId: string; title?: string }> = []
  for (const [key, stat] of Object.entries(stats)) {
    if (!scanInputs.includesRun(key)) continue
    for (const item of stat.items) {
      if (item.state === 'awaiting_confirmation') {
        const { homeId: homeOfRun, runId } = splitStatKey(key)
        awaitingItems.push({ homeId: homeOfRun, runId, nodeId: item.nodeId, title: item.title })
      }
    }
  }

  /** U14 信任门裁决（底部弹窗）：确认 = admin report done */
  const confirmGateItem = async (homeOfRun: string, runId: string, nodeId: string) => {
    setGateError(null)
    try {
      await omtCall('run/report', {
        homeId: homeOfRun, runId, nodeId, outcome: 'done', note: '人工确认（信任门弹窗）',
      })
      await pull(homeOfRun, runId, true)
    } catch (err) {
      setGateError(String(err))
    }
  }

  /** U14 信任门裁决（底部弹窗）：打回 = ticket 重开（daemon 联动 interrupted） */
  const rejectGateItem = async (homeOfRun: string, runId: string, nodeId: string) => {
    setGateError(null)
    try {
      await omtCall('node/update', { homeId: homeOfRun, nodeId, changes: { status: 'open' } })
      await pull(homeOfRun, runId, true)
    } catch (err) {
      setGateError(String(err))
    }
  }

  // U14：信任门裁决弹窗（空列表/外部执行者场景也要可见——两分支共享元素）
  const gatePopup = awaitingItems.length > 0 && (
    <div className="trust-gate-popup" role="alertdialog" aria-label="待人工确认的完成">
      <p className="trust-gate-popup-title">
        ⚠ {awaitingItems.length} 项完成待人工确认（agent 绕过了 run 纪律的上报）
      </p>
      {gateError && <p className="error-banner">{gateError}</p>}
      {awaitingItems.map(item => (
        <div className="trust-gate-popup-row" key={`${item.homeId}:${item.runId}:${item.nodeId}`}>
          {item.homeId !== homeId && (
            <span className="chip" title={item.homeId}>
              {knownWorkspaces.find(w => w.homeId === item.homeId)?.name ?? item.homeId}
            </span>
          )}
          <span className="mono">{item.nodeId}</span>
          <span className="trust-gate-popup-title-text">{item.title ?? ''}</span>
          <button
            className="chip active"
            title="认可完成：item → done，ticket 保持 done"
            onClick={() => void confirmGateItem(item.homeId, item.runId, item.nodeId)}
          >
            确认
          </button>
          <button
            className="chip"
            title="打回：ticket 重开 → item 转 interrupted，可重新派发"
            onClick={() => void rejectGateItem(item.homeId, item.runId, item.nodeId)}
          >
            打回
          </button>
        </div>
      ))}
    </div>
  )
  const statsRef = useRef<Record<string, RunStat>>({})
  // F-TERM-147：每个 run 上次拉取时的签名——该 run 下各 agent 最新 exec 的
  // `execId:status` 拼接。签名变化（worker 退出等）时重拉，runId 缓存不再
  // 把首拉的 pending 统计永远钉死在行上。
  const statSigsRef = useRef<Record<string, string>>({})
  // 当前节点标题一次建表（行渲染 O(1) 查询；免每行全树 DFS）
  const titleById = useMemo(() => nodeTitlesById(nodes), [nodes])

  // run item 统计：对列表内出现的 run 做 run/get 单拉。F-TERM-151：键 =
  // `${homeId}/${runId}`（run 编号每个 home 各自计数，跨工作区子 agent 用
  // 它自己的 homeId 拉）。F-TERM-147：按签名重拉。
  // F-TERM-161：拉取决策（scanOnce）与触发解耦——effect 只随 agents /
  // crossHomeChildren **引用**变化重跑，而 5s 静默轮询在数据不变时跳过
  // setState（§49 有意为之），引用不变 → effect 永不重跑：外部执行者的
  // 待确认项在首拉后出现、弹窗收口、失败的 run/get 重试都等不到「下一
  // 轮」。决策经 ref 读最新输入，由 effect 与条件定时器（5s，仅在「有
  // 无 agent 的 running run / 待重试的 run / 缓存里有待确认项」时工作）
  // 共同驱动。
  /** F-TERM-157/161：上一轮 run/list 发现的无 agent 的 running run 键 */
  const agentlessRunningRef = useRef<Set<string>>(new Set())
  /** F-TERM-158/161：存在拉取失败待重试的 run（scanOnce 开始清零，pull 的 catch 置位） */
  const retryPendingRef = useRef(false)
  /** F-TERM-165：失败退避——run 键 → { 连续失败次数, 下次可重试时刻(ms) }。
   * 长期失败（跨工作区 home 未打开等）不再每轮重发 run/get。 */
  const statBackoffRef = useRef<Record<string, { fails: number; retryAt: number }>>({})
  // 同一签名的轮询复用在途请求，慢响应也能落账。裁决后强制刷新，并挡住
  // 先前的迟到响应，避免把已处理的按钮放回来。
  const pendingPulls = useRef(new Map<string, { signature: string }>())
  const pull = useCallback(async (homeOfRun: string, runId: string, afterDecision = false) => {
    const key = statKey(homeOfRun, runId)
    const inputs = scanInputsRef.current
    if (!inputs?.includesRun(key)) return
    const token = { signature: statSigsRef.current[key] }
    const pending = pendingPulls.current.get(key)
    if (!afterDecision && pending && pending.signature === token.signature) return
    pendingPulls.current.set(key, token)
    const current = () => pendingPulls.current.get(key) === token && scanInputsRef.current?.includesRun(key)
    try {
      const detail = await inputs.fetchRun(runId, homeOfRun)
      if (!current()) return
      delete statBackoffRef.current[key]
      statsRef.current = { ...statsRef.current, [key]: statsOf(detail) }
      setStats(statsRef.current)
    } catch {
      if (!current()) return
      // F-TERM-158/165：保留旧统计，清除签名并按 5s→10s→20s… 退避重拉。
      const fails = (statBackoffRef.current[key]?.fails ?? 0) + 1
      const delay = Math.min(RUN_SCAN_INTERVAL_MS * 2 ** (fails - 1), RUN_RETRY_BACKOFF_CAP_MS)
      statBackoffRef.current[key] = { fails, retryAt: Date.now() + delay }
      delete statSigsRef.current[key]
      retryPendingRef.current = true
    } finally {
      if (pendingPulls.current.get(key) === token) pendingPulls.current.delete(key)
    }
  }, [])
  const scanOnce = useCallback(() => {
    const inputs = scanInputsRef.current
    if (!inputs) return
    const { sigs, homeId } = inputs
    retryPendingRef.current = false
    const throttled = (key: string) =>
      (statBackoffRef.current[key]?.retryAt ?? 0) > Date.now()
    for (const [key, sig] of sigs) {
      if (statsRef.current[key] && statSigsRef.current[key] === sig) continue
      if (throttled(key)) {
        // F-TERM-165：退避中——不写 sig、不发请求。F-TERM-171：scanOnce 开头
        // 清零了待重试，这里要保住，否则定时器停转、到期后没有下一轮
        retryPendingRef.current = true
        continue
      }
      const { homeId: homeOfRun, runId } = splitStatKey(key)
      statSigsRef.current[key] = sig
      void pull(homeOfRun, runId)
    }
    // F-TERM-166：缓存里仍带待确认项的 run 直接按键重拉——项可能在别处
    // 被解决（该工作区自己的面板、CLI 的 admin report），而 run/list 的
    // 收口分支只覆盖「本 home 的 run 已结束」：跨工作区 run、本 home 仍
    // running 的 run 都靠这里收口，弹窗不留滞、定时器不空转。项消失后
    // 条件不再命中，自然停止；退避键（F-TERM-165）让路。
    for (const [key, stat] of Object.entries(statsRef.current)) {
      if (!stat.items.some(i => i.state === 'awaiting_confirmation')) continue
      if (throttled(key)) continue
      const { homeId: homeOfRun, runId } = splitStatKey(key)
      void pull(homeOfRun, runId)
    }
    // U14 兜底扫描（F-U14-5）：信任门可由外部执行者（CLI/其他 MCP 客户端）
    // 触发，agents 列表无对应记录——对 home 的 run 扫一遍详情（失败静默）。
    // F-TERM-157：挂有 agent 的 running run 按上面的 agent 签名刷新；**无
    // agent 记录**的 running run 不进签名缓存——每轮扫描都重拉（外部
    // 执行者的待确认项可能在首拉之后才出现），扫描里看到它结束（不再是
    // running，或缓存里还挂着待确认项）时再拉一次让弹窗收口，
    // `list:<status>` 落定后不再重拉。
    void omtCall<{ runs?: Array<{ runId?: string; status: string }> }>('run/list', { homeId })
      .then(list => {
        if (scanInputsRef.current !== inputs) return
        // F-U14-6：daemon run/list 的键名是 `runId`（views.rs run_view 契约）——
        // 首版读 `run.id` 恒 undefined，测试 mock 同错自洽绿、真实数据静默失败
        const nextAgentless = new Set<string>()
        for (const run of list.runs ?? []) {
          const runId = run.runId
          if (!runId) continue
          const key = statKey(homeId, runId)
          if (run.status === 'running') {
            const agentSig = sigs.get(key)
            if (agentSig) {
              if (statsRef.current[key] && statSigsRef.current[key] === agentSig) continue
              statSigsRef.current[key] = agentSig
            } else {
              // F-TERM-157：无 agent 的 running run 每轮重拉（不设缓存门槛）
              statSigsRef.current[key] = 'list:running'
              nextAgentless.add(key)
            }
            if (!throttled(key)) void pull(homeId, runId)
          } else {
            const settled = statSigsRef.current[key] === `list:${run.status}`
            const hasAwaiting =
              statsRef.current[key]?.items.some(i => i.state === 'awaiting_confirmation') ?? false
            if (!settled && (statSigsRef.current[key] === 'list:running' || hasAwaiting)) {
              statSigsRef.current[key] = `list:${run.status}`
              if (!throttled(key)) void pull(homeId, runId)
            }
          }
        }
        // F-TERM-161：本轮重建「无 agent 的 running run」集合（run/list 失败
        // 时保留上一轮——下一轮再试）
        agentlessRunningRef.current = nextAgentless
      })
      .catch(() => {})
  }, [pull])
  useEffect(() => {
    scanInputsRef.current = scanInputs
    for (const key of pendingPulls.current.keys()) {
      if (!scanInputs.includesRun(key)) pendingPulls.current.delete(key)
    }
    const stale = Object.keys(statsRef.current).filter(key => !scanInputs.includesRun(key))
    if (stale.length > 0) {
      const next = { ...statsRef.current }
      for (const key of stale) {
        delete next[key]
        delete statSigsRef.current[key]
        delete statBackoffRef.current[key]
      }
      statsRef.current = next
      setStats(next)
    }
    scanOnce()
    return () => { scanInputsRef.current = null }
  }, [scanInputs, scanOnce])
  // F-TERM-161：条件定时器——只在还有需要跟进的 run 时工作（无 agent 的
  // running run：待确认项可能出现/收口；待重试的失败拉取；缓存里仍挂着
  // 待确认项的 run：结束后要收口）。全都收敛后停转，不空转 run/list。
  useEffect(() => {
    const timer = setInterval(() => {
      // F-TERM-165：与 agents 的 5s 轮询同款可见性判定——窗口隐藏时不扫
      //（孤儿 running run / 长期失败重试不得在后台每 5s 一次 run/list+get）
      if (document.visibilityState !== 'visible') return
      const hasAwaiting = Object.values(statsRef.current).some(stat =>
        stat.items.some(i => i.state === 'awaiting_confirmation'))
      if (
        agentlessRunningRef.current.size > 0
        || retryPendingRef.current
        || hasAwaiting
      ) {
        scanOnce()
      }
    }, RUN_SCAN_INTERVAL_MS)
    return () => clearInterval(timer)
  }, [scanOnce])

  // §41：降级横幅（空列表分支与列表分支共用）。条件包含 corruptAgents——单个
  // agent 损坏时 parseFailed 也为真，但横幅不依赖这一点
  const handleArchive = onArchiveLegacy
    ? async () => {
        // §51 in-flight-stop-all-archive：发起时捕获 home；结果回来时已切走就丢弃
        const homeAtStart = homeId
        const archived = await onArchiveLegacy()
        if (homeIdRef.current !== homeAtStart) return
        setArchiveNotice(`已归档 ${archived.length} 个文件到 .recovered/：${archived.join('、')}`)
      }
    : undefined
  const degradedBanner =
    parseFailed || legacyUnmigrated || corruptAgents.length > 0 ? (
      <DegradedBanner
        legacy={legacyUnmigrated}
        corruptAgents={corruptAgents}
        onArchive={handleArchive}
      />
    ) : null
  // §49 archive-notice-live：归档成功文案此前与内容一起挂载（读屏不播报，
  // B7 给停止结果修过的同一反模式）——改为常驻 status 区域只改文字。停止
  // 结果与归档结果共用该区域（空串时被 .agents-notice:empty 隐藏）；
  // 「知道了」按钮在区域外（按钮挂载不进 live region）。
  const noticeText = [stopAllNotice?.text, archiveNotice]
    .filter((text): text is string => text !== null && text !== undefined)
    .join('；')
  const noticeRegion = (
    <>
      <p className="agents-notice" role="status" aria-live="polite">
        {noticeText}
      </p>
      {archiveNotice !== null && (
        <button className="chip" onClick={() => setArchiveNotice(null)}>
          知道了
        </button>
      )}
    </>
  )

  // U9：悬空绑定（agentId 不在当前 agents 列表）。降级期间冻结悬空判定
  //（bindingsDegraded / parseFailed——降级空表会把全部绑定误判失效）。
  const dangling = bindingsDegraded || parseFailed ? [] : danglingBindingsOf(bindings, agents)
  const gcBar =
    onGcBindings && dangling.length > 0 ? (
      <div className="gc-bar">
        <span className="empty-hint">{dangling.length} 条绑定指向不存在的 Agent</span>
        <button className="chip" onClick={onGcBindings}>
          清理失效绑定 ({dangling.length})
        </button>
      </div>
    ) : null

  // F-PI-3：选中非 live 的 exec 且本会话无事件 → 从 raw.log 尾部回载一次
  //（跨重启的历史 agent；live exec 的事件由 Channel 实时推送，不走此路）。
  // P-10：live 且本会话无事件 = 重启后的存活 exec → 接回实时流（exec_attach）。
  const selected = agents.find(a => a.id === selectedAgentId) ?? null
  const selectedExec = selected ? latestExecOf(selected) : null
  const selectedWorkerUnsupported = selected
    ? harnesses.find(h => h.id === selected.harness)?.workerUnsupported
    : null
  // §89 F-TERM-106/115：已结束的接管会话切回 transcript（F3）；master
  // 终端保留最后一屏（R28）
  const selectedTakeoverEnded =
    selected !== null
    && selectedExec !== null
    && selectedExec.mode === 'interactive'
    && selectedExec.role === 'takeover'
    && selected.status !== 'running'
    && selected.status !== 'starting'
  // F-TERM-155：详情面板的 exec 切换——接管结束后 latest 是接管 exec（只有
  // argv + exit 两行），原 worker 的 transcript 不可见。默认回落到最近一次
  // 非 latest 的 exec（worker 的执行记录），顶部 chips 可切到接管会话；
  // 换选 agent 时重置回默认。
  const [pinnedExecId, setPinnedExecId] = useState<string | null>(null)
  useEffect(() => { setPinnedExecId(null) }, [selectedAgentId])
  const viewedExec = (() => {
    if (!selected || !selectedExec) return null
    const pinned = selected.execs.find(e => e.execId === pinnedExecId)
    if (pinned) return pinned
    if (selectedTakeoverEnded && selected.execs.length > 1) {
      return [...selected.execs].reverse().find(e => e.execId !== selectedExec.execId) ?? selectedExec
    }
    return selectedExec
  })()
  // 选中态在 effect 内自算——hooks 须位于提前 return 之前。
  // F-TERM-176：回载/接回按**实际显示的** exec（viewedExec）触发——接管
  // 结束后默认显示 worker 的执行记录，历史回载跟着它走；live 接回仍只对
  // 最新 exec（viewed 回落到旧 exec 时不 attach）。
  useEffect(() => {
    const selectedAgent = selected
    const exec = viewedExec
    if (!selectedAgent || !exec) return
    const latest = selectedAgent ? latestExecOf(selectedAgent) : null
    const live =
      selectedAgent.attachment === 'live' &&
      (selectedAgent.status === 'running' || selectedAgent.status === 'starting') &&
      latest !== null && exec.execId === latest.execId
    if (live) {
      // P-10：本会话没有事件 = 重启后的存活 exec，接回实时流
      if (eventsOf(exec.execId).length === 0) attachTranscript?.(exec.execId, homeId)
      return
    }
    if (eventsOf(exec.execId).length > 0) return
    loadHistoryTail(exec.execId, homeId)
    // 每个 execId 只需触发一次；eventsOf 为尾窗快照读
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedAgentId, agents, homeId, viewedExec?.execId])

  // U12/KTD8：父子嵌套。本 home 的子 agent（parent 指向本 home 的存活父）
  // 与跨 home 子 agent 都挂在父行下（递归——孙辈也能显示，§89 F-TERM-112）。
  // 父级已删除：本 home 子 agent 留在正常分组渲染、带「父级已删除」标注
  //（只画一次）；跨 home 子 agent 单独一块（它们的记录不属本 home 存储）。
  const agentIds = useMemo(() => new Set(agents.map(a => a.id)), [agents])
  const nested = useMemo(() => {
    const childRowsByParent = new Map<string, Array<{ agent: AgentRecord; homeId: string | null }>>()
    const orphanedForeign: Array<{ agent: AgentRecord; homeId: string | null }> = []
    const orphanedLocalIds = new Set<string>()
    const attach = (parentId: string, row: { agent: AgentRecord; homeId: string | null }) => {
      const list = childRowsByParent.get(parentId) ?? []
      list.push(row)
      childRowsByParent.set(parentId, list)
    }
    for (const agent of agents) {
      const parent = agent.parent
      // 只认 parent 指向本 home 的记录（本 home 列表才能提供父行）
      if (!parent || parent.homeId !== homeId) continue
      if (agentIds.has(parent.agentId)) attach(parent.agentId, { agent, homeId: null })
      else orphanedLocalIds.add(agent.id)
    }
    for (const entry of crossHomeChildren) {
      const parent = entry.agent.parent
      if (parent && agentIds.has(parent.agentId)) attach(parent.agentId, { agent: entry.agent, homeId: entry.homeId })
      else orphanedForeign.push({ agent: entry.agent, homeId: entry.homeId })
    }
    // 本 home 里「是别人的子 agent」的集合——顶层分组要排除它们
    const childIds = new Set<string>()
    for (const rows of childRowsByParent.values()) {
      for (const row of rows) if (row.homeId === null) childIds.add(row.agent.id)
    }
    return { childRowsByParent, orphanedForeign, orphanedLocalIds, childIds }
  }, [agents, agentIds, crossHomeChildren, homeId])
  /** R30：停止主 agent 时先问是否一并停止运行中的子 agent。 */
  const stopAgentWithChildren = async (agent: AgentRecord, execId: string) => {
    const runningKids = (nested.childRowsByParent.get(agent.id) ?? []).filter(
      c => c.agent.status === 'running' || c.agent.status === 'starting',
    )
    if (runningKids.length === 0) {
      onStopAgent(execId)
      return
    }
    setStopError(null)
    let yes: boolean
    try {
      yes = await ask(
        `该主 agent 有 ${runningKids.length} 个运行中的子 agent。是否一并停止？`,
        { title: '停止主 agent', kind: 'warning' },
      )
    } catch (err) {
      // F-TERM-152：询问框打不开（如缺 dialog 权限）时不猜用户意图——
      // 主 agent 与子 agent 都不停，明细上屏
      setStopError(`无法询问是否一并停止子 agent，未执行停止：${String(err)}`)
      return
    }
    onStopAgent(execId)
    if (yes) {
      for (const kid of runningKids) {
        const kidExec = latestExecOf(kid.agent)
        if (kidExec) onStopAgent(kidExec.execId)
      }
    }
  }
  const groups = groupAgents(agents)

  // review F7（P-10）：确认框里显示的已认领项总数（拉不到 run 详情的 agent 不计入）
  const activeClaimed = groups.active.reduce<number | null>((sum, a) => {
    const exec = latestExecOf(a)
    const stat = exec?.runId ? stats[statKey(homeId, exec.runId)] : undefined
    if (!exec || !stat) return sum
    return (sum ?? 0) + claimedCountForExec(stat.items, exec.execId)
  }, null)
  /** §43 P3：停止失败明细的截断呈现——最多列前 2 条，余者以「等 N 个」带过
   * （Rust 失败串形如 `agent <agentId>: <err>`，agent id 是用户定位线索）。 */
  const describeStopAllFailures = (failed: string[]): string =>
    failed.length <= 2 ? failed.join('；') : `${failed[0]}；${failed[1]}；等 ${failed.length} 个`
  const handleStopAll = async () => {
    if (!onStopAll) return
    // §51 in-flight-stop-all-archive：发起时捕获 home；结果回来时已切走就丢弃
    const homeAtStart = homeId
    setStoppingAll(true)
    try {
      const outcome = await onStopAll()
      if (homeIdRef.current !== homeAtStart) return
      const orphanNote =
        groups.orphan.length > 0 ? `；${groups.orphan.length} 个不受控 agent 需单独强制终止` : ''
      // review R2-7 / F-EXEC-12 / §43 P3：全失败、无事可做、成功、部分失败分开
      // 提示，失败带明细；outcome 携带 signaled=0 && failed>0 时也按失败处理。
      // §39：含失败的结果进需手动关闭的 alert，其余进 5 秒的 status 区域。
      if (outcome === null) {
        setStopAllAlert('停止失败，请重试')
      } else if (outcome.failed.length > 0) {
        setStopAllAlert(
          outcome.signaled === 0
            ? `停止失败：${describeStopAllFailures(outcome.failed)}`
            : `已向 ${outcome.signaled} 个 agent 发出停止信号，${outcome.failed.length} 个停止失败：${describeStopAllFailures(outcome.failed)}${orphanNote}`,
        )
      } else {
        showStopAllNotice(
          outcome.signaled === 0
            ? '当前没有运行中的 agent'
            : `已向 ${outcome.signaled} 个 agent 发出停止信号${orphanNote}`,
        )
      }
    } finally {
      setStoppingAll(false)
    }
  }
  //（selected / viewedExec 声明已上移到 transcript 回载 effect 之前——
  // F-TERM-176：回载按实际显示的 exec 触发，须先于 effect 声明）
  const viewingLatest = viewedExec?.execId === selectedExec?.execId
  const selectedStat = viewingLatest && selectedExec?.runId ? stats[statKey(homeId, selectedExec.runId)] : undefined
  const selectedClaimed =
    selectedExec && selectedStat ? claimedCountForExec(selectedStat.items, selectedExec.execId) : null
  // U14：选中 agent 的 run 中待信任门裁决的 item 数（流尾提示条）
  const selectedAwaiting = selectedStat
    ? selectedStat.items.filter(i => i.state === 'awaiting_confirmation').length
    : 0
  if (agents.length === 0) {
    return (
      <div className="agents-empty">
        {degradedBanner}
        {noticeRegion}
        <p className="empty-hint">尚无 Agent——在 ticket 详情点『运行』派发，或打开一个终端主 agent</p>
        {terminalMenu}
        {terminalHint}
        {gatePopup}
        {gcBar}
        <button className="chip" onClick={onOpenHarnessSettings}>
          配置 Harness
        </button>
      </div>
    )
  }


  /** U13/R22：「进入会话」的可用性——运行中不可用（AE4）、孤儿指路强制终止、
   * 无会话引用或待裁决时置灰并说明原因；已在交互会话中（主 agent 终端或
   * 接管中）不显示该入口（接管中显示专门标注）。 */
  const takeoverEntry = (
    agent: AgentRecord,
  ): { active: boolean; reason: string | null } => {
    if (agent.status === 'running' || agent.status === 'starting') {
      return { active: false, reason: '子 agent 正在运行——结束或停止后才能进入会话' }
    }
    if (agent.attachment === 'orphan') {
      return { active: false, reason: '不受控（执行进程已丢失）——只能强制终止' }
    }
    if (!agent.lastSessionId) {
      return { active: false, reason: '没有可续接的 harness 会话（未记录会话 ID）' }
    }
    if (agent.execs.some(e => e.pendingStatusDecision)) {
      return { active: false, reason: '上一次接管还在等待 ticket 状态裁决' }
    }
    const unsupported = takeoverUnsupportedReason(harnesses.find(h => h.id === agent.harness))
    if (unsupported) {
      return { active: false, reason: unsupported }
    }
    return { active: true, reason: null }
  }

  const renderRow = (
    agent: AgentRecord,
    opts: { nestedFrom?: string | null; foreignHome?: string | null; parentDeleted?: boolean } = {},
  ) => {
    const { nestedFrom = null, foreignHome = null, parentDeleted = false } = opts
    // F-TERM-150：跨工作区行的目标工作区名（图标栏有该 home 时可得；不在
    // 列表 → null，标注退短句不挤行名）
    const foreignName =
      foreignHome !== null
        ? knownWorkspaces.find(w => w.homeId === foreignHome)?.name ?? null
        : null
    const exec = latestExecOf(agent)
    // F-TERM-151：跨工作区行的统计键用子 agent 自己的 homeId（run 编号各
    // home 独立计数，本地同号 run 的统计不能串过来）
    const statHome = foreignHome ?? homeId
    const stat = exec?.runId ? stats[statKey(statHome, exec.runId)] : undefined
    const claimed = exec && stat ? claimedCountForExec(stat.items, exec.execId) : null
    // F-TERM-170/175：行内统计只计**该 agent 自己认领**的项——run 级统计
    // 会把复用该 run 的后来者完成的工作记到先失败的 agent 头上（Agent 22
    // 什么都没做，Agent 23 完成后它从「完成 0」变成「完成 1」）。口径 =
    // 该 agent 在这个 run 上**全部 exec**（含续跑）认领的项：只看最新
    // exec 会丢掉前几次续跑完成的项（F-TERM-175）。别的 agent 的项不计入。
    const myItems =
      exec && stat
        ? stat.items.filter(i => {
          if (typeof i.executorActor !== 'string') return false
          return agent.execs.some(
            e => e.runId === exec.runId && i.executorActor!.endsWith(`/exec:${e.execId}`),
          )
        })
        : []
    const myDone = myItems.filter(i => i.state === 'done').length
    const myFailed = myItems.filter(i => i.state === 'failed').length
    // F-TERM-151：跨工作区行不用本地 nodes 的 titleById——工单编号也各自
    // 计数，同号工单会串标题；改用该 run 自己的 items 标题，取不到不显示
    const nodeTitle = exec?.nodeId
      ? (foreignHome !== null
        ? stat?.items.find(i => i.nodeId === exec.nodeId)?.title ?? null
        : titleById.get(exec.nodeId) ?? null)
      : null
    const stoppable =
      agent.attachment === 'live' && (agent.status === 'running' || agent.status === 'starting')
    const selectedClass = agent.id === selectedAgentId ? ' selected' : ''
    const selectable = foreignHome === null
    return (
      <div
        key={`${foreignHome ?? ''}/${agent.id}`}
        className={`agent-row${selectedClass}${nestedFrom !== null ? ' child-row' : ''}${foreignHome !== null ? ' foreign-row' : ''}`}
        role={selectable ? 'button' : undefined}
        tabIndex={selectable ? 0 : undefined}
        title={foreignHome !== null ? `子 agent 位于其他工作区（${foreignHome}）——在它所属的工作区查看 transcript` : undefined}
        onClick={selectable ? () => onSelectAgent(agent.id) : undefined}
        onKeyDown={selectable ? event => {
          if (event.key === 'Enter') onSelectAgent(agent.id)
        } : undefined}
      >
        <div className="agent-row-main">
          <span className="agent-name">{agentDisplayName(agent)}</span>
          {/* F-TERM-150：跨工作区行带工作区名——与本地同名 agent（编号按
              home 各自计数）区分得开 */}
          {foreignName !== null && <span className="agent-ws-name">@{foreignName}</span>}
          {/* U13/R22：接管中——只在接管 exec 存活期间标注（§89 F-TERM-115：
              已结束的接管不再挂「接管中」，入口也随之回来） */}
          {exec?.mode === 'interactive' && exec?.role === 'takeover'
            && (agent.status === 'running' || agent.status === 'starting') && (
            <span className="chip child-scope-chip">接管中</span>
          )}
          <span className={`chip agent-status st-${agent.status}`}>{agent.status}</span>
          {/* F-TERM-143(1)：结束态的「正常退出」与 killed 并列读起来矛盾，且不
              比状态本身多说什么——只保留有信息量的连接状态。
              F-TERM-143(2)：未 attach 的后台会话不是「重连中」——F-TERM-26
              的设计里只有选中时面板才 attach，后台行停在 reconnecting 读
              起来像连接出了问题；如实标「后台运行」。F-TERM-174：只对**未
              选中**的行生效——TerminalPane 真实断线/手动重连也写
              reconnecting，选中行必须与面板一致显示「重连中」（R28）。
              判定 = 活跃交互 exec 且未选中且会话条目缺位或停在
              reconnecting（登记态）。 */}
          {exec?.mode === 'interactive' && derivedTerminalConn(agent, terminalSessions).conn !== 'exited' && (
            <span className={`chip terminal-status ts-${derivedTerminalConn(agent, terminalSessions).conn}`}>
              {derivedTerminalConn(agent, terminalSessions).conn === 'reconnecting'
                && agent.id !== selectedAgentId
                && (terminalSessions[exec.execId] === undefined
                  || terminalSessions[exec.execId].conn === 'reconnecting')
                ? '后台运行'
                : TERMINAL_CONN_LABEL[derivedTerminalConn(agent, terminalSessions).conn]}
            </span>
          )}
          {agent.attachment === 'orphan' && (
            <span
              className="orphan-badge"
              title="执行进程已丢失，harness 进程仍在运行：不会再有新输出，只能强制终止"
            >
              不受控·只读
            </span>
          )}
          <span className="row-spacer" />
          {stoppable && exec && (
            <ConfirmStopButton
              claimed={claimed}
              busy={stoppingExecs.includes(exec.execId)}
              onConfirm={() => void stopAgentWithChildren(agent, exec.execId)}
            />
          )}
          {/* U13/R22：进入会话——已停止的子 agent 就地接管（跨 home 行属于
              它自己的工作区，不给入口）。agent 还在活跃交互会话（master 终端
              或接管运行中）时它已在终端里、不给入口；接管结束后入口回来
              （§89 F-TERM-115）。运行中 AE4 置灰、孤儿置灰指路强制终止——
              都渲染入口并给原因 */}
          {/* §89 F-TERM-120(5)：主 agent 终端不是接管对象（服务端拒绝）——
              入口也不给，它用 TerminalPane 的「恢复会话」 */}
          {foreignHome === null && onTakeoverAgent
            && !agent.execs.some(e => e.role === 'master')
            && !(exec?.mode === 'interactive'
              && (agent.status === 'running' || agent.status === 'starting')) && (
            <button
              className="chip agent-takeover-btn"
              disabled={takeoverEntry(agent).active === false}
              title={
                takeoverEntry(agent).active
                  ? '以交互终端续接该子 agent 的会话'
                  : (takeoverEntry(agent).reason ?? '')
              }
              onClick={event => {
                event.stopPropagation()
                if (takeoverEntry(agent).active) void onTakeoverAgent(agent)
              }}
            >
              进入会话
            </button>
          )}
          {/* F-DEL：右上角小删除 icon（运行中/不受控隐藏——先处理存活态；
              跨 home 子 agent 的删除属于它自己的工作区，这里不给入口） */}
          {!stoppable && agent.attachment !== 'orphan' && foreignHome === null && (
            <button
              className="agent-delete-icon"
              title="删除该 agent"
              aria-label={`删除 ${agentDisplayName(agent)}`}
              onClick={event => {
                event.stopPropagation()
                setDeleteError(null)
                setForceArming(false)
                setDeleteTarget(agent)
              }}
            >
              <DeleteIcon />
            </button>
          )}
          {agent.attachment === 'orphan' && exec && (
            <button
              className="chip agent-kill-btn"
              onClick={event => {
                event.stopPropagation()
                onKillOrphan(agent.id, exec.execId)
              }}
            >
              强制终止
            </button>
          )}
        </div>
        <div className="agent-row-sub">
          <span className="mono">{agent.harness}</span>
          {/* A8：当前显示的最新 exec 的发起方（cli / mcp 才显示） */}
          <OriginChip origin={exec?.launchedBy} />
          {nodeTitle && <span className="node-title">{nodeTitle}</span>}
          {stat && <span className="run-progress">完成 {myDone} / 失败 {myFailed}</span>}
          {agent.status === 'exited' && stat && claimed === 0 && (
            <span className="agent-unclaimed">未认领任何项</span>
          )}
        </div>
        {(foreignHome !== null || parentDeleted) && (
          <div className="agent-row-flags">
            {/* U12/R29：跨 home 子 agent 的标注（不在图标栏时点名） */}
            {foreignHome !== null && (
              <span
                className="chip child-scope-chip"
                title={knownHomeIds.length > 0 && !knownHomeIds.includes(foreignHome)
                  ? '该工作区不在图标栏列表中——主 agent 不能再向它派发'
                  : `子 agent 位于工作区 ${foreignName ?? foreignHome}`}
              >
                {foreignName !== null
                  ? `跨工作区·${foreignName}`
                  : knownHomeIds.length > 0 && !knownHomeIds.includes(foreignHome)
                    ? '跨工作区·未在列表'
                    : '跨工作区'}
              </span>
            )}
            {/* U12：父级已删除的子 agent 升顶层时的标注 */}
            {parentDeleted && <span className="chip child-scope-chip">父级已删除</span>}
          </div>
        )}
        {agent.status === 'failed' && exec?.failureDetail && (
          <div className="agent-failure" title={exec.failureDetail}>
            {/* F-EXEC-5 residue：orphan（不受控、pid 存活）不可续跑——失败
                说明不得承诺「可续跑」，改指路强制终止（agentUi 按此分流） */}
            {describeFailure(exec.failureDetail, agent.attachment !== 'orphan')}
          </div>
        )}
      </div>
    )
  }

  return (
    <div className="agents-layout">
      <div className="agents-list">
        {degradedBanner}
        {gcBar}
        {terminalMenu}
        {/* U13/R23/KTD18：接管结束的待裁决项（含应用重启后首次拉取）；节点
            已删除的项在对话框内部自动清除 */}
        {onUpdateNodeStatus && onRefreshAgents && (
          <StatusDecisionDialog
            agents={agents}
            nodes={nodes}
            nodesLoaded={nodesLoaded}
            onUpdateNodeStatus={onUpdateNodeStatus}
            onResolved={onRefreshAgents}
          />
        )}
        {terminalHint}
        {onStopAll && groups.active.length > 0 && (
          <ConfirmStopAllButton
            running={groups.active.length}
            claimed={activeClaimed}
            busy={stoppingAll}
            onConfirm={() => void handleStopAll()}
          />
        )}
        {noticeRegion}
        {stopAllAlert && (
          <div className="error-banner" role="alert">
            <p>{stopAllAlert}</p>
            <button className="chip" onClick={() => setStopAllAlert(null)}>
              知道了
            </button>
          </div>
        )}
        {(() => {
          // 顶层行 = 非子 agent（子 agent 递归嵌套在父行下，孙辈可见）；
          // 父级已删除的本 home 子 agent 留在正常分组（只画一次）并带标注；
          // 跨 home 的孤儿单独一块（§89 F-TERM-112）
          // §91 F-TERM-126(1)：visited 守卫——id 撞车（跨 home 子 agent 与
          // 本地父级同 agentId）或数据自指会让递归无限展开，整个面板崩掉；
          // 已渲染过的 agent 不再下钻
          const renderWithChildren = (
            agent: AgentRecord,
            opts: { nestedFrom?: string | null; foreignHome?: string | null } = {},
            seen: Set<string> = new Set(),
          ) => {
            const selfKey = `${opts.foreignHome ?? ''}/${agent.id}`;
            if (seen.has(selfKey)) return null
            const nextSeen = new Set(seen)
            nextSeen.add(selfKey)
            return (
              <div key={selfKey} className="agent-nest">
                {renderRow(agent, {
                  nestedFrom: opts.nestedFrom ?? null,
                  foreignHome: opts.foreignHome ?? null,
                  // 本 home 父级已删除的子 agent 在正常分组渲染时带标注
                  parentDeleted: nested.orphanedLocalIds.has(agent.id),
                })}
                {(nested.childRowsByParent.get(agent.id) ?? []).map(child =>
                  renderWithChildren(
                    child.agent,
                    { nestedFrom: agent.id, foreignHome: child.homeId },
                    nextSeen,
                  ),
                )}
              </div>
            )
          }
          const top = (list: AgentRecord[]) => list.filter(a => !nested.childIds.has(a.id))
          // §91 F-TERM-126(3)：分组标签按过滤后的行数——子 agent 全嵌套时
          // 不留空标签
          return (
            <>
              {top(groups.active).length > 0 && <p className="agents-group-label">运行中</p>}
              {top(groups.active).map(a => renderWithChildren(a))}
              {top(groups.orphan).length > 0 && <p className="agents-group-label">不受控（执行进程已丢失）</p>}
              {top(groups.orphan).map(a => renderWithChildren(a))}
              {top(groups.finished).length > 0 && <p className="agents-group-label">已结束</p>}
              {top(groups.finished).map(a => renderWithChildren(a))}
              {nested.orphanedForeign.length > 0 && (
                <p className="agents-group-label">跨工作区子 agent（父级已删除）</p>
              )}
              {nested.orphanedForeign.map(row =>
                renderRow(row.agent, { foreignHome: row.homeId, parentDeleted: true }),
              )}
            </>
          )
        })()}
      </div>
      <div className="agents-transcript">
        {resumeError && <p className="error-banner">{resumeError}</p>}
        {selected && codexResumeIssue(selected) && <p className="error-banner">{codexResumeIssue(selected)}</p>}
        {stopError && <p className="error-banner">{stopError}</p>}
        {/* A8：终端分支的发起方（transcript 分支在 t-header 的文字槽里） */}
        {selected && selectedExec && selectedExec.mode === 'interactive'
          && !selectedTakeoverEnded && viewedExec && <OriginChip origin={viewedExec.launchedBy} />}
        {selected && selectedExec && selectedExec.mode === 'interactive'
          && !selectedTakeoverEnded ? (
          <TerminalPane
            key={selectedExec.execId}
            execId={selectedExec.execId}
            harness={selected.harness}
            conn={derivedTerminalConn(selected, terminalSessions).conn}
            exitInfo={derivedTerminalConn(selected, terminalSessions).exit ?? null}
            approvalHint={selected.harness === 'pi'}
            role={selectedExec.role}
            onOpenPolicySettings={onOpenHarnessSettings}
            onConnChange={(execId, conn, exit) => onTerminalConn?.(execId, conn, exit)}
            onResumeSession={
              selectedExec.canResume && onResumeTerminalSession
                ? execId => void onResumeTerminalSession(execId)
                : undefined
            }
          />
        ) : selected && viewedExec && selectedExec ? (
          <TranscriptView
            key={viewedExec.execId}
            agent={selected}
            viewedExec={viewedExec}
            events={eventsOf(viewedExec.execId)}
            origin={<OriginChip origin={viewedExec.launchedBy} />}
            execSwitch={
              // F-TERM-155：exec 切换——多 exec 的 agent（worker + 接管）在此
              // 切换详情面板显示哪一段过程；标签按 exec 的形态命名。
              // F-TERM-180：只在 transcript 分支显示——终端分支固定渲染
              // TerminalPane（不看 viewedExec），切换条是失效按钮
              selected.execs.length > 1 ? (
                <div className="chip-row exec-switch">
                  {[...selected.execs].reverse().map(e => (
                    <button
                      key={e.execId}
                      className={`chip${e.execId === viewedExec.execId ? ' active' : ''}`}
                      title={e.execId}
                      onClick={() => setPinnedExecId(e.execId)}
                    >
                      {e.mode === 'interactive'
                        ? (e.role === 'takeover' ? '接管会话' : '终端会话')
                        : '执行记录'}
                      <span className="exec-switch-id">·{e.execId.slice(-6)}</span>
                    </button>
                  ))}
                </div>
              ) : undefined
            }
            claimed={selectedClaimed}
            onStopAgent={viewingLatest ? () => onStopAgent(viewedExec.execId) : undefined}
            awaitingCount={selectedAwaiting}
            onDeleteAgent={
              viewingLatest &&
              selected.status !== 'running' &&
              selected.status !== 'starting' &&
              selected.attachment !== 'orphan'
                ? () => {
                    setDeleteError(null)
                    setForceArming(false)
                    setDeleteTarget(selected)
                  }
                : undefined
            }
            onResumeAgent={
              // U10：空闲（非 running/starting）且最新 exec 带 ticket 才可续跑；
              // F-EXEC-5：orphan（不受控、pid 存活）不可续跑——服务端守卫
              // 拒绝，UI 直接不给入口（改指路强制终止，见 TranscriptView）；
              // 结果就地报错（harness 未启用/未做知情确认/守卫拒绝等）
              viewingLatest &&
              selected.status !== 'running' &&
              selected.status !== 'starting' &&
              selected.attachment !== 'orphan' &&
              selectedExec.nodeId &&
              !selectedWorkerUnsupported
                ? async () => {
                    setResumeError(null)
                    try {
                      await onResumeAgent(selected)
                    } catch (err) {
                      setResumeError(String(err))
                    }
                  }
                : undefined
            }
          />
        ) : (
          <TranscriptView agent={null} events={[]} />
        )}
        {selected && viewingLatest && selectedExec?.mode !== 'interactive' && selectedWorkerUnsupported && (
          <p className="empty-hint">{selectedWorkerUnsupported}</p>
        )}
        {gatePopup}
        {deleteTarget && (
          // F-DEL：删除确认弹窗——红色危险态，明确不可恢复与影响面。
          // F-EXEC-14(4)：常规删除被「待对账租约」守卫拒绝时进入第二步
          // 「放弃租约并删除」确认；其余错误照旧就地报错。
          // F-EXEC-16 ③（§45）：后果如实说明——服务端会先尽力释放一次，
          // 释放失败的租约被真正放弃（daemon 不回收租约），对应 run item
          // 可能一直显示运行中，需在 Runs 面板手动取消。
          // §45 P3-1：第二步不自动复位；确认按钮带展示名、聚焦 +
          // aria-describedby（见 force-delete-consequence）。
          <div className="trust-gate-popup delete-confirm" role="alertdialog" aria-label="确认删除 agent">
            {forceArming ? (
              <>
                <p className="trust-gate-popup-title">该 agent 有未释放的租约。放弃租约并删除？</p>
                <p className="hm-hint">
                  将删除该 agent 的记录、执行历史和 transcript 文件。此操作不可恢复。
                </p>
                <p className="hm-hint" id="force-delete-consequence">
                  强制删除前会先尝试释放租约；若释放失败，该 run item 可能一直显示运行中，需到
                  Runs 面板手动取消该 run。
                </p>
              </>
            ) : (
              <>
                <p className="trust-gate-popup-title">
                  删除 {agentDisplayName(deleteTarget)}（{deleteTarget.harness}）？
                </p>
                <p className="hm-hint">将删除该 agent 的记录、执行历史和 transcript 文件。此操作不可恢复。</p>
              </>
            )}
            {deleteError && <p className="error-banner">{deleteError}</p>}
            <div className="chip-row">
              <button
                className="chip active"
                ref={forceConfirmRef}
                aria-describedby={forceArming ? 'force-delete-consequence' : undefined}
                disabled={deleting}
                onClick={() => {
                  setDeleting(true)
                  // F-EXEC-14(4)：第二步（放弃租约）以 force=true 重发；第一步
                  // 保持 onDeleteAgent(agent) 的既有单参契约（store/bridge
                  // 侧缺省按 false 走常规守卫）
                  const attempt = forceArming
                    ? onDeleteAgent(deleteTarget, true)
                    : onDeleteAgent(deleteTarget)
                  attempt
                    .then(() => {
                      setDeleteTarget(null)
                      setForceArming(false)
                    })
                    .catch(err => {
                      if (String(err).includes('存在待对账的租约')) {
                        // F-EXEC-14(4)：租约守卫拒绝 → 第二步「放弃租约并删除」
                        //（守卫原因由第二步文案说明，不重复刷原始长错误）
                        setDeleteError(null)
                        setForceArming(true)
                      } else {
                        setDeleteError(String(err))
                      }
                    })
                    .finally(() => setDeleting(false))
                }}
              >
                {/* §45 P3-1：第二步按钮不再只写「确认」——动作 + agent 展示名 */}
                {deleting
                  ? '删除中…'
                  : forceArming
                    ? `放弃租约并删除 ${agentDisplayName(deleteTarget)}`
                    : '确认删除'}
              </button>
              <button
                className="chip"
                disabled={deleting}
                onClick={() => {
                  setDeleteTarget(null)
                  setForceArming(false)
                }}
              >
                取消
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  )
}
