// @vitest-environment jsdom
/**
 * U13（R22/R23/KTD18）：接管子 agent——「进入会话」入口的可用性（AE4：
 * 运行中不可用；无会话/孤儿置灰并说明原因）、接管中的行级标注、接管 exec
 * 的面板切换（interactive → TerminalPane）、状态裁决对话框（选状态 →
 * node/update → 清除标记；节点已删除自动清除）。
 * Mock 边界照 agents.spec.tsx。
 */
import '@testing-library/jest-dom/vitest'
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest'
import { cleanup, render, screen, fireEvent, waitFor, act } from '@testing-library/react'

afterEach(cleanup)

const invokeMock = vi.fn()
// ChannelMock 工厂（vi.mock 工厂先于模块体求值，类定义收在工厂内）
vi.mock('@tauri-apps/api/core', () => {
  class ChannelMock {
    onmessage: ((message: unknown) => void) | null = null
    send(message: unknown) {
      this.onmessage?.(message)
    }
    toJSON() {
      return '__CHANNEL__'
    }
  }
  return {
    invoke: (...args: unknown[]) => invokeMock(...args),
    Channel: ChannelMock,
  }
})
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}))
vi.mock('@tauri-apps/plugin-dialog', () => ({
  ask: vi.fn().mockResolvedValue(false),
}))
vi.mock('@tauri-apps/plugin-notification', () => ({
  sendNotification: vi.fn(),
  isPermissionGranted: vi.fn().mockReturnValue(false),
  requestPermission: vi.fn().mockResolvedValue('denied'),
}))
// U8 同款：terminalCache mock——jsdom 承载不了真实 xterm 渲染循环
vi.mock('../src/terminalCache', () => {
  class FakeTerminal {
    static byExec = new Map<string, FakeTerminal>()
    writes: unknown[] = []
    cols = 80
    rows = 24
    onData() { return { dispose: () => {} } }
    attachCustomKeyEventHandler() { return { dispose: () => {} } }
    write(_data: unknown, callback?: () => void) { callback?.() }
    open() {}
    dispose() {}
  }
  return {
    acquireTerminal: (execId: string) => {
      let fake = FakeTerminal.byExec.get(execId)
      if (!fake) {
        fake = new FakeTerminal()
        FakeTerminal.byExec.set(execId, fake)
      }
      return { terminal: fake, fit: { fit: () => {} }, container: document.createElement('div') }
    },
    hideTerminal: () => {},
    dropTerminal: () => {},
    cachedExecIds: () => [],
    isSameInstance: () => true,
    noteOffset: () => {},
    offsetOf: () => 0,
    hasContent: () => false,
  }
})
beforeEach(() => {
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(_callback: () => void) {}
      observe() {}
      disconnect() {}
      unobserve() {}
    },
  )
})
afterEach(() => {
  vi.unstubAllGlobals()
})

import type { AgentRecord, ExecRecord, OmtNode } from '../src/types'

function makeExec(execId: string, over: Partial<ExecRecord> = {}): ExecRecord {
  return {
    execId,
    nodeId: 'TICKET-0042',
    runId: null,
    startedAt: '1000',
    exitCode: 0,
    killReason: null,
    failureDetail: null,
    harnessSessionId: 'sess-42',
    transcriptFile: null,
    binaryPath: null,
    binaryArgs: [],
    pid: null,
    processStartId: null,
    launchedBy: 'desktop',
    mode: 'headless',
    ...over,
  }
}

function makeAgent(id: string, execId: string, over: Partial<AgentRecord> = {}): AgentRecord {
  return {
    id,
    displayName: `Agent ${id}`,
    title: null,
    harness: 'pi',
    status: 'exited',
    attachment: 'none',
    lastExecId: execId,
    lastSessionId: 'sess-42',
    execs: [makeExec(execId)],
    ...over,
  }
}

const node = (id: string, over: Partial<OmtNode> = {}): OmtNode => ({
  id,
  type: 'ticket',
  title: '接管裁决对象',
  status: 'in_progress',
  priority: 'normal',
  ...over,
})

interface PanelProps {
  agents: AgentRecord[]
  nodes?: OmtNode[]
  homeId?: string
  nodesLoaded?: boolean
  selectedAgentId?: string | null
  onResumeAgent?: (agent: AgentRecord) => Promise<void>
  onResumeTerminalSession?: (execId: string) => Promise<boolean>
  loadHistoryTail?: (execId: string, homeId: string) => Promise<unknown[]>
  onTakeoverAgent?: (agent: AgentRecord) => Promise<boolean>
  onUpdateNodeStatus?: (nodeId: string, status: string, revision?: number) => Promise<string | null>
  onRefreshAgents?: () => void
}

async function renderPanel(over: PanelProps = {}) {
  const { AgentsPanel } = await import('../src/AgentsPanel')
  const props = {
    agents: over.agents,
    parseFailed: false,
    selectedAgentId: over.selectedAgentId ?? null,
    onResumeAgent: over.onResumeAgent,
    onResumeTerminalSession: over.onResumeTerminalSession,
    loadHistoryTail: over.loadHistoryTail ?? vi.fn().mockResolvedValue([]),
    nodes: over.nodes ?? [],
    fetchRun: vi.fn().mockResolvedValue({ run: { id: 'RUN-1', status: 'running' }, items: [] }),
    eventsOf: () => [],
    homeId: over.homeId ?? 'h_here',
    onSelectAgent: vi.fn(),
    onStopAgent: vi.fn(),
    onKillOrphan: vi.fn(),
    onOpenHarnessSettings: vi.fn(),
    onTakeoverAgent: over.onTakeoverAgent,
    onUpdateNodeStatus: over.onUpdateNodeStatus,
    onRefreshAgents: over.onRefreshAgents,
    nodesLoaded: over.nodesLoaded ?? true,
  }
  render(<AgentsPanel {...props} />)
  return props
}

const entryOf = (agent: AgentRecord) => screen.getByRole('button', { name: '进入会话' })

describe('U13 AgentsPanel：进入会话', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    invokeMock.mockResolvedValue({})
  })

  it('Covers AE4：子 agent 正在运行——「进入会话」不可用', async () => {
    const running = makeAgent('a-run', 'exec-run', {
      status: 'running',
      attachment: 'live',
    })
    await renderPanel({ agents: [running], onTakeoverAgent: vi.fn().mockResolvedValue(true) })
    expect(entryOf(running)).toBeDisabled()
    expect(entryOf(running).title).toContain('正在运行')
  })

  it('已结束且有会话——入口可用，点击调用 onTakeoverAgent', async () => {
    const onTakeoverAgent = vi.fn().mockResolvedValue(true)
    const idle = makeAgent('a-idle', 'exec-idle')
    await renderPanel({ agents: [idle], onTakeoverAgent })
    expect(entryOf(idle)).toBeEnabled()
    fireEvent.click(entryOf(idle))
    await waitFor(() => expect(onTakeoverAgent).toHaveBeenCalledWith(idle))
  })

  it('无会话引用——置灰并说明原因；孤儿置灰并指路强制终止', async () => {
    const noSession = makeAgent('a-nosess', 'exec-ns', { lastSessionId: null })
    const orphan = makeAgent('a-orph', 'exec-orph', { attachment: 'orphan' })
    await renderPanel({
      agents: [noSession, orphan],
      onTakeoverAgent: vi.fn().mockResolvedValue(true),
    })
    // 不受控组在已结束组之前渲染——按 title 语义定位，不依赖顺序
    const entries = screen.getAllByRole('button', { name: '进入会话' })
    expect(entries.length).toEqual(2)
    const ns = entries.find(b => b.title.includes('没有可续接'))!
    expect(ns).toBeDisabled()
    const orph = entries.find(b => b.title.includes('强制终止'))!
    expect(orph).toBeDisabled()
    // 孤儿行照常提供强制终止
    expect(screen.getByRole('button', { name: '强制终止' })).toBeTruthy()
  })

  it('U14A C1：harness 不支持主 agent——「进入会话」置灰显示原因', async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'harness_list') {
        return Promise.resolve({
          harnesses: [{
            id: 'codex', label: 'Codex', installed: true, detectedPath: '/usr/local/bin/codex',
            detectedVersion: '0.166.0', enabled: true, binarySource: 'detected' as const,
            manualPath: null, state: 'ready' as const, unattendedFlag: [],
            masterUnsupported: 'Codex 主 agent 终端尚未支持（计划 U15）',
          }],
        })
      }
      return Promise.resolve({})
    })
    const idle = makeAgent('a-cdx', 'exec-cdx', { harness: 'codex' })
    const onTakeoverAgent = vi.fn().mockResolvedValue(true)
    await renderPanel({ agents: [idle], onTakeoverAgent })
    // harness 列表异步落地——置灰等它到达再断言
    await waitFor(() => expect(entryOf(idle)).toBeDisabled())
    const entry = entryOf(idle)
    expect(entry.title).toContain('尚未支持')
    // 「继续执行」不受闸门影响的面板级断言在下一条用例（F-TERM-213）
  })

  it('U14A C1 / F-TERM-213：harness 不支持主 agent——「继续执行」（headless）照常可用且可点击', async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'harness_list') {
        return Promise.resolve({
          harnesses: [{
            id: 'codex', label: 'Codex', installed: true, detectedPath: '/usr/local/bin/codex',
            detectedVersion: '0.166.0', enabled: true, binarySource: 'detected' as const,
            manualPath: null, state: 'ready' as const, unattendedFlag: [],
            masterUnsupported: 'Codex 主 agent 终端尚未支持（计划 U15）',
          }],
        })
      }
      return Promise.resolve({})
    })
    const idle = makeAgent('a-cdx2', 'exec-cdx2', { harness: 'codex' })
    const onResumeAgent = vi.fn().mockResolvedValue(undefined)
    await renderPanel({
      agents: [idle],
      onTakeoverAgent: vi.fn().mockResolvedValue(true),
      onResumeAgent,
      selectedAgentId: idle.id,
    })
    // F-TERM-216：先等 harness_list 落地——「进入会话」置灰是 harness
    // 数据已到的可观察信号；此前直接找「继续执行」会在列表到达前渲染，
    // harness_list 晚返回时（真实竞态）测不到面板判定
    await waitFor(() => {
      const entries = screen.getAllByRole('button', { name: '进入会话' })
      expect(entries.length).toBeGreaterThanOrEqual(1)
      for (const entry of entries) expect(entry).toBeDisabled()
    })
    // 选中该 agent → 详情是 TranscriptView（headless worker），「进入会话」
    // 已置灰、下方的「继续执行」必须可用（面板判定在 AgentsPanel：
    // 非 running/starting、非 orphan、最新 exec 带 ticket）
    const resume = screen.getByRole('button', { name: '继续执行' })
    expect(resume).toBeEnabled()
    fireEvent.click(resume)
    await waitFor(() => expect(onResumeAgent).toHaveBeenCalledWith(idle))
  })

  it('U17: master availability does not enable worker continuation or takeover', async () => {
    invokeMock.mockImplementation((cmd: string) => Promise.resolve(cmd === 'harness_list' ? {
      harnesses: [{
        id: 'codex', label: 'Codex', installed: true, detectedPath: '/fake/codex', detectedVersion: 'test',
        enabled: true, binarySource: 'detected', manualPath: null, state: 'ready', unattendedFlag: [],
        masterUnsupported: null, workerUnsupported: 'Codex worker 尚未验收', takeoverUnsupported: 'Codex 接管尚未验收',
      }],
    } : {}))
    const agent = makeAgent('a-u17', 'exec-u17', { harness: 'codex' })
    const onTakeoverAgent = vi.fn()
    const onResumeAgent = vi.fn()
    await renderPanel({ agents: [agent], selectedAgentId: agent.id, onTakeoverAgent, onResumeAgent })
    await waitFor(() => expect(entryOf(agent).title).toContain('Codex 接管尚未验收'))
    expect(entryOf(agent)).toBeDisabled()
    fireEvent.click(entryOf(agent))
    expect(screen.queryByRole('button', { name: '继续执行' })).toBeNull()
    expect(screen.getByText('Codex worker 尚未验收')).toBeTruthy()
    expect(onTakeoverAgent).not.toHaveBeenCalled()
    expect(onResumeAgent).not.toHaveBeenCalled()
  })

  it('接管中——行显示「接管中」标注，不给进入会话；面板按 interactive 切为终端', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const takeoverAgent = makeAgent('a-tk', 'exec-tk', {
      status: 'running',
      attachment: 'live',
      lastExecId: 'exec-tk',
      execs: [makeExec('exec-tk', { mode: 'interactive', role: 'takeover' })],
    })
    render(
      <AgentsPanel
        agents={[takeoverAgent]}
        parseFailed={false}
        selectedAgentId="a-tk"
        nodes={[]}
        fetchRun={vi.fn().mockResolvedValue({ run: { id: 'R', status: 'running' }, items: [] })}
        eventsOf={() => []}
        homeId="h_here"
        onSelectAgent={vi.fn()}
        onStopAgent={vi.fn()}
        onKillOrphan={vi.fn()}
        onOpenHarnessSettings={vi.fn()}
        terminalSessions={{ 'exec-tk': { execId: 'exec-tk', agentId: 'a-tk', conn: 'attached' } }}
      />,
    )
    expect(screen.getByText('接管中')).toBeTruthy()
    expect(screen.queryByRole('button', { name: '进入会话' })).toBeNull()
    // 选中即显示终端面板（mode interactive 分支）
    expect(document.querySelector('.terminal-pane')).toBeTruthy()
  })

  it('主 agent 终端行不显示「接管中」也不给入口', async () => {
    const master = makeAgent('a-m', 'exec-m', {
      status: 'running',
      attachment: 'live',
      execs: [makeExec('exec-m', { mode: 'interactive', role: 'master' })],
    })
    await renderPanel({ agents: [master] })
    expect(screen.queryByText('接管中')).toBeNull()
    expect(screen.queryByRole('button', { name: '进入会话' })).toBeNull()
  })
})

describe('U13 StatusDecisionDialog', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    invokeMock.mockResolvedValue({})
  })

  function pendingAgent(): AgentRecord {
    // 最后一个 headless exec 带 ticket；接管 exec 带 pendingStatusDecision
    return makeAgent('a-dec', 'exec-tk2', {
      lastSessionId: 'sess-42',
      execs: [
        makeExec('exec-h', { nodeId: 'TICKET-0042' }),
        makeExec('exec-tk2', {
          nodeId: null,
          mode: 'interactive',
          role: 'takeover',
          pendingStatusDecision: true,
        }),
      ],
    })
  }

  it('选状态 → node/update + 清除标记 + 重拉；节点状态由用户裁决', async () => {
    const onUpdateNodeStatus = vi.fn().mockResolvedValue(null)
    const onRefreshAgents = vi.fn()
    await renderPanel({
      agents: [pendingAgent()],
      nodes: [node('TICKET-0042', { revision: 7 })],
      onUpdateNodeStatus,
      onRefreshAgents,
    })
    const dialog = await screen.findByRole('dialog', { name: /请裁决 ticket 状态/ })
    expect(dialog).toBeTruthy()
    expect(screen.getByText('接管裁决对象')).toBeTruthy()
    expect(screen.getByText(/当前：进行中/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '完成' }))
    await waitFor(() =>
      expect(onUpdateNodeStatus).toHaveBeenCalledWith('TICKET-0042', 'done', 7),
    )
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('takeover_decision_clear', { execId: 'exec-tk2' }),
    )
    await waitFor(() => expect(onRefreshAgents).toHaveBeenCalled())
  })

  it('节点已删除——不弹裁决，直接清除标记（KTD18）', async () => {
    const onRefreshAgents = vi.fn()
    await renderPanel({
      agents: [pendingAgent()],
      nodes: [], // TICKET-0042 不在树上
      onUpdateNodeStatus: vi.fn().mockResolvedValue(null),
      onRefreshAgents,
    })
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('takeover_decision_clear', { execId: 'exec-tk2' }),
    )
    expect(screen.queryByRole('dialog')).toBeNull()
    await waitFor(() => expect(onRefreshAgents).toHaveBeenCalled())
  })

  it('node/update 失败——就地报错，不清除标记', async () => {
    const onUpdateNodeStatus = vi.fn().mockResolvedValue('revision 冲突，请重试')
    const onRefreshAgents = vi.fn()
    await renderPanel({
      agents: [pendingAgent()],
      nodes: [node('TICKET-0042')],
      onUpdateNodeStatus,
      onRefreshAgents,
    })
    fireEvent.click(await screen.findByRole('button', { name: '完成' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/revision 冲突/)
    expect(invokeMock).not.toHaveBeenCalledWith('takeover_decision_clear', expect.anything())
  })
})

describe('U13 §89 修复轮：接管结束的界面状态与裁决守卫', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    invokeMock.mockResolvedValue({})
  })

  /** 已结束的接管 agent：最新 exec interactive/takeover、状态 exited */
  function endedTakeoverAgent(): AgentRecord {
    return makeAgent('a-ended', 'exec-tk-end', {
      status: 'exited',
      attachment: 'none',
      execs: [
        makeExec('exec-h2', { nodeId: 'TICKET-0042' }),
        makeExec('exec-tk-end', {
          nodeId: null,
          mode: 'interactive',
          role: 'takeover',
          pendingStatusDecision: true,
        }),
      ],
    })
  }

  it('F-TERM-115：接管结束后——「接管中」徽标消失、面板切回 transcript、待裁决期间入口置灰并说明', async () => {
    const onTakeoverAgent = vi.fn().mockResolvedValue(true)
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const agent = endedTakeoverAgent()
    render(
      <AgentsPanel
        agents={[agent]}
        parseFailed={false}
        selectedAgentId="a-ended"
        nodes={[]}
        fetchRun={vi.fn().mockResolvedValue({ run: { id: 'R', status: 'running' }, items: [] })}
        eventsOf={() => []}
        homeId="h_here"
        onSelectAgent={vi.fn()}
        onStopAgent={vi.fn()}
        onKillOrphan={vi.fn()}
        onOpenHarnessSettings={vi.fn()}
        onTakeoverAgent={onTakeoverAgent}
        loadHistoryTail={vi.fn()}
      />,
    )
    // 徽标消失；面板是 transcript（不是终端）
    expect(screen.queryByText('接管中')).toBeNull()
    expect(document.querySelector('.terminal-pane')).toBeNull()
    expect(document.querySelector('.transcript-view, .agents-transcript')).toBeTruthy()
    // 待裁决期间入口置灰并说明（§89 T8c）
    const entry = screen.getByRole('button', { name: '进入会话' })
    expect(entry).toBeDisabled()
    expect(entry.title).toContain('裁决')
  })

  it('F-TERM-115：裁决清除后入口回来（可再次接管）', async () => {
    const agent = endedTakeoverAgent()
    // 无待裁决标记的已结束接管
    agent.execs[1].pendingStatusDecision = false
    await renderPanel({ agents: [agent], onTakeoverAgent: vi.fn().mockResolvedValue(true) })
    const entry = screen.getByRole('button', { name: '进入会话' })
    expect(entry).toBeEnabled()
    expect(screen.queryByText('接管中')).toBeNull()
  })

  it('缺少有效的会话引用时不提供恢复入口', async () => {
    const agent = makeAgent('pi-master', 'pi-exec', {
      lastSessionId: null,
      execs: [makeExec('pi-exec', {
        mode: 'interactive', role: 'master', harnessSessionId: null, canResume: false,
      })],
    })
    await renderPanel({ agents: [agent], selectedAgentId: agent.id, onResumeTerminalSession: vi.fn() })
    expect(document.querySelector('.terminal-pane')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '恢复会话' })).toBeNull()
  })

  it('F-TERM-106：已结束的接管不带「恢复会话」——TerminalPane 按 role 隐藏', async () => {
    const { TerminalPane } = await import('../src/TerminalPane')
    render(
      <TerminalPane
        execId="exec-tk-end"
        harness="pi"
        role="takeover"
        conn="exited"
        exitInfo={{ code: 0, killReason: null }}
        onConnChange={vi.fn()}
        onResumeSession={vi.fn()}
      />,
    )
    expect(await screen.findByText('正常退出')).toBeTruthy()
    expect(screen.queryByRole('button', { name: '恢复会话' })).toBeNull()
    // master 角色仍提供恢复入口
    cleanup()
    render(
      <TerminalPane
        execId="exec-m-end"
        harness="claude"
        role="master"
        conn="exited"
        exitInfo={{ code: 0, killReason: null }}
        onConnChange={vi.fn()}
        onResumeSession={vi.fn()}
      />,
    )
    expect(await screen.findByText('正常退出')).toBeTruthy()
    expect(screen.getByRole('button', { name: '恢复会话' })).toBeTruthy()
  })

  it('F-TERM-107：嵌套树里的 ticket 也能弹出裁决（不再被当成已删除自动清除）', async () => {
    const onUpdateNodeStatus = vi.fn().mockResolvedValue(null)
    // Epic→Story→Ticket 的森林：ticket 不是根节点
    const tree: OmtNode[] = [
      {
        id: 'EPIC-1',
        type: 'epic',
        title: '史诗',
        status: 'open',
        priority: 'normal',
        children: [
          {
            id: 'TICKET-0042',
            type: 'ticket',
            title: '嵌套裁决对象',
            status: 'in_progress',
            priority: 'normal',
          },
        ],
      },
    ]
    await renderPanel({
      agents: [endedTakeoverAgent()],
      nodes: tree,
      nodesLoaded: true,
      onUpdateNodeStatus,
      onRefreshAgents: vi.fn(),
    })
    const dialog = await screen.findByRole('dialog', { name: /请裁决 ticket 状态/ })
    expect(dialog).toBeTruthy()
    expect(screen.getByText('嵌套裁决对象')).toBeTruthy()
    // 不做自动清除
    expect(invokeMock).not.toHaveBeenCalledWith('takeover_decision_clear', expect.anything())
  })

  it('F-TERM-107：节点未加载完成时不做「已删除」判定——不清除、不弹窗', async () => {
    await renderPanel({
      agents: [endedTakeoverAgent()],
      nodes: [],
      nodesLoaded: false,
      onUpdateNodeStatus: vi.fn().mockResolvedValue(null),
      onRefreshAgents: vi.fn(),
    })
    // 等待可能的异步清除——不应发生
    await new Promise(resolve => setTimeout(resolve, 30))
    expect(invokeMock).not.toHaveBeenCalledWith('takeover_decision_clear', expect.anything())
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('§89 T8b：跨 home 子 agent 行不给「进入会话」入口', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const master = makeAgent('a-m2', 'exec-m2', {
      harness: 'claude',
      status: 'running',
      attachment: 'live',
    })
    master.execs[0].mode = 'interactive'
    master.execs[0].role = 'master'
    const cross = makeAgent('a-cross2', 'exec-c9', { harness: 'pi' })
    cross.parent = { homeId: 'h_here', agentId: 'a-m2' }
    render(
      <AgentsPanel
        agents={[master]}
        crossHomeChildren={[{ homeId: 'h_far', agent: cross }]}
        parseFailed={false}
        selectedAgentId={null}
        nodes={[]}
        fetchRun={vi.fn().mockResolvedValue({ run: { id: 'R', status: 'running' }, items: [] })}
        eventsOf={() => []}
        homeId="h_here"
        onSelectAgent={vi.fn()}
        onStopAgent={vi.fn()}
        onKillOrphan={vi.fn()}
        onOpenHarnessSettings={vi.fn()}
        onTakeoverAgent={vi.fn().mockResolvedValue(true)}
        knownHomeIds={['h_here']}
      />,
    )
    // master 行（interactive 运行中）与跨 home 行都不出现入口
    expect(screen.queryByRole('button', { name: '进入会话' })).toBeNull()
    expect(screen.getByText('跨工作区·未在列表')).toBeTruthy()
  })
})

describe('U13 §91 F-TERM-124：nodesLoaded 管线（App 级）', () => {
  it('节点加载完成前不清除待裁决；加载后弹出对话框，裁决走 node/update + 清除', async () => {
    invokeMock.mockReset()
    window.localStorage.clear()
    const pendingAgent: AgentRecord = makeAgent('a-app', 'exec-tk-app', {
      status: 'exited',
      lastSessionId: 's-app',
      execs: [
        makeExec('exec-h-app', { nodeId: 'TICKET-0042' }),
        makeExec('exec-tk-app', {
          nodeId: null,
          mode: 'interactive',
          role: 'takeover',
          pendingStatusDecision: true,
        }),
      ],
    })
    let resolveTree!: (v: unknown) => void
    const treePromise = new Promise<unknown>(done => { resolveTree = done })
    invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
      if (cmd === 'daemon_homes') {
        return Promise.resolve({ homes: [{ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' }] })
      }
      if (cmd === 'omt_call' && args?.method === 'home/list-known') {
        return Promise.resolve({ homes: [] })
      }
      if (cmd === 'omt_call' && args?.method === 'node/tree') return treePromise
      if (cmd === 'agents_list') {
        return Promise.resolve({ agents: [pendingAgent], agentSeq: 1, parseFailed: false, crossHomeChildren: [] })
      }
      if (cmd === 'bindings_get') return Promise.resolve({ bindings: {}, parseFailed: false })
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    render(<App />)
    fireEvent.click(await screen.findByText('Agents'))
    // 节点未加载完成：不自动清除——本用例咬「过早为真」的变异（X2 把 App
    // 传参写成 true、selectHome 重置为 true）；「标志永不为真」（X1/store
    // 置位被删）由下方删除节点用例咬住（§95 F-TERM-131(4) 更正）
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('agents_list', expect.anything()))
    await new Promise(resolve => setTimeout(resolve, 30))
    expect(invokeMock).not.toHaveBeenCalledWith('takeover_decision_clear', expect.anything())
    expect(screen.queryByRole('dialog')).toBeNull()
    // 节点树返回（嵌套 ticket）：对话框出现
    await act(async () => {
      resolveTree({
        trees: [{
          nodeId: 'EPIC-1', type: 'epic', title: '史诗', status: 'open', priority: 'normal',
          children: [{ nodeId: 'TICKET-0042', type: 'ticket', title: '嵌套裁决', status: 'in_progress', priority: 'normal' }],
        }],
      })
    })
    const dialog = await screen.findByRole('dialog', { name: /请裁决 ticket 状态/ })
    expect(dialog).toBeTruthy()
    // 节点标题在树面板也会出现——在对话框范围内断言
    expect(dialog.textContent).toContain('嵌套裁决')
    fireEvent.click(screen.getByRole('button', { name: '完成' }))
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('omt_call', expect.objectContaining({
        method: 'node/update',
        params: expect.objectContaining({
          changes: expect.objectContaining({ status: 'done' }),
        }),
      })),
    )
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('takeover_decision_clear', { execId: 'exec-tk-app' }),
    )
  })

  it('§93 F-TERM-130(2)/X2：节点已删除且树已加载 → 自动清除（App 传参回退在此失败）', async () => {
    invokeMock.mockReset()
    window.localStorage.clear()
    // 最后一个 headless exec 指向的节点不在树上（已删除）
    const pendingDeleted: AgentRecord = makeAgent('a-del', 'exec-tk-del', {
      status: 'exited',
      lastSessionId: 's-del',
      execs: [
        makeExec('exec-h-del', { nodeId: 'TICKET-GONE' }),
        makeExec('exec-tk-del', {
          nodeId: null,
          mode: 'interactive',
          role: 'takeover',
          pendingStatusDecision: true,
        }),
      ],
    })
    invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
      if (cmd === 'daemon_homes') {
        return Promise.resolve({ homes: [{ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' }] })
      }
      if (cmd === 'omt_call' && args?.method === 'home/list-known') {
        return Promise.resolve({ homes: [] })
      }
      if (cmd === 'omt_call' && args?.method === 'node/tree') {
        // 树已加载完成（不含 TICKET-GONE）——此时才允许「已删除」判定
        return Promise.resolve({ trees: [{ nodeId: 'EPIC-9', type: 'epic', title: '别的', status: 'open', priority: 'normal' }] })
      }
      if (cmd === 'agents_list') {
        return Promise.resolve({ agents: [pendingDeleted], agentSeq: 1, parseFailed: false, crossHomeChildren: [] })
      }
      if (cmd === 'bindings_get') return Promise.resolve({ bindings: {}, parseFailed: false })
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    render(<App />)
    fireEvent.click(await screen.findByText('Agents'))
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('takeover_decision_clear', { execId: 'exec-tk-del' }),
    )
  })

  it('§91 F-TERM-124(D9)：已结束的交互 master 不给「进入会话」入口（用恢复会话）', async () => {
    const endedMaster = makeAgent('a-m-end', 'exec-m-end', {
      harness: 'claude',
      status: 'exited',
      attachment: 'none',
      execs: [makeExec('exec-m-end', { mode: 'interactive', role: 'master' })],
    })
    await renderPanel({
      agents: [endedMaster],
      onTakeoverAgent: vi.fn().mockResolvedValue(true),
    })
    expect(screen.queryByRole('button', { name: '进入会话' })).toBeNull()
  })
})

describe('U18 Codex 会话恢复状态', () => {
  it('已结束的不可用会话显示无法恢复，同时保留重新检查入口', async () => {
    const { derivedTerminalConn } = await import('../src/AgentsPanel')
    const agent = makeAgent('codex-master', 'codex-exec', {
      harness: 'codex',
      execs: [makeExec('codex-exec', {
        mode: 'interactive', role: 'master', harnessSessionRef: 'current-thread', canResume: true,
        codexSession: { selection: 'selected', persistence: 'unavailable', diagnostic: 'preflightFailed' },
      } as Partial<ExecRecord>)],
    })
    expect(derivedTerminalConn(agent, {}).conn).toBe('unrecoverable')
    // U18：模拟已结束 shim 的真实 stale 回应；保持 agents 引用稳定，检查原因和重试目标。
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'terminal_attach') return Promise.resolve({ status: 'stale' })
      if (cmd === 'desktop_settings_get') return Promise.resolve({ settings: { terminalMasterDispatch: true } })
      if (cmd === 'harness_list') return Promise.resolve({ harnesses: [] })
      return Promise.resolve({})
    })
    const onResumeTerminalSession = vi.fn().mockResolvedValue(false)
    const agents = [agent]
    await renderPanel({ agents, selectedAgentId: agent.id, onResumeTerminalSession })
    expect(screen.getByText(/当前会话尚未保存或预检失败.*再次恢复/)).toBeInTheDocument()
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('terminal_attach', expect.anything()))
    await waitFor(() => expect(screen.getByText(/无法恢复（/)).toBeInTheDocument())
    expect(screen.queryByText('正常退出')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '恢复会话' }))
    await waitFor(() => expect(onResumeTerminalSession).toHaveBeenCalledExactlyOnceWith('codex-exec'))
  })
  it('未确认的新会话不借用旧引用；运行中的预检失败不改变连接状态', async () => {
    const { derivedTerminalConn } = await import('../src/AgentsPanel')
    const agent = makeAgent('codex-master', 'codex-exec', {
      harness: 'codex', lastSessionId: 'old-thread',
      execs: [makeExec('codex-exec', { mode: 'interactive', role: 'master', harnessSessionRef: null })],
    })
    expect(derivedTerminalConn(agent, {}).conn).toBe('unrecoverable')
    agent.status = 'running'
    expect(derivedTerminalConn(agent, { 'codex-exec': { execId: 'codex-exec', agentId: agent.id, conn: 'attached' } }).conn).toBe('attached')
    await renderPanel({ agents: [agent], selectedAgentId: agent.id })
    expect(screen.queryByText(/当前 Codex 会话引用尚未确认/)).not.toBeInTheDocument()
  })
})
