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
import { cleanup, render, screen, fireEvent, waitFor } from '@testing-library/react'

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
  onTakeoverAgent?: (agent: AgentRecord) => Promise<boolean>
  onUpdateNodeStatus?: (nodeId: string, status: string, revision?: number) => Promise<string | null>
  onRefreshAgents?: () => void
}

async function renderPanel(over: PanelProps = {}) {
  const { AgentsPanel } = await import('../src/AgentsPanel')
  const props = {
    agents: over.agents,
    parseFailed: false,
    selectedAgentId: null,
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
