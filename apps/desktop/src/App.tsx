/**
 * U1（嵌入式终端计划）app shell：最左侧工作区图标栏 + 内容列。ticket 树
 * 常驻内容列左侧，顶部显示当前工作区的显示名、路径与「⚙ 工作区设置」
 * （R1、R5）；中间区域标签为「详情 | Agents | Runs | GitHub | 工作区」（R6、R8）。
 * 顶栏与右上角的切换弹窗已移除——全局设置从图标栏底部的 ⚙ 进入，占满整
 * 个内容区（R8）。KD4：仅领域概念与状态色语义与 DSH 表面对齐。
 *
 * U5：中间区域标签的 Agents 带（R-E）未查看 Failed 计数 badge——选中树节
 * 点自动切详情。U9：树 badge 的绑定数据（bindingsByHome/agents）与 Agents
 * 面一键清理接线；派发成功后 refreshBindings（R-C）。
 */
import { useCallback, useEffect, useState } from 'react'
import { WorkspaceRail } from './WorkspaceRail'
import { WorkspaceSettingsTab } from './WorkspaceSettingsTab'
import { workspaceRootOf } from './homePath'
import { isWorkspaceMissing, workspaceNameOf, type WorkspaceEntry } from './workspaceList'
import { useTreeStore } from './store'
import { workspaceSessionCounts } from './bridge'
import type { WorkspaceSessionCount } from './bridge'
import { TreePanel } from './TreePanel'
import { DetailPanel } from './DetailPanel'
import { RunsPanel } from './RunsPanel'
import { GitHubPanel } from './GitHubPanel'
import { SettingsPanel } from './SettingsPanel'
import { AgentsPanel } from './AgentsPanel'
import { LeaseNoticeBanner } from './agentUi'
import { ExecutionDialog } from './ExecutionDialog'
import type { ExecStartOutcome } from './bridge'
import './styles.css'

type TicketTab = 'detail' | 'agents' | 'runs' | 'github' | 'workspace'

const TREE_WIDTH_KEY = 'omt-desktop-tree-width'
// 无绑定的稳定空表：每渲染新建 `{}` 会击穿下游 views memo（U7 评审修复）
const EMPTY_BINDINGS: Record<string, string> = {}
const clampWidth = (px: number) => Math.min(720, Math.max(240, Math.round(px)))

function initialTreeWidth(): number {
  // F-TERM-2：localStorage 读取抛错（隐私模式/配额/损坏）时用默认宽度，
  // 页面照常渲染
  try {
    const stored = Number(window.localStorage.getItem(TREE_WIDTH_KEY))
    return Number.isFinite(stored) && stored > 0 ? clampWidth(stored) : 380
  } catch {
    return 380
  }
}

export function App() {
  const store = useTreeStore()
  const { state } = store
  const [ticketTab, setTicketTab] = useState<TicketTab>('detail')
  const [githubEntry, setGitHubEntry] = useState<'links' | 'history'>()
  function openGitHub(entry?: 'links' | 'history') {
    setGitHubEntry(entry)
    setTicketTab('github')
  }
  // U1/R8：全局设置由图标栏底部 ⚙ 进入，占满内容区（关闭回到原标签）
  const [settingsOpen, setSettingsOpen] = useState(false)
  // 添加弹窗由 App 托管：图标栏「＋」与空状态的「添加工作区」共用入口
  const [addOpen, setAddOpen] = useState(false)
  const [treeWidth, setTreeWidth] = useState(initialTreeWidth)
  // U6：执行弹窗全局门控（R-B）——DetailPanel 的运行按钮只开弹窗；outcome
  // warnings 作为 Agents 面持久警告条（下次派发或换 workspace 前不清除）。
  const [dispatchTarget, setDispatchTarget] = useState<{ nodeId: string; title: string } | null>(null)
  const [dispatchWarnings, setDispatchWarnings] = useState<string[]>([])
  // U8/R2：会话计数轮询（15s）——图标栏角标与 Agents 面板的 terminalCapable
  //（KTD19：以后端字段为准）共用一份；右键菜单仍按需自取（含最新计数）
  const [sessionCounts, setSessionCounts] = useState<WorkspaceSessionCount[]>([])
  useEffect(() => {
    let cancelled = false
    const pull = () => {
      void workspaceSessionCounts()
        .then(counts => { if (!cancelled) setSessionCounts(counts) })
        .catch(() => {/* 角标是非关键增强——失败留白 */})
    }
    pull()
    const timer = setInterval(pull, 15_000)
    return () => { cancelled = true; clearInterval(timer) }
  }, [])
  // F-TERM-60：切工作区 / 开关终端后立即重拉（15s 轮询的补充——首屏与新
  // 工作区不该等一轮才有 terminalCapable 与角标）
  useEffect(() => {
    void workspaceSessionCounts()
      .then(setSessionCounts)
      .catch(() => {})
  }, [state.activeHome?.homeId, state.terminalSessions ? Object.keys(state.terminalSessions).length : 0])

  const openDispatch = useCallback((title: string) => {
    if (!state.selectedId) return
    setDispatchWarnings([])
    setDispatchTarget({ nodeId: state.selectedId, title })
  }, [state.selectedId])

  const switchToAgent = useCallback((agentId: string) => {
    setDispatchTarget(null)
    setSettingsOpen(false)
    setTicketTab('agents')
    store.selectAgent(agentId)
    void store.refreshAgents()
  }, [store])

  const handleDispatched = useCallback((outcome: ExecStartOutcome) => {
    setDispatchWarnings(outcome.warnings ?? [])
    // U9 pull 契约：派发成功后重拉绑定表（⑥ 写入已先于 exec_start 返回）
    void store.refreshBindings()
    switchToAgent(outcome.agentId)
  }, [switchToAgent, store])

  // 警告条不跨 workspace 存活（与上方 openDispatch 注释的承诺一致）：
  // 换 home 即清除；「下次派发前清除」由 openDispatch 负责。
  useEffect(() => {
    setDispatchWarnings([])
  }, [state.activeHome?.homeId])

  // §49 lease-notice-switch-home：通知跨 home 保留——「前往 Runs」先切到该条
  // 所属 home 再打开 Runs。§64 遗留：home 不在图标栏里时不直接选中（对齐
  // effect 会把它弹回首项）——store.openRunsOfHome 先把它收进列表；daemon
  // 未开该 home 时不动 home，仅切视图。
  const openRunsOfHome = useCallback(
    (homeId: string) => {
      store.openRunsOfHome(homeId)
      setSettingsOpen(false)
      setTicketTab('runs')
    },
    [store],
  )

  // R5：ticket 栏顶部的 ⚙ 打开当前工作区的设置标签页（U2：设置页实体落地）
  const openWorkspaceSettings = useCallback(() => {
    setSettingsOpen(false)
    setTicketTab('workspace')
  }, [])

  // U2/R4：右键菜单入口——非当前工作区也无需先切换（菜单回调里按需切换）。
  // 「在此工作区打开终端」U8 之前的行为：切到该工作区并跳 Agents 页。
  // F-TERM-21：标签只在切换**落定**后才切——切换失败（目录失效、声明失败、
  // 被后来的选择取代）或仍在进行时切标签，展示与操作的是当前工作区（对它
  // 「停止会话并移除」会停掉错误工作区的 agent）；失败原因由图标错误态提示。
  const switchThenOpenTab = useCallback(
    async (ws: WorkspaceEntry, tab: TicketTab) => {
      setSettingsOpen(false)
      const isCurrent = state.activeHome?.homeId === ws.homeId || state.activeHome?.path === ws.path
      if (isCurrent || (await store.selectWorkspace(ws))) setTicketTab(tab)
    },
    [state.activeHome?.homeId, state.activeHome?.path, store],
  )
  const openWorkspaceSettingsOf = useCallback(
    (ws: WorkspaceEntry) => void switchThenOpenTab(ws, 'workspace'),
    [switchThenOpenTab],
  )
  const openTerminalOf = useCallback(
    (ws: WorkspaceEntry) => void switchThenOpenTab(ws, 'agents'),
    [switchThenOpenTab],
  )

  const toggleGlobalSettings = useCallback(() => setSettingsOpen(open => !open), [])

  // Drag-to-resize the tree/center splitter: pointer captured on the
  // divider, width clamped 240–720px, persisted across launches.
  const startDrag = useCallback((down: React.PointerEvent) => {
    down.preventDefault()
    const startX = down.clientX
    const startWidth = treeWidth
    const onMove = (move: PointerEvent) => {
      setTreeWidth(clampWidth(startWidth + (move.clientX - startX)))
    }
    const onUp = (up: PointerEvent) => {
      const finalWidth = clampWidth(startWidth + (up.clientX - startX))
      // F-TERM-2：持久化不可用时仅本次会话生效
      try {
        window.localStorage.setItem(TREE_WIDTH_KEY, String(finalWidth))
      } catch {
        /* localStorage 不可用：跳过持久化 */
      }
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
  }, [treeWidth])

  // KTD14：known-homes 的 missing 探测 → 图标置灰带警告。F-TERM-12：路径
  // 精确匹配优先、homeId 仅作写法不一致时的回退（见 isWorkspaceMissing）
  const isMissingWorkspace = useCallback(
    (ws: { path: string; homeId: string }) => isWorkspaceMissing(ws, state.knownHomes),
    [state.knownHomes],
  )
  const workspaceErrorText = Object.keys(state.workspaceErrors).length > 0
    ? Object.values(state.workspaceErrors).join('；')
    : null
  const activeWorkspaceName = state.activeHome ? workspaceNameOf(state.activeHome.path ?? '', state.homeDir) : null
  const activeWorkspaceRoot = state.activeHome
    ? workspaceRootOf(state.activeHome.path, state.homeDir, state.activeHome.name ?? state.activeHome.homeId)
    : null
  // U2/R6：当前工作区在图标栏里的条目（homeId 或 path 命中；不在列表里时
  // 设置页降级为提示——例如 boot 自动选中的 home 尚未收录）
  const activeWorkspaceEntry = state.activeHome
    ? state.workspaces.find(w => w.homeId === state.activeHome!.homeId || w.path === state.activeHome!.path) ?? null
    : null

  if (state.loading) return <main className="app-shell"><p className="empty-hint">连接 daemon…</p></main>

  return (
    <main className="app-shell">
      <WorkspaceRail
        workspaces={state.workspaces}
        knownHomes={state.knownHomes}
        homes={state.homes}
        activeHomeId={state.activeHome?.homeId ?? null}
        homeDir={state.homeDir}
        errors={state.workspaceErrors}
        isMissingWorkspace={isMissingWorkspace}
        settingsOpen={settingsOpen}
        addOpen={addOpen}
        terminalCounts={Object.fromEntries(sessionCounts.map(h => [h.homeId, h.terminals]))}
        onSelect={ws => {
          // §64 遗留：点击图标时关闭全局设置（回到内容区）
          setSettingsOpen(false)
          void store.selectWorkspace(ws)
        }}
        onAdd={store.addWorkspace}
        onAddOpen={() => setAddOpen(true)}
        onAddClose={() => setAddOpen(false)}
        onToggleSettings={toggleGlobalSettings}
        onOpenSettings={openWorkspaceSettingsOf}
        onOpenTerminal={openTerminalOf}
        onRemove={store.removeWorkspace}
      />
      <div className="app-main">
        <div className="notice-stack">
          {state.error && <p className="error-banner">{state.error}</p>}
          {/* §57 F-SP2-11 / CF2：**写**超时（结果未知、可能已生效）的粘性
              横幅——独立于 error（focus 的 agents/homes 刷新不清它），只有
              同 home、超时后发出的 refreshNodes 成功才清；可手动关闭
              （CF2：无活动 home 等无法自动清除的场景的出口） */}
          {state.timeoutNotice && (
            <div className="error-banner timeout-notice" role="alert">
              <span className="workspace-error-text">{state.timeoutNotice.text}</span>
              <button className="banner-close" aria-label="关闭超时提示" onClick={store.dismissTimeoutNotice}>✕</button>
            </div>
          )}
          {/* F-TERM-162：rail 镜像同步失败的粘性横幅——独立于 error（成功
              刷新不清它），定时重试收敛后消失；可手动关闭 */}
          {state.railNotice && (
            <div className="error-banner timeout-notice" role="alert">
              <span className="workspace-error-text">{state.railNotice}</span>
              <button className="banner-close" aria-label="关闭图标栏同步提示" onClick={store.dismissRailNotice}>✕</button>
            </div>
          )}
          {/* CF3：事件泵连续失败——外部 CLI 改动不会自动刷新；恢复后消失 */}
          {state.eventsStatus && (
            <div className="warn-banner events-status-banner" role="status">
              外部改动不会自动刷新：事件订阅连接失败
              {state.eventsStatus.error ? `（${state.eventsStatus.error}）` : ''}，正在自动重试…
            </div>
          )}
          {/* U1：工作区图标的错误态（懒声明失败 / 路径失效）逐条列出，可关闭 */}
          {workspaceErrorText && (
            <div className="error-banner workspace-error-banner" role="alert">
              <span className="workspace-error-text">{workspaceErrorText}</span>
              <button className="banner-close" aria-label="关闭工作区提示" onClick={store.clearWorkspaceErrors}>✕</button>
            </div>
          )}
        </div>
        <LeaseNoticeBanner
          notices={state.leaseNotices}
          onDismiss={store.dismissLeaseNotice}
          onOpenRuns={openRunsOfHome}
        />
        {settingsOpen ? (
          // U1/R8：全局设置占满整个内容区（Daemon、DSH 集成、Harnesses、派发策略）
          <div className="content">
            <section className="center-pane">
              <SettingsPanel homes={state.homes} legacyDshByHome={state.legacyDshByHome} activeHome={state.activeHome} homeDir={state.homeDir} />
            </section>
          </div>
        ) : (
          <div className="content">
            <div className="tree-wrap" style={{ width: treeWidth }}>
              {state.activeHome ? (
                <>
                  {/* R5：ticket 栏顶部——当前工作区的显示名、路径与设置入口 */}
                  <header className="workspace-header">
                    <div className="workspace-title">
                      <span className="workspace-name">{activeWorkspaceName}</span>
                      <span className="mono workspace-path">{activeWorkspaceRoot}</span>
                    </div>
                    <button className="icon-btn" title="工作区设置" onClick={openWorkspaceSettings}>⚙</button>
                  </header>
                  <TreePanel
                    nodes={state.nodes}
                    filters={state.filters}
                    recentIds={state.recentIds}
                    selectedId={state.selectedId}
                    bindings={state.bindingsByHome[state.activeHome.homeId] ?? EMPTY_BINDINGS}
                    agents={state.agents}
                    bindingsDegraded={state.bindingsParseFailed}
                    onSelect={id => { store.selectNode(id); setTicketTab('detail') }}
                    onFilters={patch => state.activeHome && void store.saveFilters(state.activeHome, patch)}
                    onCreateNode={store.createNode}
                  />
                </>
              ) : (
                <div className="workspace-empty">
                  {/* P3（§64）：图标栏有工作区时只提示去点图标，「还没有打开
                      的工作区」的空态（含添加按钮）只在图标栏也为空时显示 */}
                  {state.workspaces.length > 0 ? (
                    <p className="empty-hint">从左侧图标栏选择一个工作区</p>
                  ) : (
                    <>
                      <p className="empty-hint">还没有打开的工作区</p>
                      <button className="chip active" onClick={() => setAddOpen(true)}>＋ 添加工作区</button>
                    </>
                  )}
                </div>
              )}
            </div>
            <div className="splitter" onPointerDown={startDrag} role="separator" aria-orientation="vertical" />
            <section className={`center-pane${ticketTab === 'agents' ? ' agents-pane' : ''}`}>
              <div className="inner-tabs">
                <button
                  className={`inner-tab${ticketTab === 'detail' ? ' active' : ''}`}
                  onClick={() => setTicketTab('detail')}
                >
                  详情
                </button>
                <button
                  className={`inner-tab${ticketTab === 'agents' ? ' active' : ''}`}
                  onClick={() => { setTicketTab('agents'); void store.refreshAgents() }}
                >
                  Agents
                  {state.unviewedFailedIds.length > 0 && (
                    <span className="tab-badge">{state.unviewedFailedIds.length}</span>
                  )}
                </button>
                <button
                  className={`inner-tab${ticketTab === 'runs' ? ' active' : ''}`}
                  onClick={() => setTicketTab('runs')}
                >
                  Runs
                </button>
                {state.activeHome && <button
                  className={`inner-tab${ticketTab === 'github' ? ' active' : ''}`}
                  onClick={() => openGitHub()}
                >
                  GitHub
                </button>}
                <button
                  className={`inner-tab${ticketTab === 'workspace' ? ' active' : ''}`}
                  onClick={openWorkspaceSettings}
                >
                  工作区
                </button>
              </div>
              {ticketTab === 'detail' && (
                <>
                  {state.activeHome && state.selectedId && (
                    <DetailPanel
                      home={state.activeHome}
                      nodeId={state.selectedId}
                      onUpdated={store.updateNode}
                      onSelect={store.selectNode}
                      onChanged={() => state.activeHome && void store.refreshNodes(state.activeHome)}
                      onDispatch={openDispatch}
                      onGitHub={() => openGitHub('links')}
                    />
                  )}
                  {!state.selectedId && <p className="empty-hint">从左侧选择一个 ticket</p>}
                </>
              )}
              {ticketTab === 'agents' && state.activeHome && (
                <>
                  {dispatchWarnings.length > 0 && (
                    <div className="warn-banner" role="alert">
                      {dispatchWarnings.map((w, i) => (
                        <span key={i}>{w}{i < dispatchWarnings.length - 1 ? '；' : ''}</span>
                      ))}
                    </div>
                  )}
                  <AgentsPanel
                    key={state.activeHome.homeId}
                    agents={state.agents}
                    parseFailed={state.parseFailed}
                    legacyUnmigrated={state.legacyUnmigrated}
                    corruptAgents={state.corruptAgents}
                    onArchiveLegacy={store.archiveLegacyAgents}
                    selectedAgentId={state.selectedAgentId}
                    stoppingExecs={state.stoppingExecs}
                    nodes={state.nodes}
                    bindings={state.bindingsByHome[state.activeHome.homeId] ?? EMPTY_BINDINGS}
                    bindingsDegraded={state.bindingsParseFailed}
                    fetchRun={store.fetchRun}
                    eventsOf={store.transcriptWindow}
                    homeId={state.activeHome.homeId}
                    loadHistoryTail={store.loadHistoryTail}
                    attachTranscript={store.attachTranscript}
                    onStopAll={store.stopAll}
                    onSelectAgent={store.selectAgent}
                    onStopAgent={execId => void store.stopAgent(execId)}
                    onResumeAgent={store.resumeAgent}
                    onDeleteAgent={async (agent, force) => { await store.deleteAgent(agent.id, force) }}
                    onKillOrphan={(agentId, execId) => void store.killOrphan(agentId, execId)}
                    onGcBindings={() => void store.gcBindings()}
                    onOpenHarnessSettings={() => setSettingsOpen(true)}
                    terminalCapable={
                      // F-TERM-60：条目缺失（首屏/新工作区/拉取失败）传
                      // undefined = 未知——面板不下「没有项目目录」的结论
                      sessionCounts.find(h => h.homeId === state.activeHome?.homeId)
                        ?.terminalCapable
                    }
                    terminalSessions={state.terminalSessions}
                    onOpenTerminal={store.openTerminal}
                    onTerminalConn={store.setTerminalConn}
                    onResumeTerminalSession={store.resumeTerminalSession}
                    crossHomeChildren={state.crossHomeChildren}
                    knownHomeIds={state.workspaces.map(w => w.homeId)}
                    knownWorkspaces={state.workspaces.map(w => ({ homeId: w.homeId, name: w.name }))}
                    onTakeoverAgent={store.openTakeover}
                    onUpdateNodeStatus={(nodeId, status, revision) => store.updateNode(nodeId, { status }, revision)}
                    onRefreshAgents={() => { void store.refreshAgents() }}
                    nodesLoaded={state.nodesLoaded}
                  />
                </>
              )}
              {ticketTab === 'github' && state.activeHome && (
                <GitHubPanel
                  home={state.activeHome}
                  openAt={githubEntry}
                  selectedId={state.selectedId ?? undefined}
                  onChanged={() => {
                    if (!state.activeHome) return
                    void store.refreshNodes(state.activeHome)
                    void store.refreshRuns(state.activeHome)
                    void store.refreshAgents()
                  }}
                  openTicket={id => { store.selectNode(id); setTicketTab('detail') }}
                />
              )}
              {ticketTab === 'runs' && state.activeHome && (
                <RunsPanel
                  key={state.activeHome.homeId}
                  onGitHub={() => openGitHub('history')}
                  home={state.activeHome}
                  runs={state.runs}
                  fetchRun={store.fetchRun}
                  onChanged={() => state.activeHome && void store.refreshNodes(state.activeHome)}
                />
              )}
              {ticketTab === 'workspace' && (
                // R6：工作区设置标签页与详情/Agents/Runs 并列——路径、重建索引
                //（admin 探测，无权限不显示）、在 Finder 中显示、从列表移除
                activeWorkspaceEntry && state.activeHome ? (
                  <WorkspaceSettingsTab
                    workspace={activeWorkspaceEntry}
                    home={state.activeHome}
                    homeDir={state.homeDir}
                    onRemove={store.removeWorkspace}
                  />
                ) : (
                  <div className="workspace-settings-page">
                    <h2>工作区设置</h2>
                    <p className="empty-hint">当前没有打开的工作区。</p>
                  </div>
                )
              )}
            </section>
          </div>
        )}
      </div>
      {dispatchTarget && state.activeHome && (
        <ExecutionDialog
          home={state.activeHome}
          nodeId={dispatchTarget.nodeId}
          nodeTitle={dispatchTarget.title}
          nodes={state.nodes}
          agents={state.agents}
          startDispatch={store.startDispatch}
          onClose={() => setDispatchTarget(null)}
          onDispatched={handleDispatched}
          onSelectExistingAgent={switchToAgent}
          onOpenHarnessSettings={() => setSettingsOpen(true)}
        />
      )}
    </main>
  )
}
