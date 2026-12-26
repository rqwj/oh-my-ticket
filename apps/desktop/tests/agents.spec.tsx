/**
 * U5 agents/transcript 面板测试：事件按 execId 归并、尾窗有界、raw 合并
 * 刷新、跟随判定（纯函数 + jsdom 滚动度量覆写）、两段式终止、Failed
 * badge、列表呈现（displayName / Orphan 角标 / 零 claim 标注 / 空态）。
 * Mock 边界沿用 store.spec 的 tauri invoke 工厂——按 §3.6.8 补导出
 * Channel（凡 import Channel 的模块在旧 mock 下会崩）。
 */
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest'
import { cleanup, fireEvent, render, screen, act, waitFor, within } from '@testing-library/react'
import type { AgentRecord, ExecRecord, RunDetail } from '../src/types'
import type { TranscriptEvent } from '../src/bridge'

afterEach(cleanup)

const invokeMock = vi.fn()
// §3.6.8：mock 工厂必须可 new 且 onmessage 可注入（对齐 @tauri-apps/api
// Channel 的消费方式：前端只赋 onmessage，Rust 侧推流）
class ChannelMock {
  onmessage: ((message: unknown) => void) | null = null
  static instances: ChannelMock[] = []
  constructor() {
    ChannelMock.instances.push(this)
  }
  /** 测试注入入口：模拟 Rust 推流 */
  send(message: unknown) {
    this.onmessage?.(message)
  }
  toJSON() {
    return '__CHANNEL__'
  }
}
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
  Channel: ChannelMock,
}))
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}))
// U12/R30：停止主 agent 时的「一并停止子 agent」询问
const askMock = vi.fn().mockResolvedValue(false)
vi.mock('@tauri-apps/plugin-dialog', () => ({
  ask: (...args: unknown[]) => askMock(...args),
}))
// U8：terminalCache mock——jsdom 承载不了真实 xterm 渲染循环（matchMedia
// 等缺失）；面板测试只需要实例复用语义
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
// jsdom 没有 ResizeObserver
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

// U16：通知插件 mock
const sendNotificationMock = vi.fn()
vi.mock('@tauri-apps/plugin-notification', () => ({
  isPermissionGranted: vi.fn().mockResolvedValue(true),
  requestPermission: vi.fn().mockResolvedValue('granted'),
  sendNotification: (...args: unknown[]) => sendNotificationMock(...args),
}))

// ── fixture 工厂 ──────────────────────────────────────────────────────────

const raw = (execId: string, seq: number, text: string, stream: 'stdout' | 'stderr' = 'stdout'): TranscriptEvent =>
  ({ execId, seq, ts: String(1000 + seq), kind: 'raw', stream, text })
const sessionStart = (execId: string, pid: number): TranscriptEvent =>
  ({ execId, seq: 0, ts: '900', kind: 'session_start', harness: 'omp', program: '/bin/omp', args: ['--x'], cwd: '/ws', pid })
const exitEvent = (execId: string, status: 'exited' | 'failed' | 'killed'): TranscriptEvent =>
  ({ execId, seq: 999, ts: '2000', kind: 'exit', status, code: status === 'failed' ? 1 : 0, killReason: null, durationMs: 5 })

const makeExec = (execId: string, runId: string | null = null): ExecRecord => ({
  execId,
  nodeId: null,
  runId,
  startedAt: '1000',
  exitCode: null,
  killReason: null,
  failureDetail: null,
  harnessSessionId: null,
  transcriptFile: null,
  binaryPath: null,
  binaryArgs: [],
})

function makeAgent(id: string, execId: string, over: Partial<AgentRecord> = {}): AgentRecord {
  return {
    id,
    displayName: `Agent ${id}`,
    title: null,
    harness: 'omp',
    status: 'running',
    attachment: 'live',
    lastExecId: execId,
    lastSessionId: null,
    execs: [makeExec(execId)],
    ...over,
  }
}

const runDetail = (items: Array<{ state: string; executorActor?: string }>): RunDetail =>
  ({ run: { id: 'RUN-1', status: 'running' }, items: items.map(i => ({ nodeId: 'T-1', state: i.state, attempts: 1, executorActor: i.executorActor })) })

const noop = () => {}

function deferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void
  const promise = new Promise<T>(done => { resolve = done })
  return { promise, resolve }
}

async function setupStore() {
  const { useTreeStore } = await import('../src/store')
  const { renderHook } = await import('@testing-library/react')
  return renderHook(() => useTreeStore())
}

interface PanelProps {
  agents: AgentRecord[]
  parseFailed: boolean
  selectedAgentId: string | null
  nodes: Array<{ id: string; type: string; title: string; status: string; priority: number; children?: Array<{ id: string; type: string; title: string; status: string; priority: number }> }>
  fetchRun: (runId: string, homeId?: string) => Promise<RunDetail>
  eventsOf: (execId: string) => TranscriptEvent[]
  onSelectAgent: (id: string) => void
  onStopAgent: (execId: string) => void
  onResumeAgent?: (agent: AgentRecord) => Promise<void>
  onDeleteAgent?: (agent: AgentRecord) => Promise<void>
  onKillOrphan: (agentId: string, execId: string) => void
  onOpenHarnessSettings: () => void
  homeId?: string
  crossHomeChildren?: import('../src/types').CrossHomeChild[]
  knownHomeIds?: string[]
  /** F-TERM-150：图标栏工作区（homeId → 名字）——跨工作区行的名字与标注 */
  knownWorkspaces?: Array<{ homeId: string; name: string }>
  terminalCapable?: boolean
  terminalSessions?: Record<string, import('../src/types').TerminalSessionState>
  onOpenTerminal?: (harness: string, cols: number, rows: number) => Promise<import('../src/bridge').ExecStartOutcome | null>
  stoppingExecs?: string[]
  onTerminalConn?: (execId: string, conn: import('../src/TerminalPane').TerminalConn, exit?: { code: number | null; killReason: string | null }) => void
}

async function renderPanel(over: Partial<PanelProps> = {}) {
  const { AgentsPanel } = await import('../src/AgentsPanel')
  const props: PanelProps = {
    agents: [],
    parseFailed: false,
    selectedAgentId: null,
    nodes: [],
    fetchRun: vi.fn().mockResolvedValue(runDetail([])),
    eventsOf: () => [],
    onSelectAgent: noop,
    onStopAgent: noop,
    onKillOrphan: noop,
    onOpenHarnessSettings: noop,
    ...over,
  }
  render(<AgentsPanel {...props} />)
  return props
}

// ── store：事件归并 / 尾窗 / 合并刷新 / badge ─────────────────────────────

describe('U5 store: transcript 归并', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    invokeMock.mockResolvedValue({})
  })

  it('多 agent 事件按 execId 归并；切换灌入互不串窗', async () => {
    vi.useFakeTimers()
    try {
      const { result } = await setupStore()
      act(() => {
        result.current.ingestTranscriptEvent(raw('exec-a', 0, 'A0'))
        result.current.ingestTranscriptEvent(raw('exec-b', 0, 'B0'))
        result.current.ingestTranscriptEvent(raw('exec-a', 1, 'A1'))
      })
      act(() => { vi.advanceTimersByTime(60) })
      const textsOf = (execId: string) =>
        result.current.transcriptWindow(execId).map(e => (e.kind === 'raw' ? e.text : ''))
      expect(textsOf('exec-a')).toEqual(['A0', 'A1'])
      expect(textsOf('exec-b')).toEqual(['B0'])
      // 继续给 A 灌事件，B 的尾窗保留（每 exec 独立尾窗）
      act(() => { result.current.ingestTranscriptEvent(raw('exec-a', 2, 'A2')) })
      act(() => { vi.advanceTimersByTime(60) })
      expect(result.current.transcriptWindow('exec-b')).toHaveLength(1)
      expect(result.current.transcriptWindow('exec-a')).toHaveLength(3)
    } finally {
      vi.useRealTimers()
    }
  })

  it('单 exec 超 2000 条 → 尾窗有界（丢最旧）', async () => {
    vi.useFakeTimers()
    try {
      const { result } = await setupStore()
      act(() => {
        for (let i = 0; i < 2500; i++) result.current.ingestTranscriptEvent(raw('exec-cap', i, `t${i}`))
      })
      act(() => { vi.advanceTimersByTime(60) })
      const tail = result.current.transcriptWindow('exec-cap')
      expect(tail).toHaveLength(2000)
      expect((tail[0] as { text: string }).text).toBe('t500')
      expect((tail[1999] as { text: string }).text).toBe('t2499')
    } finally {
      vi.useRealTimers()
    }
  })

  it('raw 事件 50ms 合并刷新：500 条灌入只递增一次窗口版本', async () => {
    vi.useFakeTimers()
    try {
      const { result } = await setupStore()
      const before = result.current.state.transcriptVersion
      act(() => {
        for (let i = 0; i < 500; i++) result.current.ingestTranscriptEvent(raw('exec-flush', i, `x${i}`))
      })
      // flush 窗口未到期：不触发渲染信号
      expect(result.current.state.transcriptVersion).toBe(before)
      act(() => { vi.advanceTimersByTime(50) })
      expect(result.current.state.transcriptVersion).toBe(before + 1)
      expect(result.current.transcriptWindow('exec-flush')).toHaveLength(500)
    } finally {
      vi.useRealTimers()
    }
  })

  it('exit failed 事件：本地 status/attachment 联动 + badge +1；选中清零', async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'agents_list') {
        return Promise.resolve({ agents: [makeAgent('agent-a', 'exec-a')], agentSeq: 1, parseFailed: false })
      }
      return Promise.resolve({})
    })
    const { result } = await setupStore()
    await act(async () => {
      await result.current.selectHome({ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' })
    })
    expect(result.current.state.agents).toHaveLength(1)
    act(() => { result.current.ingestTranscriptEvent(exitEvent('exec-a', 'failed')) })
    expect(result.current.state.agents[0].status).toBe('failed')
    expect(result.current.state.agents[0].attachment).toBe('none')
    expect(result.current.state.unviewedFailedIds).toEqual(['agent-a'])
    // 选中该 agent → badge 清除且不复活
    act(() => { result.current.selectAgent('agent-a') })
    expect(result.current.state.unviewedFailedIds).toEqual([])
    await act(async () => { await result.current.refreshAgents() })
    expect(result.current.state.unviewedFailedIds).toEqual([])
  })

  it('U16：exit failed → 系统通知（agent 名 + 终止详情）；exited 不通知', async () => {
    sendNotificationMock.mockClear()
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'agents_list')
        return Promise.resolve({ agents: [makeAgent('agent-n', 'exec-n', { title: '冒烟任务' })], agentSeq: 1, parseFailed: false })
      return Promise.resolve({})
    })
    const { result } = await setupStore()
    await act(async () => {
      await result.current.selectHome({ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' })
    })
    // exited：不通知
    act(() => { result.current.ingestTranscriptEvent(exitEvent('exec-n', 'exited')) })
    await act(async () => { await Promise.resolve() })
    expect(sendNotificationMock).not.toHaveBeenCalled()
    // failed：通知带 agent 标题与退出码
    act(() => { result.current.ingestTranscriptEvent(exitEvent('exec-n', 'failed')) })
    await act(async () => { await Promise.resolve(); await Promise.resolve() })
    expect(sendNotificationMock).toHaveBeenCalledTimes(1)
    const note = sendNotificationMock.mock.calls[0][0] as { title: string; body: string }
    expect(note.title).toContain('失败')
    expect(note.title).toContain('冒烟任务')
    expect(note.body).toMatch(/exit 1/)
  })

  it('§91 F-TERM-124：nodesLoaded 随 node/tree 成功置位、切换 home 复位（删掉 store 任一处置的变异在此失败）', async () => {
    invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
      if (cmd === 'omt_call' && args?.method === 'node/tree') {
        return Promise.resolve({ trees: [{ nodeId: 'TICKET-1', type: 'ticket', title: 't', status: 'open', priority: 'normal', children: [] }] })
      }
      return Promise.resolve({})
    })
    const { result } = await setupStore()
    const home1 = { homeId: 'h1', kind: 'workspace' as const, path: '/tmp/h1/.omt' }
    const home2 = { homeId: 'h2', kind: 'workspace' as const, path: '/tmp/h2/.omt' }
    await act(async () => { await result.current.selectHome(home1) })
    expect(result.current.state.nodesLoaded).toBe(true)
    // 切到 h2：先复位 false，node/tree 成功后再回 true
    let selectH2!: Promise<void>
    act(() => { selectH2 = result.current.selectHome(home2) })
    expect(result.current.state.nodesLoaded).toBe(false)
    await act(async () => { await selectH2 })
    expect(result.current.state.nodesLoaded).toBe(true)
    expect(result.current.state.nodes.length).toBeGreaterThan(0)
  })

  it('切换 workspace 后丢弃上一个 home 延迟返回的 agents/bindings 结果', async () => {
    const agentsH1 = deferred<unknown>()
    const agentsH2 = deferred<unknown>()
    const bindingsH1 = deferred<unknown>()
    const bindingsH2 = deferred<unknown>()
    invokeMock.mockImplementation((cmd: string, args?: { homeId?: string }) => {
      if (cmd === 'agents_list') return args?.homeId === 'h1' ? agentsH1.promise : agentsH2.promise
      if (cmd === 'bindings_get') return args?.homeId === 'h1' ? bindingsH1.promise : bindingsH2.promise
      return Promise.resolve({})
    })
    const { result } = await setupStore()
    const home1 = { homeId: 'h1', kind: 'workspace' as const, path: '/tmp/h1/.omt' }
    const home2 = { homeId: 'h2', kind: 'workspace' as const, path: '/tmp/h2/.omt' }

    let selectH1!: Promise<void>
    act(() => { selectH1 = result.current.selectHome(home1) })
    let selectH2!: Promise<void>
    act(() => { selectH2 = result.current.selectHome(home2) })

    await act(async () => {
      agentsH2.resolve({ agents: [makeAgent('agent-h2', 'exec-h2')], parseFailed: false })
      bindingsH2.resolve({ bindings: { 'T-2': 'agent-h2' }, parseFailed: true })
      await selectH2
    })
    expect(result.current.state.activeHome?.homeId).toBe('h2')
    expect(result.current.state.agents.map(agent => agent.id)).toEqual(['agent-h2'])
    expect(result.current.state.bindingsByHome.h2).toEqual({ 'T-2': 'agent-h2' })
    expect(result.current.state.bindingsParseFailed).toBe(true)

    await act(async () => {
      agentsH1.resolve({ agents: [makeAgent('agent-h1', 'exec-h1')], parseFailed: true })
      bindingsH1.resolve({ bindings: { 'T-1': 'agent-h1' }, parseFailed: false })
      await selectH1
    })
    expect(result.current.state.activeHome?.homeId).toBe('h2')
    expect(result.current.state.agents.map(agent => agent.id)).toEqual(['agent-h2'])
    expect(result.current.state.parseFailed).toBe(false)
    expect(result.current.state.bindingsByHome.h2).toEqual({ 'T-2': 'agent-h2' })
    expect(result.current.state.bindingsParseFailed).toBe(true)
  })
})

describe('U5 store: claimed 判定', () => {
  it('claimed 判定用 endsWith（嵌套 actor 命名空间，防前缀撞名）', async () => {
    const { claimedCountForExec } = await import('../src/store')
    const items = [
      { executorActor: 'mcp:4242/exec:exec-a' }, // 嵌套命名空间：命中
      { executorActor: 'mcp:9/exec:exec-ab' },   // 前缀撞名：不得计入
      { executorActor: 'exec:exec-a' },          // 裸 actor（无命名空间）：不命中
      { executorActor: 'exec-a' },
      { executorActor: 'cli:1' },
      {},
    ]
    expect(claimedCountForExec(items, 'exec-a')).toBe(1)
  })

  it('GitHub 单票只认完整 exec-gh ID', async () => {
    const { claimedCountForExec } = await import('../src/store')
    const execId = 'exec-gh-12ab34cd56ef12ab34cd56ef'
    const actors = [execId, execId + '0', 'mcp:9/exec:' + execId, 'other-' + execId]
    expect(claimedCountForExec(actors.map(executorActor => ({ executorActor })), execId)).toBe(1)
  })
})

// ── store：绑定清理 / 终止动作（错误呈现与防抖重拉契约）───────────────────

describe('U9/U5 store 动作：gcBindings / stopAgent / killOrphan', () => {
  const home = { homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' }

  beforeEach(() => {
    invokeMock.mockReset()
  })

  it('gcBindings：bindings_gc 成功后重拉绑定表更新 state', async () => {
    let bindings: Record<string, string> = { 'T-1': 'ghost', 'T-2': 'phantom' }
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'bindings_get') return { bindings, parseFailed: false }
      if (cmd === 'bindings_gc') {
        bindings = {}
        return {}
      }
      return {}
    })
    const { result } = await setupStore()
    await act(async () => { await result.current.selectHome(home) })
    expect(result.current.state.bindingsByHome['h1']).toEqual({ 'T-1': 'ghost', 'T-2': 'phantom' })
    await act(async () => { await result.current.gcBindings() })
    expect(result.current.state.bindingsByHome['h1']).toEqual({})
    expect(result.current.state.error).toBeNull()
  })

  it('gcBindings：bindings_gc reject（降级冻结）→ error 呈现且不重拉绑定表', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'bindings_get') return { bindings: { 'T-1': 'ghost' }, parseFailed: true }
      if (cmd === 'bindings_gc') return Promise.reject(new Error('agents.json 解析失败，GC 冻结'))
      return {}
    })
    const { result } = await setupStore()
    await act(async () => { await result.current.selectHome(home) })
    const callsBefore = invokeMock.mock.calls.filter(c => c[0] === 'bindings_get').length
    await act(async () => { await result.current.gcBindings() })
    // presentError 原样透传（非已知契约错误）
    expect(result.current.state.error).toContain('冻结')
    // 失败路径不重拉（重拉只会原样返回降级表）
    const callsAfter = invokeMock.mock.calls.filter(c => c[0] === 'bindings_get').length
    expect(callsAfter).toBe(callsBefore)
  })

  it('U10 resumeAgent：未做过知情确认 → 拒绝并引导；已确认 → 定向续跑参数齐备', async () => {
    let bag: Record<string, unknown> = { models: { omp: 'k3' } } // 无 approvalAck
    const execStartCalls: Array<Record<string, unknown>> = []
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'omt_call' && args?.method === 'ui/filters-get')
        return { filters: (args.params as { key: string }).key === 'tauri:harness' ? bag : {} }
      if (cmd === 'omt_call') return { node: {}, children: [], runs: [] }
      if (cmd === 'exec_start') {
        execStartCalls.push(args ?? {})
        return { execId: 'exec-new', agentId: 'agent-1', runId: 'run-1', warnings: [] }
      }
      return {}
    })
    const agent = makeAgent('agent-1', 'exec-old', {
      status: 'exited',
      attachment: 'none',
      lastSessionId: 'ses_prev',
    })
    // execs[0] 带 nodeId——makeAgent 的 makeExec 无 nodeId，手工补
    agent.execs[0].nodeId = 'T-9'
    const { result } = await setupStore()
    await act(async () => { await result.current.selectHome(home) })

    // 门 1：未确认 → 拒绝且不发 exec_start
    await expect(result.current.resumeAgent(agent)).rejects.toThrow(/知情确认/)
    expect(execStartCalls.length).toBe(0)

    // 门 2：已确认 → 定向续跑（agentId/resumeSession/记忆模型齐备）
    bag = { approvalAck: { omp: true }, models: { omp: 'k3' } }
    await act(async () => { await result.current.resumeAgent(agent) })
    expect(execStartCalls.length).toBe(1)
    expect(execStartCalls[0]).toMatchObject({
      agentId: 'agent-1',
      resumeSession: 'ses_prev',
      model: 'k3',
      harness: 'omp',
      nodeId: 'T-9',
    })
  })

  it('stopAgent：exec_stop reject → 错误经 presentError 进全局 error', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'exec_stop') return Promise.reject(new Error('CONFLICT: revision mismatch expected 3 got 5'))
      return {}
    })
    const { result } = await setupStore()
    await act(async () => { await result.current.stopAgent('exec-a') })
    expect(result.current.state.error).toContain('revision 冲突')
  })

  it('killOrphan：exec_kill_orphan 成功 → 防抖后 agents_list 重拉', async () => {
    vi.useFakeTimers()
    try {
      invokeMock.mockResolvedValue({})
      const { result } = await setupStore()
      await act(async () => { await result.current.selectHome(home) })
      const before = invokeMock.mock.calls.filter(c => c[0] === 'agents_list').length
      await act(async () => { await result.current.killOrphan('agent-o', 'exec-o') })
      expect(result.current.state.error).toBeNull()
      expect(invokeMock).toHaveBeenCalledWith('exec_kill_orphan', {
        homeId: 'h1',
        agentId: 'agent-o',
        execId: 'exec-o',
      })
      // 400ms 防抖（等 Rust 侧落盘收敛）到期才重拉
      act(() => { vi.advanceTimersByTime(500) })
      const after = invokeMock.mock.calls.filter(c => c[0] === 'agents_list').length
      expect(after).toBeGreaterThan(before)
    } finally {
      vi.useRealTimers()
    }
  })
})

// ── 纯函数：跟随判定 / 窗口切片 / 空闲判定 ────────────────────────────────

describe('U5 纯函数（TranscriptView 视口语义）', () => {
  it('shouldFollow：贴底/阈值内跟随，上滚解除', async () => {
    const { shouldFollow } = await import('../src/TranscriptView')
    // scrollHeight=1000 / clientHeight=500 → 最大 scrollTop=500
    expect(shouldFollow(500, 1000, 500)).toBe(true) // 贴底
    expect(shouldFollow(460, 1000, 500)).toBe(true) // 距底 40px（阈值内）
    expect(shouldFollow(459, 1000, 500)).toBe(false) // 距底 41px（出阈值）
    expect(shouldFollow(200, 1000, 500)).toBe(false)
  })

  it('visibleRange：视口 + overscan 切片且不越界', async () => {
    const { visibleRange } = await import('../src/TranscriptView')
    expect(visibleRange(0, 440, 100)).toEqual({ start: 0, end: 40 })
    expect(visibleRange(2200, 440, 100)).toEqual({ start: 90, end: 100 })
    expect(visibleRange(0, 440, 0)).toEqual({ start: 0, end: 0 })
  })

  // ── F-ACC-5 回归：多行文本曾撑破 22px 行高导致绝对定位行互相叠印 ──

  it('stripAnsi：剥 CSI/OSC 转义与裸控制符', async () => {
    const { stripAnsi } = await import('../src/TranscriptView')
    expect(stripAnsi('\u001b[91mError\u001b[0m')).toBe('Error')
    expect(stripAnsi('\u001b]0;title\u0007after')).toBe('after')
    expect(stripAnsi('a\u0007b\u0000c\u007f')).toBe('abc')
  })

  it('flattenEvents：多行 raw / \\r 重写展开为独立行，stderr 语义保留、key 唯一', async () => {
    const { flattenEvents } = await import('../src/TranscriptView')
    const lines = flattenEvents([
      raw('e', 1, 'a\nb\r\nc\rd'),
      raw('e', 2, '\u001b[91mboom\u001b[0m', 'stderr'),
    ])
    expect(lines.map((l) => [l.kind, l.text])).toEqual([
      ['out', 'a'], ['out', 'b'], ['out', 'c'], ['out', 'd'], ['err', 'boom'],
    ])
    expect(new Set(lines.map((l) => l.key)).size).toBe(lines.length)
  })

  it('flattenEvents：session_start 携带多行 prompt 时按行展开（不再撑破行高）', async () => {
    const { flattenEvents } = await import('../src/TranscriptView')
    const lines = flattenEvents([{
      execId: 'e', seq: 0, ts: '1', kind: 'session_start', harness: 'opencode',
      program: '/bin/opencode', args: ['--auto', 'You are executing…\nrule 1\nrule 2'],
      cwd: '/ws', pid: 7,
    }])
    expect(lines.length).toBe(3)
    expect(lines[0].text).toContain('▶ /bin/opencode')
    expect(lines.every((l) => l.kind === 'start')).toBe(true)
    expect(lines.every((l) => !l.text.includes('\n') && !l.text.includes('\r'))).toBe(true)
  })

  it('flattenEvents：U12 结构化事件（text/thinking/tool/usage/error）映射与截断', async () => {
    const { flattenEvents } = await import('../src/TranscriptView')
    const base = { execId: 'e', ts: '1' }
    const lines = flattenEvents([
      { ...base, seq: 1, kind: 'assistant_text', text: 'DONE' },
      { ...base, seq: 2, kind: 'assistant_thinking', text: 'step1\nstep2' },
      { ...base, seq: 3, kind: 'tool_call', name: 'bash', input: { command: 'echo hi' } },
      { ...base, seq: 4, kind: 'tool_result', summary: 'hi', isError: true },
      { ...base, seq: 5, kind: 'usage', tokens: 17137, cost: 0.0209 },
      { ...base, seq: 6, kind: 'error', message: 'boom' },
    ])
    expect(lines.map(l => [l.kind, l.text])).toEqual([
      ['out', 'DONE'],
      ['think', 'step1'],
      ['think', 'step2'],
      ['tool', '⚙ bash {"command":"echo hi"}'],
      ['toolres', '↳ hi'],
      ['usage', '⚡ · 17,137 tok · $0.0209'],
      ['err', '⚠ boom'],
    ])
    expect(lines[4].toolError).toBe(true)
    // 超长 tool input 截断为单行
    const long = flattenEvents([
      { ...base, seq: 7, kind: 'tool_call', name: 'write', input: { body: 'x'.repeat(400) } },
    ])
    expect(long[0].text.length).toBeLessThanOrEqual(212)
  })

  it('flattenEvents：exit 行携带 failed 标记与结构化文本', async () => {
    const { flattenEvents } = await import('../src/TranscriptView')
    const lines = flattenEvents([exitEvent('e', 'failed')])
    expect(lines).toEqual([
      { key: 'exit-999-0', kind: 'exit', failed: true, text: '■ failed · code 1 · 0.0s' },
    ])
  })

  it('isIdle：live 且距最后事件超阈值判空闲', async () => {
    const { isIdle } = await import('../src/TranscriptView')
    expect(isIdle(undefined, 999_999)).toBe(false)
    expect(isIdle(1000, 61_001)).toBe(true) // 60001ms > 阈值
    expect(isIdle(1000, 61_000)).toBe(false) // 恰在阈值上不计
  })
})

// ── TranscriptView：跟随 / pill / 行渲染 ──────────────────────────────────

describe('U5 TranscriptView 自动跟随', () => {
  it('上滚后新事件不抢滚动位、pill 计数递增；点击回贴底并恢复跟随', async () => {
    const { TranscriptView } = await import('../src/TranscriptView')
    const events0 = Array.from({ length: 50 }, (_, i) => raw('exec-a', i, `line-${i}`))
    const agent = makeAgent('agent-a', 'exec-a')
    const { rerender } = render(<TranscriptView agent={agent} events={events0} />)
    fireEvent.click(screen.getByRole('button', { name: 'Raw' }))
    const scrollEl = document.querySelector('.t-scroll') as HTMLElement
    expect(scrollEl).toBeTruthy()
    // jsdom 无布局：覆写该实例的滚动度量（getter/setter 捕获赋值）
    let scrollTop = 0
    Object.defineProperty(scrollEl, 'scrollTop', { get: () => scrollTop, set: (v: number) => { scrollTop = v }, configurable: true })
    Object.defineProperty(scrollEl, 'clientHeight', { value: 500, configurable: true })
    Object.defineProperty(scrollEl, 'scrollHeight', { value: 1000, configurable: true })
    // 初始挂载时 jsdom 度量尚未注入（scrollHeight=0）——覆写后以新数组
    // rerender 触发贴底效果
    rerender(<TranscriptView agent={agent} events={[...events0]} />)
    expect(scrollTop).toBe(1000)
    // 模拟上滚 → 解除跟随
    act(() => {
      scrollTop = 300
      fireEvent.scroll(scrollEl)
    })
    // 新事件到达：不抢滚动位，pill 出现且计数递增
    const events1 = [...events0, raw('exec-a', 50, 'line-50'), raw('exec-a', 51, 'line-51')]
    rerender(<TranscriptView agent={agent} events={events1} />)
    expect(scrollTop).toBe(300)
    expect(screen.getByText('回到最新 (2)')).toBeTruthy()
    // 点击 pill → 回贴底 + 恢复跟随 + pill 消失
    fireEvent.click(screen.getByText(/回到最新/))
    expect(scrollTop).toBe(1000)
    expect(screen.queryByText(/回到最新/)).toBeNull()
  })

  it('U10 一键续跑：空闲 agent 渲染「继续执行」，点击回调；live 不渲染', async () => {
    const { TranscriptView } = await import('../src/TranscriptView')
    const idle = makeAgent('agent-r', 'exec-r', { status: 'exited', attachment: 'none', lastSessionId: 'ses_x' })
    const { rerender } = render(
      <TranscriptView agent={idle} events={[]} onResumeAgent={() => Promise.resolve()} />,
    )
    const btn = screen.getByRole('button', { name: '继续执行' })
    expect(btn.getAttribute('title')).toContain('续跑上次会话')
    fireEvent.click(btn) // 回调型 prop——不抛错即通过（行为断言在面板层）
    const live = makeAgent('agent-r2', 'exec-r2', { status: 'running' })
    rerender(<TranscriptView agent={live} events={[]} onResumeAgent={() => Promise.resolve()} />)
    expect(screen.queryByRole('button', { name: '继续执行' })).toBeNull()
  })

  it('U14：底部信任门弹窗——待确认项渲染 + 确认/打回动作与刷新', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    let detail: Record<string, unknown> = {
      run: { id: 'RUN-G', status: 'running' },
      items: [
        { nodeId: 'T-G', state: 'awaiting_confirmation', attempts: 1, title: 'Gate' },
      ],
    }
    const calls: Array<{ method: string; params: Record<string, unknown> }> = []
    invokeMock.mockImplementation(async (_cmd: string, args?: { method: string; params: Record<string, unknown> }) => {
      if (args?.method === 'run/get') return detail
      if (args) calls.push(args)
      if (args?.method === 'run/report') {
        detail = { run: { id: 'RUN-G', status: 'running' }, items: [{ nodeId: 'T-G', state: 'done', attempts: 1 }] }
        return {}
      }
      if (args?.method === 'node/update') {
        detail = { run: { id: 'RUN-G', status: 'running' }, items: [{ nodeId: 'T-G', state: 'interrupted', attempts: 1 }] }
        return {}
      }
      return {}
    })
    const agent = makeAgent('agent-g', 'exec-g', { status: 'exited' })
    agent.execs[0].runId = 'RUN-G'
    // fetchRun 是面板的数据源（读实时可变的 detail——动作后刷新拿新状态）
    renderPanel({ agents: [agent], fetchRun: async () => detail as never })
    // 弹窗出现且含待确认项
    const dialog = await waitFor(() => screen.getByRole('alertdialog'))
    expect(dialog.textContent).toContain('1 项完成待人工确认')
    expect(dialog.textContent).toContain('T-G')
    // 确认 → run/report done + 弹窗消失（刷新后无待确认项）
    fireEvent.click(within(dialog).getByRole('button', { name: '确认' }))
    await waitFor(() => {
      const call = calls.find(c => c.method === 'run/report')
      expect(call?.params).toMatchObject({ runId: 'RUN-G', nodeId: 'T-G', outcome: 'done' })
    })
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
  })

  it('U14 兜底扫描：外部执行者触发的待确认 run（无 agent 记录）弹窗仍出现', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    invokeMock.mockImplementation(async (_cmd: string, args?: { method: string; params?: { runId?: string } }) => {
      if (args?.method === 'run/list')
        return { runs: [{ runId: 'RUN-EXT', status: 'running' }, { runId: 'RUN-OLD', status: 'completed' }] }
      if (args?.method === 'run/get' && args.params?.runId === 'RUN-EXT')
        return {
          run: { id: 'RUN-EXT', status: 'running' },
          items: [{ nodeId: 'T-EXT', state: 'awaiting_confirmation', attempts: 1, title: '外部' }],
        }
      return { run: { id: 'X', status: 'completed' }, items: [] }
    })
    // 空列表表面板：仅兜底扫描发现（fetchRun 按 runId 路由到同一 mock 数据）
    const route = async (_cmd: string, args?: { method: string; params?: { runId?: string } }) => {
      if (args?.method === 'run/get' && args.params?.runId === 'RUN-EXT')
        return {
          run: { id: 'RUN-EXT', status: 'running' },
          items: [{ nodeId: 'T-EXT', state: 'awaiting_confirmation', attempts: 1, title: '外部' }],
        }
      return { run: { id: 'X', status: 'completed' }, items: [] }
    }
    renderPanel({ agents: [], fetchRun: (runId: string) => route('omt_call', { method: 'run/get', params: { runId } }) as never })
    const dialog = await waitFor(() => screen.getByRole('alertdialog'))
    expect(dialog.textContent).toContain('T-EXT')
  })

  it('U-VIEW groupTurns：轮次边界/摘要计数/用量挂轮尾/raw JSON 收纳', async () => {
    const { groupTurns } = await import('../src/TranscriptView')
    const base = { execId: 'e', ts: '1000' }
    const turns = groupTurns([
      { ...base, seq: 1, ts: '1000', kind: 'assistant_thinking' as const, text: 'plan' },
      { ...base, seq: 2, ts: '1500', kind: 'tool_call' as const, name: 'bash', input: { command: 'echo hi' } },
      { ...base, seq: 3, ts: '2000', kind: 'tool_result' as const, summary: 'hi', isError: false },
      { ...base, seq: 4, ts: '2500', kind: 'assistant_text' as const, text: 'answer-1' },
      { ...base, seq: 5, ts: '3000', kind: 'usage' as const, tokens: 100, cost: 0.01 },
      { ...base, seq: 6, ts: '3500', kind: 'assistant_text' as const, text: 'answer-2' },
    ])
    // 轮边界：answer-1 结束第一轮（usage 归第一轮），answer-2 独立一轮
    expect(turns.length).toBe(2)
    expect(turns[0].thinkingCount).toBe(1)
    expect(turns[0].toolCount).toBe(1)
    expect(turns[0].durationMs).toBe(2000) // 1000 → 3000（usage 在回答后到达，归本轮）
    expect(turns[0].usage).toEqual({ tokens: 100, cost: 0.01 })
    expect(turns[0].answered).toBe(true)
    // 工具配对
    const tool = turns[0].entries.find(e => e.kind === 'tool') as { kind: 'string' } as never as { summary: string }
    expect(tool.summary).toBe('hi')
    // 第二轮：无过程无用量
    expect(turns[1].toolCount).toBe(0)
    expect(turns[1].usage).toBeNull()
    expect(turns[1].durationMs).toBe(0)
  })

  it('F-TERM-155：接管结束后默认显示 worker 的 transcript，可切换到接管会话', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    // 同一 agent：worker 的 headless exec（有产出）+ 已结束的 takeover exec（latest）
    const workerEvents = [raw('exec-w', 1, 'WORKER-OUTPUT')]
    const agent = makeAgent('a-tk2', 'exec-tk2', {
      status: 'exited',
      attachment: 'none',
      execs: [
        { ...makeExec('exec-w'), mode: 'headless' as const },
        { ...makeExec('exec-tk2'), mode: 'interactive' as const, role: 'takeover' as const },
      ],
      lastExecId: 'exec-tk2',
    })
    const base = await basePanelProps()
    render(
      <AgentsPanel
        {...base}
        agents={[agent]}
        selectedAgentId="a-tk2"
        eventsOf={execId => (execId === 'exec-w' ? workerEvents : [])}
      />,
    )
    // 默认：worker 的 transcript（修复前只有接管 exec 的两行 argv/exit）
    expect(screen.getByText('WORKER-OUTPUT')).toBeTruthy()
    // 切换入口在场；点开后显示接管会话（worker 内容退场）
    fireEvent.click(screen.getByRole('button', { name: /接管会话/ }))
    await waitFor(() => expect(screen.queryByText('WORKER-OUTPUT')).toBeNull())
    // 切回 worker
    fireEvent.click(screen.getByRole('button', { name: /执行记录/ }))
    await waitFor(() => expect(screen.getByText('WORKER-OUTPUT')).toBeTruthy())
  })

  it('历史执行不显示当前执行的运行、空闲或终止控件，切回最新执行才可终止', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const agent = makeAgent('history', 'exec-new', {
      execs: [
        { ...makeExec('exec-old'), failureDetail: '旧执行失败' },
        makeExec('exec-new', 'RUN-1'),
      ],
    })
    const onStopAgent = vi.fn()
    const base = await basePanelProps()
    const { container } = render(
      <AgentsPanel
        {...base}
        agents={[agent]}
        selectedAgentId={agent.id}
        eventsOf={id => [raw(id, 1, `output-${id}`)]}
        fetchRun={async () => runDetail([{ state: 'awaiting_confirmation' }])}
        onStopAgent={onStopAgent}
      />,
    )
    const transcript = () => within(container.querySelector<HTMLElement>('.transcript-view')!)
    expect(await transcript().findByText(/项完成待人工确认/)).toBeTruthy()
    expect(transcript().getByText(/运行中…/)).toBeTruthy()
    fireEvent.click(transcript().getByTitle('exec-old'))
    expect(transcript().getByText('output-exec-old')).toBeTruthy()
    expect(transcript().getByText('历史记录')).toBeTruthy()
    expect(transcript().getByText('旧执行失败')).toBeTruthy()
    expect(transcript().queryByText(/运行中…|长时间无输出|项完成待人工确认|^running$/)).toBeNull()
    expect(transcript().queryByRole('button', { name: /终止|继续执行|删除/ })).toBeNull()
    fireEvent.click(transcript().getByTitle('exec-new'))
    expect(transcript().queryByText('旧执行失败')).toBeNull()
    fireEvent.click(transcript().getByRole('button', { name: '终止' }))
    fireEvent.click(transcript().getByRole('button', { name: '确认终止' }))
    expect(onStopAgent).toHaveBeenCalledExactlyOnceWith('exec-new')
  })

  it('失败详情只属于当前查看的执行，缺失时不借用其他执行的详情', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const agent = makeAgent('failed', 'failed-new', {
      status: 'failed',
      attachment: 'none',
      execs: [
        { ...makeExec('failed-old'), failureDetail: '旧错误' },
        { ...makeExec('failed-new'), nodeId: 'T-1' },
      ],
    })
    const base = await basePanelProps()
    const { container } = render(<AgentsPanel {...base} agents={[agent]} selectedAgentId={agent.id} />)
    const transcript = () => within(container.querySelector<HTMLElement>('.transcript-view')!)
    expect(transcript().queryByRole('alert')).toBeNull()
    expect(transcript().getByRole('button', { name: '继续执行' })).toBeTruthy()
    fireEvent.click(transcript().getByTitle('failed-old'))
    expect(transcript().getByRole('alert').textContent).toBe('旧错误')
    expect(transcript().queryByRole('button', { name: /继续执行|删除/ })).toBeNull()
  })

  it('F-TERM-150：跨工作区行显示目标工作区名——在列表用名字、不在列表用短标注，不挤行名', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const master = makeAgent('a-m6', 'exec-m6')
    const cross = makeAgent('a-x6', 'exec-x6', {
      parent: { homeId: 'h_here', agentId: 'a-m6' },
      execs: [makeExec('exec-x6', 'RUN-6')],
    })
    const base = await basePanelProps()
    // ws2 在图标栏（有名字）；另一个跨工作区子 agent 的 home 不在列表
    const cross2 = makeAgent('a-x7', 'exec-x7', {
      parent: { homeId: 'h_here', agentId: 'a-m6' },
      execs: [makeExec('exec-x7', 'RUN-7')],
    })
    render(
      <AgentsPanel
        {...base}
        homeId="h_here"
        agents={[master]}
        crossHomeChildren={[
          { homeId: 'h_ws2', agent: cross },
          { homeId: 'h_gone', agent: cross2 },
        ]}
        knownHomeIds={['h_here', 'h_ws2']}
        knownWorkspaces={[
          { homeId: 'h_here', name: 'ws' },
          { homeId: 'h_ws2', name: 'ws2' },
        ]}
      />,
    )
    // 在列表的 home：标注带工作区名（不再只有「跨工作区」）
    expect(screen.getByText('跨工作区·ws2')).toBeTruthy()
    // 不在列表：短标注（不再把行名挤成 A…）
    expect(screen.getByText('跨工作区·未在列表')).toBeTruthy()
    expect(screen.queryByText('跨工作区·工作区不在列表中')).toBeNull()
    // 行名旁带工作区名（与本地同名 agent 区分）
    const row = screen.getByText('Agent a-x6').closest('.agent-row') as HTMLElement
    expect(within(row).getByText('@ws2')).toBeTruthy()
  })

  it('F-TERM-175：同一 agent 续跑的多个 exec 都计入——全部 exec 认领项求和，别的 agent 仍不计入', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    // 同一 agent 在同一 run 上两次 exec：第一次完成 2 项，续跑（第二个
    // exec）完成 1 项——行内应显示「完成 3」（该 agent 的合计）；只看最新
    // exec 的口径（F-TERM-170 初版）会丢掉前两次
    const resumed = makeAgent('a-resume', 'exec-r2', {
      status: 'exited',
      attachment: 'none',
      execs: [
        makeExec('exec-r1', 'RUN-9'),
        makeExec('exec-r2', 'RUN-9'),
      ],
      lastExecId: 'exec-r2',
    })
    // 另一个 agent 也在该 run 完成过一项——不得计入 resumed 的行
    const other = makeAgent('a-other', 'exec-o9', {
      status: 'exited',
      attachment: 'none',
      execs: [makeExec('exec-o9', 'RUN-9')],
    })
    const fetchRun = vi.fn(async () => runDetail([
      { state: 'done', executorActor: 'mcp:9/exec:exec-r1' },
      { state: 'done', executorActor: 'mcp:9/exec:exec-r1' },
      { state: 'done', executorActor: 'mcp:9/exec:exec-r2' },
      { state: 'done', executorActor: 'mcp:9/exec:exec-o9' },
    ]) as never)
    const base = await basePanelProps()
    render(<AgentsPanel {...base} fetchRun={fetchRun} agents={[resumed, other]} />)
    await act(async () => { await Promise.resolve() })
    const resumedRow = screen.getByText('Agent a-resume').closest('.agent-row') as HTMLElement
    // 该 agent 两次 exec 合计完成 3（exec-r1×2 + exec-r2×1）；修复前只计
    // 最新 exec（完成 1），更早的口径（run 级）会把 a-other 的也算进来
    expect(within(resumedRow).getByText(/完成 3 \/ 失败 0/)).toBeTruthy()
    const otherRow = screen.getByText('Agent a-other').closest('.agent-row') as HTMLElement
    expect(within(otherRow).getByText(/完成 1 \/ 失败 0/)).toBeTruthy()
  })

  it('F-TERM-176：回载按实际显示的 exec 触发——接管结束后默认为 worker 记录回载历史', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    // worker 事件初始为空（重启应用后的形态）——退出接管后默认显示 worker
    // 的执行记录，历史回载必须按 worker 的 execId 触发，而不是 latest 的
    // 接管 exec
    const agent = makeAgent('a-176', 'exec-t176', {
      status: 'exited',
      attachment: 'none',
      execs: [
        { ...makeExec('exec-w176'), mode: 'headless' as const },
        { ...makeExec('exec-t176'), mode: 'interactive' as const, role: 'takeover' as const },
      ],
      lastExecId: 'exec-t176',
    })
    const base = await basePanelProps()
    const loadHistoryTail = vi.fn()
    render(
      <AgentsPanel
        {...base}
        agents={[agent]}
        selectedAgentId="a-176"
        eventsOf={() => []}
        loadHistoryTail={loadHistoryTail}
      />,
    )
    // 默认显示 worker 的执行记录 → 为 exec-w176 回载（修复前固定用
    // latestExecOf 的 exec-t176）
    await waitFor(() =>
      expect(loadHistoryTail).toHaveBeenCalledWith('exec-w176', 'h1'))
    // 切换到接管会话 → 为该 exec 回载
    fireEvent.click(screen.getByRole('button', { name: /接管会话/ }))
    await waitFor(() =>
      expect(loadHistoryTail).toHaveBeenCalledWith('exec-t176', 'h1'))
  })

  it('F-TERM-179：跨工作区子 agent 停止中——清扫在 crossHomeChildren 里找 owner，5s 清扫不清标记', async () => {
    vi.useFakeTimers()
    try {
      // 该 exec 的 agent 不在 state.agents（跨工作区子 agent），在
      // crossHomeChildren 且仍 running——旧实现只在 agents 里找 owner，
      // 5s 清扫把「停止中」当已结束清掉
      const crossRunning = makeAgent('a-x179', 'exec-x179', {
        status: 'running',
        parent: { homeId: 'h1', agentId: 'a-any' },
      })
      invokeMock.mockImplementation((cmd: string) => {
        if (cmd === 'exec_stop') return Promise.resolve({})
        if (cmd === 'agents_list') {
          return Promise.resolve({ agents: [], agentSeq: 1, parseFailed: false })
        }
        if (cmd === 'omt_call') return Promise.resolve({ crossHomeChildren: [] })
        return Promise.resolve({})
      })
      const { useTreeStore } = await import('../src/store')
      const { renderHook } = await import('@testing-library/react')
      const { result } = renderHook(() => useTreeStore())
      await act(async () => {
        await result.current.selectHome({ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' })
      })
      // 注入跨工作区子 agent（refreshAgents 的 crossHomeChildren 投影路径）
      invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
        if (cmd === 'agents_list') {
          return Promise.resolve({
            agents: [],
            crossHomeChildren: [{ homeId: 'h_far', agent: crossRunning }],
            agentSeq: 2,
            parseFailed: false,
          })
        }
        if (cmd === 'exec_stop') return Promise.resolve({})
        return Promise.resolve({})
      })
      await act(async () => { await result.current.refreshAgents() })
      let stopping!: Promise<void>
      act(() => { stopping = result.current.stopAgent('exec-x179') })
      await act(async () => { await stopping })
      expect(result.current.state.stoppingExecs).toEqual(['exec-x179'])
      // 5s 清扫 ×2：owner 在 crossHomeChildren 且 running → 标记保留
      await act(async () => { await vi.advanceTimersByTimeAsync(10_000) })
      expect(result.current.state.stoppingExecs, '跨工作区 running 的停止标记不得被清').toEqual(['exec-x179'])
      // crossHomeChildren 报告它已退出（回流）→ 清除
      const crossDone = makeAgent('a-x179', 'exec-x179', {
        status: 'exited',
        attachment: 'none',
        parent: { homeId: 'h1', agentId: 'a-any' },
      })
      invokeMock.mockImplementation((cmd: string) => {
        if (cmd === 'agents_list') {
          return Promise.resolve({
            agents: [],
            crossHomeChildren: [{ homeId: 'h_far', agent: crossDone }],
            agentSeq: 3,
            parseFailed: false,
          })
        }
        return Promise.resolve({})
      })
      await act(async () => { await result.current.refreshAgents() })
      expect(result.current.state.stoppingExecs).toEqual([])
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-180：面板走终端分支（未结束的交互 exec）时不显示切换条', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    // 恢复过的主 agent：两个交互 exec（首个 + 恢复），最新仍是终端——面板
    // 固定渲染 TerminalPane，切换条是失效按钮（点了高亮切过去，面板不变）
    const master = makeAgent('a-180', 'exec-180b', {
      status: 'running',
      execs: [
        { ...makeExec('exec-180a'), mode: 'interactive' as const, role: 'master' as const },
        { ...makeExec('exec-180b'), mode: 'interactive' as const, role: 'master' as const },
      ],
      lastExecId: 'exec-180b',
    })
    const base = await basePanelProps()
    render(
      <AgentsPanel
        {...base}
        agents={[master]}
        selectedAgentId="a-180"
        terminalSessions={{ 'exec-180b': { execId: 'exec-180b', agentId: 'a-180', conn: 'attached' } }}
      />,
    )
    expect(document.querySelector('.terminal-pane')).toBeTruthy()
    expect(screen.queryByRole('button', { name: /终端会话/ }), '终端分支不得显示切换条').toBeNull()
    // 对照：takeover 结束（transcript 分支）时切换条在场
    const tkEnded = makeAgent('a-180t', 'exec-180t', {
      status: 'exited',
      attachment: 'none',
      execs: [
        { ...makeExec('exec-180w'), mode: 'headless' as const },
        { ...makeExec('exec-180t'), mode: 'interactive' as const, role: 'takeover' as const },
      ],
      lastExecId: 'exec-180t',
    })
    cleanup()
    render(
      <AgentsPanel {...base} agents={[tkEnded]} selectedAgentId="a-180t" eventsOf={() => []} />,
    )
    expect(screen.getByRole('button', { name: /接管会话/ })).toBeTruthy()
  })

  it('§117：切换 exec 时头部结构不变——切换条和发起方都在 t-header 内', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const agent = makeAgent('a-117', 'exec-117t', {
      status: 'exited',
      attachment: 'none',
      execs: [
        { ...makeExec('exec-117w'), mode: 'headless' as const, launchedBy: 'mcp' as const },
        { ...makeExec('exec-117t'), mode: 'interactive' as const, role: 'takeover' as const },
      ],
      lastExecId: 'exec-117t',
    })
    const base = await basePanelProps()
    render(<AgentsPanel {...base} agents={[agent]} selectedAgentId="a-117" eventsOf={() => []} />)
    // 默认显示 worker：有发起方，且在身份行的文字槽里，不独占一行
    expect(document.querySelector('.t-header-main .origin-chip')).toBeTruthy()
    expect(document.querySelector('.agents-transcript > .origin-chip')).toBeNull()
    expect(document.querySelector('.t-header-tools .exec-switch')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: /接管会话/ }))
    // 接管 exec 没有发起方：标注消失，两行结构不变
    await waitFor(() => expect(document.querySelector('.origin-chip')).toBeNull())
    expect(document.querySelector('.t-header-tools .exec-switch')).toBeTruthy()
    expect(document.querySelectorAll('.t-header > div')).toHaveLength(2)
  })

  it('F-TERM-179：owner 完全不在列表（切走工作区）——保留到 TTL 兜底清除', async () => {
    vi.useFakeTimers()
    try {
      invokeMock.mockImplementation((cmd: string) => {
        if (cmd === 'exec_stop') return Promise.resolve({})
        if (cmd === 'agents_list') {
          return Promise.resolve({ agents: [], agentSeq: 1, parseFailed: false })
        }
        return Promise.resolve({})
      })
      const { useTreeStore } = await import('../src/store')
      const { renderHook } = await import('@testing-library/react')
      const { result } = renderHook(() => useTreeStore())
      await act(async () => {
        await result.current.selectHome({ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' })
      })
      let stopping!: Promise<void>
      act(() => { stopping = result.current.stopAgent('exec-gone-179') })
      await act(async () => { await stopping })
      // 谁都不认识它（切走工作区后的形态）——不得当作已结束立刻清，
      // 保留到 TTL（防它其实还在停止）
      await act(async () => { await vi.advanceTimersByTimeAsync(10_000) })
      expect(result.current.state.stoppingExecs).toEqual(['exec-gone-179'], '无 owner 时保留到 TTL')
      await act(async () => { await vi.advanceTimersByTimeAsync(31_000) })
      expect(result.current.state.stoppingExecs).toEqual([], 'TTL 兜底清除')
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-174：选中行的重连显示「重连中」（面板真实断线形态），未选中行才显示「后台运行」', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const master = makeAgent('a-174', 'exec-174', { status: 'running' })
    master.execs[0].mode = 'interactive'
    master.execs[0].role = 'master'
    const base = await basePanelProps()
    // 选中 + TerminalPane 写入 conn: 'reconnecting'（真实断线/手动重连的
    // 形态）——选中行必须与面板一致显示「重连中」（R28），不得显示
    // 「后台运行」；未选中行才是「后台运行」
    const { rerender } = render(
      <AgentsPanel
        {...base}
        agents={[master]}
        selectedAgentId="a-174"
        terminalSessions={{ 'exec-174': { execId: 'exec-174', agentId: 'a-174', conn: 'reconnecting' } }}
      />,
    )
    expect(screen.getByText('重连中')).toBeTruthy()
    expect(screen.queryByText('后台运行')).toBeNull()
    // 取消选中（看别的 agent / 空选）——同一条目回到「后台运行」
    rerender(
      <AgentsPanel
        {...base}
        agents={[master]}
        selectedAgentId={null}
        terminalSessions={{ 'exec-174': { execId: 'exec-174', agentId: 'a-174', conn: 'reconnecting' } }}
      />,
    )
    expect(screen.getByText('后台运行')).toBeTruthy()
    expect(screen.queryByText('重连中')).toBeNull()
  })

  it('F-TERM-170：行内统计只计本 exec 认领的项——失败行不显示后来者完成的统计', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    // 同一 run：Agent A 模型报错、什么都没认领；Agent B 复用该 run 认领并完成
    const loser = makeAgent('a-loser', 'exec-loser', {
      status: 'failed',
      attachment: 'none',
      execs: [{ ...makeExec('exec-loser', 'RUN-8'), failureDetail: 'model error' }],
    })
    const winner = makeAgent('a-winner', 'exec-winner', {
      status: 'exited',
      attachment: 'none',
      execs: [makeExec('exec-winner', 'RUN-8')],
    })
    const fetchRun = vi.fn(async () => runDetail([
      { state: 'done', executorActor: 'mcp:9/exec:exec-winner' },
    ]) as never)
    const base = await basePanelProps()
    render(
      <AgentsPanel
        {...base}
        fetchRun={fetchRun}
        agents={[loser, winner]}
      />,
    )
    await act(async () => { await Promise.resolve() })
    const loserRow = screen.getByText('Agent a-loser').closest('.agent-row') as HTMLElement
    const winnerRow = screen.getByText('Agent a-winner').closest('.agent-row') as HTMLElement
    // 失败行：run 由别人完成——不得把「完成 1」记到它头上（修复前显示）
    expect(within(loserRow).getByText(/完成 0 \/ 失败 0/)).toBeTruthy()
    expect(within(loserRow).queryByText(/完成 1/)).toBeNull()
    // 完成者照常显示自己的统计（F-TERM-147 不回退）
    expect(within(winnerRow).getByText(/完成 1 \/ 失败 0/)).toBeTruthy()
  })

  it('F-TERM-169：选中的失败 agent 在详情面板显示完整 failureDetail（不截断）', async () => {
    const { TranscriptView } = await import('../src/TranscriptView')
    const long = 'OpenAI API error (400): The model `gpt-nope` does not exist or you do not have access to it — invalid_request_error, model_not_found. 再来一点中文内容确保超过行内截断宽度：请换一个可用模型后重新派发。'
    const failed = makeAgent('a-f169', 'exec-f169', {
      status: 'failed',
      attachment: 'none',
      execs: [{ ...makeExec('exec-f169'), failureDetail: long }],
    })
    render(<TranscriptView agent={failed} events={[]} />)
    // 详情面板出现完整错误（行内单行截断 + title 悬停保持不变）
    const detail = screen.getByText(long)
    expect(detail).toBeTruthy()
    expect(detail.className).toContain('t-failure-detail')
  })

  it('F-TERM-201：并行两个工具按 toolId 配对——正序与乱序结果都不错位', async () => {
    const { groupTurns } = await import('../src/TranscriptView')
    const base = { execId: 'e-f201', ts: '1' }
    const toolA = { ...base, seq: 1, kind: 'tool_call' as const, name: 'A', input: {}, toolId: 'tu-A' }
    const toolB = { ...base, seq: 2, kind: 'tool_call' as const, name: 'B', input: {}, toolId: 'tu-B' }
    const resA = { ...base, seq: 3, kind: 'tool_result' as const, summary: 'A-out', isError: false, toolId: 'tu-A' }
    const resB = { ...base, seq: 4, kind: 'tool_result' as const, summary: 'B-out', isError: true, toolId: 'tu-B' }
    const answer = { ...base, seq: 5, kind: 'assistant_text' as const, text: 'done' }
    // 正序
    const inOrder = groupTurns([toolA, toolB, resA, resB, answer])
    const toolsIn = inOrder[0].entries.filter(e => e.kind === 'tool') as Array<{ name: string; summary: string; isError: boolean }>
    expect(toolsIn.find(t => t.name === 'A')).toMatchObject({ summary: 'A-out', isError: false })
    expect(toolsIn.find(t => t.name === 'B')).toMatchObject({ summary: 'B-out', isError: true })
    // 乱序：B 的结果先回
    const outOfOrder = groupTurns([toolA, toolB, resB, resA, answer])
    const toolsOut = outOfOrder[0].entries.filter(e => e.kind === 'tool') as Array<{ name: string; summary: string; isError: boolean }>
    expect(toolsOut.find(t => t.name === 'A')).toMatchObject({ summary: 'A-out', isError: false }, 'A 的结果配回 A')
    expect(toolsOut.find(t => t.name === 'B')).toMatchObject({ summary: 'B-out', isError: true }, 'B 的结果配回 B')
  })

  it('F-TERM-201：无 toolId 时保留按顺序配对的既有行为', async () => {
    const { groupTurns } = await import('../src/TranscriptView')
    const base = { execId: 'e-f201b', ts: '1' }
    const events = [
      { ...base, seq: 1, kind: 'tool_call' as const, name: 'A', input: {} },
      { ...base, seq: 2, kind: 'tool_call' as const, name: 'B', input: {} },
      { ...base, seq: 3, kind: 'tool_result' as const, summary: 'only-out', isError: false },
      { ...base, seq: 4, kind: 'assistant_text' as const, text: 'done' },
    ]
    const turns = groupTurns(events)
    const tools = turns[0].entries.filter(e => e.kind === 'tool') as Array<{ name: string; summary: string; pendingResult?: boolean }>
    expect(tools.find(t => t.name === 'B')).toMatchObject({ summary: 'only-out' }, '无 ID：配到最后一个待结果工具')
    expect(tools.find(t => t.name === 'A')?.pendingResult).toBe(true)
  })

  it('F-TERM-208：文本封口后回到的乱序结果仍按 ID 配回已封口轮的工具', async () => {
    const { groupTurns } = await import('../src/TranscriptView')
    const base = { execId: 'e-f208', ts: '1' }
    const events = [
      { ...base, seq: 1, kind: 'tool_call' as const, name: 'A', input: {}, toolId: 'tu-A' },
      // 文本回答封口第一轮；B 开新轮
      { ...base, seq: 2, kind: 'assistant_text' as const, text: 'mid answer' },
      { ...base, seq: 3, kind: 'tool_call' as const, name: 'B', input: {}, toolId: 'tu-B' },
      // 乱序：B 的结果先回（当前轮配对），A 的结果后回——A 在已封口轮
      { ...base, seq: 4, kind: 'tool_result' as const, summary: 'B-out', isError: false, toolId: 'tu-B' },
      { ...base, seq: 5, kind: 'tool_result' as const, summary: 'A-out', isError: false, toolId: 'tu-A' },
    ]
    const turns = groupTurns(events)
    const toolOf = (name: string) =>
      turns.flatMap(t => t.entries).find(e => e.kind === 'tool' && e.name === name) as
        { name: string; summary: string; pendingResult?: boolean }
    expect(toolOf('A'), 'A 的结果配回已封口轮的 A').toMatchObject({ summary: 'A-out', pendingResult: false })
    expect(toolOf('B')).toMatchObject({ summary: 'B-out', pendingResult: false })
    const raws = turns.flatMap(t => t.entries).filter(e => e.kind === 'raw')
    expect(raws.length, '两个结果都配对，不产生 raw 行').toBe(0)
  })

  it('F-TERM-208：子 agent 先写文本再调工具——Agent 工具的结果跨封口轮配回', async () => {
    const { groupTurns } = await import('../src/TranscriptView')
    const base = { execId: 'e-f208b', ts: '1' }
    const events = [
      // 父流内联的 Agent（Task）工具调用
      { ...base, seq: 1, kind: 'tool_call' as const, name: 'Agent', input: {}, toolId: 'tu-AG' },
      // 子 agent 内联输出：先文本（封口 Agent 所在轮），再它自己的工具
      { ...base, seq: 2, kind: 'assistant_text' as const, text: 'child text' },
      { ...base, seq: 3, kind: 'tool_call' as const, name: 'child-tool', input: {}, toolId: 'tu-CH' },
      // 父工具的结果最后才回
      { ...base, seq: 4, kind: 'tool_result' as const, summary: 'agent done', isError: false, toolId: 'tu-AG' },
    ]
    const turns = groupTurns(events)
    const toolOf = (name: string) =>
      turns.flatMap(t => t.entries).find(e => e.kind === 'tool' && e.name === name) as
        { name: string; summary: string; pendingResult?: boolean }
    expect(toolOf('Agent'), 'Agent 的结果配回封口轮里的 Agent').toMatchObject({ summary: 'agent done', pendingResult: false })
    expect(toolOf('child-tool')?.pendingResult, '子工具未被误配').toBe(true)
    expect(turns.flatMap(t => t.entries).filter(e => e.kind === 'raw').length).toBe(0)
  })

  it('F-TERM-207(2)：toolId 配不上时不回退顺序配对，独立 raw 呈现', async () => {
    const { groupTurns } = await import('../src/TranscriptView')
    const base = { execId: 'e-f207', ts: '1' }
    const events = [
      { ...base, seq: 1, kind: 'tool_call' as const, name: 'A', input: {}, toolId: 'tu-A' },
      { ...base, seq: 2, kind: 'tool_call' as const, name: 'B', input: {}, toolId: 'tu-B' },
      // 带 ID 但 ID 对不上任何工具（流截断/跨轮残留）——不得错配给 B
      { ...base, seq: 3, kind: 'tool_result' as const, summary: 'orphan-out', isError: false, toolId: 'tu-X' },
      { ...base, seq: 4, kind: 'assistant_text' as const, text: 'done' },
    ]
    const turns = groupTurns(events)
    const tools = turns[0].entries.filter(e => e.kind === 'tool') as Array<{ name: string; pendingResult?: boolean }>
    expect(tools.every(t => t.pendingResult === true), '配不上 ID 时两个工具都保持待结果').toBe(true)
    const raws = turns[0].entries.filter(e => e.kind === 'raw') as Array<{ text: string }>
    expect(raws.some(r => r.text.includes('orphan-out')), '配不上的结果独立 raw 呈现').toBe(true)
  })

  it('F-TERM-210：普通视图启动行默认缩略（程序名+pid+prompt 开头），可展开全文', async () => {
    const { TranscriptView, groupTurns } = await import('../src/TranscriptView')
    const prompt = `${'p'.repeat(40)}-HEAD${'x'.repeat(260)}-TAIL`
    const start = {
      execId: 'e-f210', seq: 0, ts: '900', kind: 'session_start' as const,
      harness: 'claude', program: '/usr/local/bin/claude',
      args: ['-p', '--output-format', 'stream-json', prompt, '--mcp-config', '/tmp/m.json'],
      cwd: '/ws', pid: 4242,
    }
    // groupTurns：缩略行 + 全文都挂在 start 条目上
    const turns = groupTurns([start])
    const entry = turns[0].entries[0] as { kind: 'start'; text: string; fullText: string }
    expect(entry.text).toContain('claude')
    expect(entry.text).toContain('pid 4242')
    expect(entry.text).toContain('-HEAD')
    expect(entry.text, '缩略行不含 prompt 尾部').not.toContain('-TAIL')
    expect(entry.fullText, '全文保留完整 argv 与 prompt').toContain(prompt)
    // 渲染：默认缩略；点击展开见全文
    const { container } = render(
      <TranscriptView agent={makeAgent('agent-a', 'e-f210', { status: 'exited' })} events={[start]} />,
    )
    const startRow = container.querySelector('.msg-start') as HTMLElement
    expect(startRow).toBeTruthy()
    expect(startRow.textContent).toContain('-HEAD')
    expect(startRow.textContent, '默认不渲染 prompt 尾部').not.toContain('-TAIL')
    fireEvent.click(within(startRow).getByRole('button'))
    expect(startRow.textContent, '展开后显示全文').toContain('-TAIL')
  })

  it('F-TERM-212：启动行只在确定是 prompt 时显示；无 prompt 只显程序名+pid', async () => {
    const { groupTurns } = await import('../src/TranscriptView')
    const startOf = (args: string[]) => {
      const turns = groupTurns([{
        execId: 'e-f212', seq: 0, ts: '900', kind: 'session_start' as const,
        harness: 'claude', program: '/usr/local/bin/claude', args, cwd: '/ws', pid: 4242,
      }])
      return turns[0].entries[0] as { kind: 'start'; text: string }
    }
    // (a) 短 prompt + MCP/settings 路径：显示 prompt，不显示路径
    const mcpPath = '/tmp/omt/agents/h_x/exec-1/mcp-injected.json'
    const a = startOf(['-p', '--output-format', 'stream-json', '--verbose', 'do the thing', '--mcp-config', mcpPath, '--settings', '/tmp/omt/settings.json'])
    expect(a.text).toContain('do the thing')
    expect(a.text, '短 prompt 时不得显示 MCP 路径').not.toContain('mcp-injected')
    // (b) pi 交互式（无 prompt）：只显程序名+pid，不显模型名/session
    const piTurns = groupTurns([{
      execId: 'e-f212b', seq: 0, ts: '900', kind: 'session_start' as const,
      harness: 'pi', program: '/usr/local/bin/pi',
      args: ['--model', 'openai/gpt-6-luna', '--session', 'sess-pi-1'],
      cwd: '/ws', pid: 777,
    }])
    const b = piTurns[0].entries[0] as { kind: 'start'; text: string }
    expect(b.text).toBe('▶ pi · pid 777')
    // (c) claude 交互续跑（无 prompt）：只显程序名+pid
    const c = startOf(['--resume', 'sess-cl-9', '--model', 'claude-opus-5-5', '--dangerously-skip-permissions'])
    expect(c.text).toBe('▶ claude · pid 4242')
  })

  it('U-VIEW 回归：store 尾窗同引用原地追加事件 → 普通视图实时更新（运行中不动 bug）', async () => {
    const { TranscriptView } = await import('../src/TranscriptView')
    const agent = makeAgent('agent-live', 'exec-live', { status: 'running' })
    // 镜像 store 尾窗语义：稳定数组引用 + 原地 push
    const window: TranscriptEvent[] = [raw('exec-live', 1, 'boot-line')]
    const { rerender } = render(<TranscriptView agent={agent} events={window} />)
    expect(screen.getByText('boot-line')).toBeTruthy()
    act(() => {
      window.push({ execId: 'exec-live', seq: 2, ts: '2', kind: 'assistant_text', text: 'live-answer' })
    })
    rerender(<TranscriptView agent={agent} events={window} />)
    expect(screen.getByText('live-answer')).toBeTruthy()
  })

  it('U-VIEW 普通视图（轮次）：完成轮折叠摘要可展开、markdown 正文、用量轮尾', async () => {
    const { TranscriptView } = await import('../src/TranscriptView')
    const agent = makeAgent('agent-t', 'exec-t', { status: 'exited' })
    const events = [
      raw('exec-t', 1, '{"type":"legacy_json"}'),
      { execId: 'exec-t', seq: 2, ts: '2', kind: 'assistant_thinking' as const, text: 'first-line-only\nsecret-thought-detail' },
      { execId: 'exec-t', seq: 3, ts: '3', kind: 'tool_call' as const, name: 'bash', input: { command: 'echo TOOLPROBE' } },
      { execId: 'exec-t', seq: 4, ts: '4', kind: 'tool_result' as const, summary: 'TOOLPROBE', isError: false },
      { execId: 'exec-t', seq: 5, ts: '5', kind: 'assistant_text' as const, text: '**bold answer**' },
      { execId: 'exec-t', seq: 6, ts: '6', kind: 'usage' as const, tokens: 42, cost: 0.001 },
      exitEvent('exec-t', 'exited'),
    ]
    render(<TranscriptView agent={agent} events={events} />)
    // 完成轮折叠：思考/工具正文不可见，轮头摘要可见
    expect(screen.queryByText(/secret-thought-detail/)).toBeNull()
    expect(screen.getByText(/1 次工具调用/)).toBeTruthy()
    // markdown 正文渲染（粗体成 strong）
    expect(screen.getByText('bold answer')).toBeTruthy()
    // 用量挂轮尾
    expect(screen.getByText(/本轮用量 · 42 tok/)).toBeTruthy()
    // 旧 JSON raw 行不直接糊屏（收纳，不在主列表逐行展示）
    expect(screen.queryByText('{"type":"legacy_json"}')).toBeNull()
    // 展开轮 → 思考/工具明细出现
    fireEvent.click(screen.getByRole('button', { name: /1 次工具调用/ }))
    expect(screen.getByText('first-line-only')).toBeTruthy() // 思考条目折叠摘要可见
    // 终态分隔行
    expect(screen.getByText(/■ exited/)).toBeTruthy()
  })

  it.each(['running', 'exited'] as const)('C5-LIVE-01：Codex %s 续跑按会话累计标注事件用量，不冒充本次增量', async status => {
    const { TranscriptView } = await import('../src/TranscriptView')
    const agent = makeAgent('agent-codex-usage', 'exec-resumed', {
      harness: 'codex',
      status,
      execs: [
        { ...makeExec('exec-first'), usageTokens: 134756 },
        { ...makeExec('exec-resumed'), usageTokens: 91283 },
      ],
    })
    const events = [
      { execId: 'exec-resumed', seq: 1, ts: '1', kind: 'assistant_text' as const, text: 'continued' },
      { execId: 'exec-resumed', seq: 2, ts: '2', kind: 'usage' as const, scope: 'cumulative' as const, tokens: 226039, cost: null },
    ]
    render(<TranscriptView agent={agent} events={events} />)
    expect(screen.getByText(`会话累计用量 · ${(226039).toLocaleString()} tok`)).toBeTruthy()
    expect(screen.queryByText(/本轮用量/)).toBeNull()
    expect(screen.queryByText(`会话累计用量 · ${(91283).toLocaleString()} tok`)).toBeNull()
    expect(events[1].tokens).toBe(226039)
  })

  it.each([
    ['codex', 'message'],
    ['codex', undefined],
    ['omp', 'cumulative'],
    ['claude', 'cumulative'],
  ] as const)('C5-LIVE-01：%s 的 %s 用量保留原标注', async (harness, scope) => {
    const { TranscriptView } = await import('../src/TranscriptView')
    const agent = makeAgent('agent-usage-boundary', 'exec-usage', { harness, status: 'exited' })
    const events = [
      { execId: 'exec-usage', seq: 1, ts: '1', kind: 'assistant_text' as const, text: 'answer' },
      { execId: 'exec-usage', seq: 2, ts: '2', kind: 'usage' as const, scope, tokens: 42, cost: 0.01 },
    ]
    render(<TranscriptView agent={agent} events={events} />)
    expect(screen.getByText('本轮用量 · 42 tok · $0.0100')).toBeTruthy()
    expect(screen.queryByText(/会话累计用量/)).toBeNull()
  })

  it('U14：awaitingCount > 0 渲染信任门提示条；0/null 不渲染', async () => {
    const { TranscriptView } = await import('../src/TranscriptView')
    const agent = makeAgent('agent-a9', 'exec-a9', { status: 'exited' })
    const { rerender } = render(<TranscriptView agent={agent} events={[]} awaitingCount={2} />)
    expect(screen.getByText(/2 项完成待人工确认/)).toBeTruthy()
    rerender(<TranscriptView agent={agent} events={[]} awaitingCount={0} />)
    expect(screen.queryByText(/待人工确认/)).toBeNull()
  })

  it('行渲染：stdout/stderr 区分、session_start/exit 结构化呈现', async () => {
    const { TranscriptView } = await import('../src/TranscriptView')
    const events = [
      sessionStart('exec-a', 4242),
      raw('exec-a', 1, 'out-line'),
      raw('exec-a', 2, 'err-line', 'stderr'),
      exitEvent('exec-a', 'exited'),
    ]
    const { container } = render(<TranscriptView agent={makeAgent('agent-a', 'exec-a', { status: 'exited' })} events={events} />)
    // 行式断言面在 Raw 视图（默认普通视图不再渲染 .t-row 行）
    fireEvent.click(screen.getByRole('button', { name: 'Raw' }))
    expect(container.querySelector('.t-start')?.textContent).toContain('pid 4242')
    expect(container.querySelector('.t-stderr')?.textContent).toBe('err-line')
    const stderrCount = container.querySelectorAll('.t-stderr').length
    expect(stderrCount).toBe(1)
    expect(container.querySelector('.t-exit')?.textContent).toContain('code 0')
  })

  it('live agent 超过空闲阈值提示「长时间无输出」', async () => {
    const { TranscriptView } = await import('../src/TranscriptView')
    const stale = { ...raw('exec-a', 0, 'old'), ts: String(Date.now() - 120_000) }
    render(<TranscriptView agent={makeAgent('agent-a', 'exec-a')} events={[stale]} />)
    expect(screen.getByText(/长时间无输出/)).toBeTruthy()
  })

  it('live 期间静默：重估定时器在超过阈值后出现空闲提示；非 live 后不再出现', async () => {
    vi.useFakeTimers()
    try {
      const { TranscriptView } = await import('../src/TranscriptView')
      // 挂载时刻的新鲜事件（fake timers 下 Date.now() 即 mock 时钟）
      const fresh = { ...raw('exec-a', 0, 'line'), ts: String(Date.now()) }
      const agent = makeAgent('agent-a', 'exec-a')
      const { rerender } = render(<TranscriptView agent={agent} events={[fresh]} />)
      // 无新事件（无重渲染）：15s 重估 interval 推进时钟，60s 阈值前不提示
      act(() => { vi.advanceTimersByTime(15_000) })
      expect(screen.queryByText(/长时间无输出/)).toBeNull()
      // nowTick 按 15s 周期量化——推进到 76s（最后一次重估 t=75s）后提示出现
      act(() => { vi.advanceTimersByTime(61_000) })
      expect(screen.getByText(/长时间无输出/)).toBeTruthy()
      // live 翻转（exit）→ 提示消失且不再随时间复现
      rerender(<TranscriptView agent={makeAgent('agent-a', 'exec-a', { status: 'exited', attachment: 'none' })} events={[fresh]} />)
      expect(screen.queryByText(/长时间无输出/)).toBeNull()
      act(() => { vi.advanceTimersByTime(120_000) })
      expect(screen.queryByText(/长时间无输出/)).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })
})

// ── AgentsPanel：列表呈现 / 两段式终止 / Orphan / 空态 ────────────────────

describe('U5 AgentsPanel 列表', () => {
  it('F-DEL：终态 agent 行右上角删除 icon → 确认弹窗 → 确认调用 onDeleteAgent；取消不调用；运行中隐藏', async () => {
    const onDeleteAgent = vi.fn().mockResolvedValue(undefined)
    const idle = makeAgent('agent-d1', 'exec-d1', { status: 'exited', attachment: 'none' })
    const running = makeAgent('agent-d2', 'exec-d2', { status: 'running' })
    await renderPanel({ agents: [idle, running], onDeleteAgent })
    // 运行中无删除 icon；终态有
    expect(screen.queryByRole('button', { name: '删除 Agent 2' })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: '删除 Agent agent-d1' }))
    // 确认弹窗出现（危险态文案）
    expect(screen.getByRole('alertdialog', { name: '确认删除 agent' })).toBeTruthy()
    expect(screen.getByText(/此操作不可恢复/)).toBeTruthy()
    // 取消 → 不调用
    fireEvent.click(screen.getByRole('button', { name: '取消' }))
    expect(onDeleteAgent).not.toHaveBeenCalled()
    // 再删 → 确认 → 调用并关闭
    fireEvent.click(screen.getByRole('button', { name: '删除 Agent agent-d1' }))
    fireEvent.click(screen.getByRole('button', { name: '确认删除' }))
    await waitFor(() => expect(onDeleteAgent).toHaveBeenCalledWith(idle))
  })

  it('F-DEL：删除失败（运行守卫）→ 弹窗内就地报错不关闭', async () => {
    const onDeleteAgent = vi.fn().mockRejectedValue(new Error('agent 仍在运行——请先停止再删除'))
    const idle = makeAgent('agent-d3', 'exec-d3', { status: 'exited', attachment: 'none' })
    await renderPanel({ agents: [idle], onDeleteAgent })
    fireEvent.click(screen.getByRole('button', { name: '删除 Agent agent-d3' }))
    fireEvent.click(screen.getByRole('button', { name: '确认删除' }))
    await waitFor(() => expect(screen.getByText(/仍在运行/)).toBeTruthy())
    expect(screen.getByRole('alertdialog', { name: '确认删除 agent' })).toBeTruthy()
  })

  beforeEach(() => invokeMock.mockReset())

  it('条目渲染 display_name：title 优先，回退记录 displayName', async () => {
    await renderPanel({
      agents: [
        makeAgent('a1', 'exec-a', { displayName: 'Agent 1', title: '重构登录' }),
        makeAgent('a2', 'exec-b', { displayName: 'Agent 2', title: null, status: 'exited' }),
      ],
    })
    expect(screen.getByText('重构登录')).toBeTruthy()
    expect(screen.getByText('Agent 2')).toBeTruthy()
  })

  it('A8 发起方标签：最新 exec launchedBy=mcp 的行带标签；desktop / 缺省不出现', async () => {
    const mcp = makeAgent('a-mcp', 'exec-m')
    mcp.execs[0].launchedBy = 'mcp'
    const desktop = makeAgent('a-dsk', 'exec-d')
    desktop.execs[0].launchedBy = 'desktop'
    const legacy = makeAgent('a-old', 'exec-o', { status: 'exited' })
    await renderPanel({ agents: [mcp, desktop, legacy] })
    expect(screen.getByLabelText('由 MCP（主控 agent）发起')).toBeTruthy()
    expect(screen.queryByLabelText('由 CLI 发起')).toBeNull()
  })

  it('origin chip names who launched the displayed exec', async () => {
    const { originLabel } = await import('../src/AgentsPanel')
    expect(originLabel('mcp')).toEqual({ text: 'MCP', title: '由 MCP（主控 agent）发起' })
    expect(originLabel('cli')).toEqual({ text: 'CLI', title: '由 CLI 发起' })
  })

  it('run item 统计（完成 N / 失败 M）走 fetchRun 渲染（F-TERM-170：只计本 exec 认领的项）', async () => {
    await renderPanel({
      agents: [makeAgent('a1', 'exec-a', { execs: [makeExec('exec-a', 'RUN-1')] })],
      fetchRun: vi.fn().mockResolvedValue(runDetail([
        { state: 'done', executorActor: 'mcp:1/exec:exec-a' },
        { state: 'running', executorActor: 'mcp:1/exec:exec-a' },
        { state: 'failed', executorActor: 'cli:9' },
      ])),
    })
    await act(async () => { await Promise.resolve() })
    // cli:9 的 failed 项不是本 exec 认领的——不计入（run 级口径此前是 完成 1 / 失败 1）
    expect(screen.getByText(/完成 1 \/ 失败 0/)).toBeTruthy()
  })

  it.each([
    ['verified', 'exited', 'completed', 'done', '完成 1 / 失败 0'],
    ['verificationFailed', 'failed', 'completed_with_failures', 'failed', '完成 0 / 失败 1'],
  ] as const)('GitHub %s 使用 run/get 的原始 executorActor 统计', async (_, status, runStatus, state, progress) => {
    const execId = 'exec-gh-12ab34cd56ef12ab34cd56ef'
    const agent = makeAgent('agent-' + execId, execId, {
      harness: 'pi', status, attachment: 'none', execs: [makeExec(execId, 'RUN-1')],
    })
    await renderPanel({
      agents: [agent],
      fetchRun: async () => ({
        run: { id: 'RUN-1', status: runStatus },
        executionRestricted: true, canCancel: false,
        items: [{ nodeId: 'T-1', state, attempts: 1, executorActor: execId }],
      }),
    })
    expect(await screen.findByText(progress)).toBeTruthy()
    expect(screen.queryByText('未认领任何项')).toBeNull()
  })

  it('GitHub 独立验收不触发信任门弹窗或选中 Agent 的流尾提示', async () => {
    const execId = 'exec-gh-12ab34cd56ef12ab34cd56ef'
    const agent = makeAgent('agent-' + execId, execId, { execs: [makeExec(execId, 'RUN-1')] })
    await renderPanel({
      agents: [agent], selectedAgentId: agent.id, homeId: 'h1',
      eventsOf: () => [raw(execId, 1, 'checking')],
      fetchRun: async () => ({
        ...runDetail([{ state: 'awaiting_confirmation', executorActor: execId }]),
        executionRestricted: true, canCancel: false,
      }),
    })
    await screen.findByText('完成 0 / 失败 0')
    expect(screen.queryByRole('alertdialog')).toBeNull()
    expect(screen.queryByText(/待人工确认/)).toBeNull()
  })

  it('信任门打开后重新核对受限状态，不能直接重开工单', async () => {
    const approval = runDetail([{ state: 'awaiting_confirmation' }])
    const fetchRun = vi.fn().mockResolvedValueOnce(approval)
      .mockResolvedValue({ ...approval, executionRestricted: true, canCancel: true })
    await renderPanel({
      agents: [makeAgent('a1', 'exec-a', { execs: [makeExec('exec-a', 'RUN-1')] })],
      homeId: 'h1', fetchRun,
    })
    fireEvent.click(await screen.findByRole('button', { name: '打回' }))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    expect(fetchRun).toHaveBeenCalledTimes(2)
    expect(invokeMock).not.toHaveBeenCalledWith('omt_call', expect.objectContaining({ method: 'node/update' }))
  })

  it('终止两段式：首击显示 N 且不调用 stop；二击调用', async () => {
    const onStopAgent = vi.fn()
    await renderPanel({
      agents: [makeAgent('a1', 'exec-a', { execs: [makeExec('exec-a', 'RUN-1')] })],
      // 不选中 agent：行内按钮与 TranscriptView 头部按钮只保留行内一个
      fetchRun: vi.fn().mockResolvedValue(runDetail([
        { state: 'running', executorActor: 'mcp:4242/exec:exec-a' },
        { state: 'running', executorActor: 'mcp:4242/exec:exec-a' },
        { state: 'done', executorActor: 'cli:1' },
      ])),
      onStopAgent,
    })
    await act(async () => { await Promise.resolve() })
    fireEvent.click(screen.getByRole('button', { name: '终止' }))
    expect(onStopAgent).not.toHaveBeenCalled()
    expect(screen.getByText('确认终止：将释放 2 个已认领项')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '确认终止' }))
    expect(onStopAgent).toHaveBeenCalledWith('exec-a')
  })

  it('F-TERM-143(2)：未 attach 的后台终端显示「后台运行」，选中连接后行内跟面板一致', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const master = makeAgent('a-bg', 'exec-bg', { status: 'running' })
    master.execs[0].mode = 'interactive'
    master.execs[0].role = 'master'
    const base = await basePanelProps()
    // 无会话条目（F-TERM-26：只有选中时才 attach）——修复前恒「重连中」
    const { rerender } = render(
      <AgentsPanel {...base} agents={[master]} selectedAgentId={null} />,
    )
    expect(screen.getByText('后台运行')).toBeTruthy()
    expect(screen.queryByText('重连中')).toBeNull()
    // store 只登记了 reconnecting 条目（refreshAgents 的登记态）——同样是后台
    rerender(
      <AgentsPanel
        {...base}
        agents={[master]}
        selectedAgentId={null}
        terminalSessions={{ 'exec-bg': { execId: 'exec-bg', agentId: 'a-bg', conn: 'reconnecting' } }}
      />,
    )
    expect(screen.getByText('后台运行')).toBeTruthy()
    // 选中后面板 attach（conn=attached）——行内与面板一致显示「已连接」（R28）
    rerender(
      <AgentsPanel
        {...base}
        agents={[master]}
        selectedAgentId="a-bg"
        terminalSessions={{ 'exec-bg': { execId: 'exec-bg', agentId: 'a-bg', conn: 'attached' } }}
      />,
    )
    expect(screen.getAllByText('已连接').length).toBeGreaterThanOrEqual(1)
    expect(screen.queryByText('后台运行')).toBeNull()
  })

  it('F-TERM-140：stoppingExecs 里的 exec 行内显示「停止中…」并禁用终止', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const running = makeAgent('a-st1', 'exec-st1', { execs: [makeExec('exec-st1', 'RUN-1')] })
    const idle = makeAgent('a-st2', 'exec-st2', {
      status: 'exited',
      attachment: 'none',
      execs: [makeExec('exec-st2', 'RUN-1')],
    })
    render(
      <AgentsPanel
        {...await basePanelProps()}
        agents={[running, idle]}
        stoppingExecs={['exec-st1']}
      />,
    )
    // 在途的行：按钮变「停止中…」且禁用（优先于两段确认）
    const busyBtn = screen.getByRole('button', { name: '停止中…' }) as HTMLButtonElement
    expect(busyBtn.disabled).toBe(true)
    expect(screen.queryByRole('button', { name: '终止' })).toBeNull()
  })

  it('F-TERM-173：exec_stop 立即返回后「停止中」保留，agent 离开 running 才清除', async () => {
    // 生产形态：exec_stop 发出 SIGTERM 后立即返回（不等 3s 宽限与 KILL），
    // agent 停留 running 直到状态回流——F-TERM-140 的修复在返回即清，
    // 「停止中…」只闪一下
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'exec_stop') return Promise.resolve({}) // 立即返回
      if (cmd === 'agents_list') {
        return Promise.resolve({
          agents: [makeAgent('a-173', 'exec-173', { status: 'running' })],
          agentSeq: 1,
          parseFailed: false,
        })
      }
      return Promise.resolve({})
    })
    const { result } = await setupStore()
    await act(async () => {
      await result.current.selectHome({ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' })
    })
    let stopping!: Promise<void>
    act(() => { stopping = result.current.stopAgent('exec-173') })
    await act(async () => { await stopping })
    // 立即返回 + agent 仍 running：标记必须保留（旧代码这里已清空）
    expect(result.current.state.stoppingExecs).toEqual(['exec-173'])
    // 状态回流（agents 刷新见 killed）→ 清除
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'agents_list') {
        return Promise.resolve({
          agents: [makeAgent('a-173', 'exec-173', { status: 'killed', attachment: 'none' })],
          agentSeq: 2,
          parseFailed: false,
        })
      }
      return Promise.resolve({})
    })
    await act(async () => { await result.current.refreshAgents() })
    expect(result.current.state.stoppingExecs).toEqual([])
  })

  it('F-TERM-173：exec_stop 失败立即清除；agent 永不停时上限兜底清除', async () => {
    vi.useFakeTimers()
    try {
      // 失败路径：不留「停止中」
      invokeMock.mockImplementation((cmd: string) => {
        if (cmd === 'exec_stop') return Promise.reject(new Error('CONFLICT: boom'))
        if (cmd === 'agents_list') {
          return Promise.resolve({
            agents: [makeAgent('a-173b', 'exec-173b', { status: 'running' })],
            agentSeq: 1,
            parseFailed: false,
          })
        }
        return Promise.resolve({})
      })
      const { result } = await setupStore()
      await act(async () => {
        await result.current.selectHome({ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' })
      })
      let failed!: Promise<void>
      act(() => { failed = result.current.stopAgent('exec-173b') })
      await act(async () => { await failed })
      expect(result.current.state.stoppingExecs).toEqual([], '失败立即清除')
      // 上限：exec_stop 成功但 agent 永远 running（shim 失联等）——超时后
      // 兜底清除，行内不卡在「停止中」
      invokeMock.mockImplementation((cmd: string) => {
        if (cmd === 'exec_stop') return Promise.resolve({})
        if (cmd === 'agents_list') {
          return Promise.resolve({
            agents: [makeAgent('a-173c', 'exec-173c', { status: 'running' })],
            agentSeq: 1,
            parseFailed: false,
          })
        }
        return Promise.resolve({})
      })
      let stopping!: Promise<void>
      act(() => { stopping = result.current.stopAgent('exec-173c') })
      await act(async () => { await stopping })
      expect(result.current.state.stoppingExecs).toEqual(['exec-173c'])
      await act(async () => { await vi.advanceTimersByTimeAsync(31_000) })
      expect(result.current.state.stoppingExecs, '上限兜底清除').toEqual([])
    } finally {
      vi.useRealTimers()
    }
  })

  it('确认态 3s 无操作还原', async () => {
    vi.useFakeTimers()
    try {
      await renderPanel({
        agents: [makeAgent('a1', 'exec-a', { execs: [makeExec('exec-a', 'RUN-1')] })],
        fetchRun: vi.fn().mockResolvedValue(runDetail([])),
      })
      await act(async () => { await Promise.resolve() })
      fireEvent.click(screen.getByRole('button', { name: '终止' }))
      expect(screen.getByRole('button', { name: '确认终止' })).toBeTruthy()
      act(() => { vi.advanceTimersByTime(3000) })
      expect(screen.queryByRole('button', { name: '确认终止' })).toBeNull()
      expect(screen.getByRole('button', { name: '终止' })).toBeTruthy()
    } finally {
      vi.useRealTimers()
    }
  })

  it('Orphan 行按持久化 agent/exec 身份强制终止，不向 renderer 暴露 pid 授权', async () => {
    const onKillOrphan = vi.fn()
    await renderPanel({
      agents: [makeAgent('o1', 'exec-o', { attachment: 'orphan' })],
      onKillOrphan,
    })
    expect(screen.getByText('不受控·只读')).toBeTruthy()
    expect(screen.queryByRole('button', { name: '终止' })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: '强制终止' }))
    expect(onKillOrphan).toHaveBeenCalledWith('o1', 'exec-o')
  })

  it('零 claim 退出标注「未认领任何项」', async () => {
    await renderPanel({
      agents: [makeAgent('a1', 'exec-a', { status: 'exited', attachment: 'none', execs: [makeExec('exec-a', 'RUN-1')] })],
      fetchRun: vi.fn().mockResolvedValue(runDetail([{ state: 'done', executorActor: 'cli:1' }])),
    })
    await act(async () => { await Promise.resolve() })
    expect(screen.getByText('未认领任何项')).toBeTruthy()
  })

  it('空态文案 + 配置 Harness 入口；parseFailed 降级提示', async () => {
    const onOpenHarnessSettings = vi.fn()
    await renderPanel({ onOpenHarnessSettings, parseFailed: true })
    expect(screen.getByText(/尚无 Agent/)).toBeTruthy()
    // §41（B6）：parseFailed 的降级提示换成 DegradedBanner 的兜底文案
    //（旧文案「已降级为空列表」与事实不符——列表并不为空）
    expect(screen.getByText(/部分 agent 记录读取失败；绑定清理已冻结/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '配置 Harness' }))
    expect(onOpenHarnessSettings).toHaveBeenCalled()
  })

  it('当前节点名从 nodes 树解析（execs[].nodeId → title）', async () => {
    await renderPanel({
      agents: [makeAgent('a1', 'exec-a', { execs: [{ ...makeExec('exec-a'), nodeId: 'T-42' }] })],
      nodes: [{ id: 'EPIC-1', type: 'epic', title: '根 Epic', status: 'open', priority: 0, children: [{ id: 'T-42', type: 'ticket', title: '登录修复', status: 'open', priority: 0 }] }],
    })
    expect(screen.getByText(/登录修复/)).toBeTruthy()
  })
})


// ── U8：内嵌终端集成（R10/R12/R14/R28；AE1/AE2；KTD15）───────────────────
describe('U8 AgentsPanel：打开终端', () => {
  const claudeHarness = {
    id: 'claude', label: 'Claude Code', installed: true, detectedPath: '/usr/local/bin/claude',
    detectedVersion: '2.1.310', enabled: true, binarySource: 'detected' as const,
    manualPath: null, state: 'ready' as const, unattendedFlag: [],
  }
  const piHarness = {
    id: 'pi', label: 'Pi', installed: true, detectedPath: null, detectedVersion: null,
    enabled: true, binarySource: 'detected' as const, manualPath: null,
    state: 'pendingVerification' as const, unattendedFlag: [],
  }

  function mockHarnessList(harnesses: unknown[]) {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'harness_list') return Promise.resolve({ harnesses })
      return Promise.resolve({})
    })
  }

  function interactiveAgent(id: string, execId: string, over: Partial<AgentRecord> = {}): AgentRecord {
    const base = makeAgent(id, execId, over)
    const exec = base.execs[0]
    return {
      ...base,
      harness: 'claude',
      execs: [{ ...exec, mode: 'interactive', role: 'master' }],
    }
  }

  it('点「打开终端」选 claude → onOpenTerminal 调用；未检测到的 harness 置灰', async () => {
    mockHarnessList([claudeHarness, piHarness])
    const onOpenTerminal = vi.fn().mockResolvedValue(null)
    await renderPanel({ agents: [], onOpenTerminal })
    fireEvent.click(await screen.findByRole('button', { name: /打开终端/ }))
    const menu = await screen.findByRole('menu')
    // claude 可选；pi（pendingVerification）置灰并注明
    const pi = within(menu).getByRole('menuitem', { name: /Pi/ }) as HTMLButtonElement
    expect(pi.disabled).toBe(true)
    expect(pi.textContent).toContain('未检测到')
    fireEvent.click(within(menu).getByRole('menuitem', { name: /Claude Code/ }))
    await waitFor(() =>
      expect(onOpenTerminal).toHaveBeenCalledWith('claude', 80, 24),
    )
  })

  it('U14A C1：masterUnsupported 的 harness 在「打开终端」菜单置灰并显示原因；正常 harness 不受影响', async () => {
    mockHarnessList([
      claudeHarness,
      {
        ...claudeHarness,
        id: 'codex', label: 'Codex', masterUnsupported: 'Codex 主 agent 终端尚未支持（计划 U15）',
      },
    ])
    const onOpenTerminal = vi.fn().mockResolvedValue(null)
    await renderPanel({ agents: [], onOpenTerminal })
    fireEvent.click(await screen.findByRole('button', { name: /打开终端/ }))
    const menu = await screen.findByRole('menu')
    const codex = within(menu).getByRole('menuitem', { name: /Codex/ }) as HTMLButtonElement
    expect(codex.disabled, '主 agent 不支持的 harness 必须置灰').toBe(true)
    expect(codex.title).toContain('尚未支持')
    expect(codex.textContent).toContain('主 agent 暂不支持')
    fireEvent.click(codex)
    expect(onOpenTerminal).not.toHaveBeenCalledWith('codex', expect.anything(), expect.anything())
    // 正常 harness 不受影响
    const claude = within(menu).getByRole('menuitem', { name: /Claude Code/ }) as HTMLButtonElement
    expect(claude.disabled).toBe(false)
  })

  it('U17: Codex master remains selectable while worker and takeover are blocked', async () => {
    mockHarnessList([{ ...claudeHarness, id: 'codex', label: 'Codex', masterUnsupported: null,
      workerUnsupported: 'worker blocked', takeoverUnsupported: 'takeover blocked' }])
    const onOpenTerminal = vi.fn().mockResolvedValue(null)
    await renderPanel({ agents: [], onOpenTerminal })
    fireEvent.click(await screen.findByRole('button', { name: /打开终端/ }))
    const codex = await screen.findByRole('menuitem', { name: /Codex/ }) as HTMLButtonElement
    expect(codex.disabled).toBe(false)
    fireEvent.click(codex)
    await waitFor(() => expect(onOpenTerminal).toHaveBeenCalledWith('codex', 80, 24))
  })

  it('AE1：terminalCapable=false（全局 home）→ 不显示「打开终端」，显示说明', async () => {
    mockHarnessList([claudeHarness])
    await renderPanel({ agents: [], onOpenTerminal: vi.fn(), terminalCapable: false })
    expect(screen.queryByRole('button', { name: /打开终端/ })).toBeNull()
    expect(screen.getByText(/没有项目目录，不能打开终端/)).toBeTruthy()
  })

  it('没有已启用的 harness → 菜单提示去设置；不调用 onOpenTerminal', async () => {
    mockHarnessList([])
    const onOpenTerminal = vi.fn()
    await renderPanel({ agents: [], onOpenTerminal })
    fireEvent.click(await screen.findByRole('button', { name: /打开终端/ }))
    expect(await screen.findByText(/先在 设置 → Harnesses 启用一个 harness/)).toBeTruthy()
    expect(onOpenTerminal).not.toHaveBeenCalled()
  })

  it('R28：选中交互式主 agent 显示 TerminalPane（按 session 状态），headless 显示 TranscriptView', async () => {
    mockHarnessList([claudeHarness])
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const master = interactiveAgent('agent-m1', 'exec-m1', { status: 'running' })
    const worker = makeAgent('agent-w1', 'exec-w1', { status: 'running' })
    const { rerender } = render(
      <AgentsPanel
        {...await basePanelProps()}
        agents={[master, worker]}
        selectedAgentId="agent-m1"
        terminalSessions={{ 'exec-m1': { execId: 'exec-m1', agentId: 'agent-m1', conn: 'attached' } }}
      />,
    )
    // R28：列表行与面板状态一致（两处「已连接」）
    expect(screen.getAllByText('已连接').length).toBeGreaterThanOrEqual(2)

    // 选中 headless 子 agent → TranscriptView，不是终端
    rerender(
      <AgentsPanel
        {...await basePanelProps()}
        agents={[master, worker]}
        selectedAgentId="agent-w1"
        terminalSessions={{ 'exec-m1': { execId: 'exec-m1', agentId: 'agent-m1', conn: 'attached' } }}
      />,
    )
    // 面板换成 TranscriptView（master 行上的「已连接」chip 仍在——R28 行状态）
    expect(document.querySelector('.terminal-pane')).toBeNull()
    // TranscriptView 挂载（transcript 容器在场）
    expect(document.querySelector('.transcript-view')).toBeTruthy()
  })

  it('R28：会话异常退出 → 列表行显示「异常退出」，面板提供最后一屏与恢复入口', async () => {
    mockHarnessList([claudeHarness])
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const master = interactiveAgent('agent-m1', 'exec-m1', { status: 'failed' })
    render(
      <AgentsPanel
        {...await basePanelProps()}
        agents={[master]}
        selectedAgentId="agent-m1"
        terminalSessions={{
          'exec-m1': {
            execId: 'exec-m1', agentId: 'agent-m1', conn: 'failed',
            exit: { code: 1, killReason: null },
          },
        }}
      />,
    )
    // R28：列表行 + 面板状态条两处一致
    expect(screen.getAllByText('异常退出').length).toBeGreaterThanOrEqual(2)
  })
})

/** U8：renderPanel 的 props 基座（AgentsPanel 直渲染用）。 */
async function basePanelProps(): Promise<Parameters<typeof import('../src/AgentsPanel').AgentsPanel>[0]> {
  const { AgentsPanel } = await import('../src/AgentsPanel')
  void AgentsPanel
  return {
    agents: [],
    parseFailed: false,
    selectedAgentId: null,
    nodes: [],
    fetchRun: vi.fn().mockResolvedValue(runDetail([])),
    eventsOf: () => [],
    homeId: 'h1',
    loadHistoryTail: noop,
    onSelectAgent: noop,
    onStopAgent: noop,
    onResumeAgent: vi.fn(),
    onDeleteAgent: vi.fn(),
    onKillOrphan: noop,
    onOpenHarnessSettings: noop,
  } as unknown as Parameters<typeof import('../src/AgentsPanel').AgentsPanel>[0]
}


// ── F-TERM-147/151：run 统计刷新与跨工作区键控 ────────────────────────────

describe('F-TERM-147/151：run 统计刷新与跨工作区键控', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    invokeMock.mockResolvedValue({})
  })

  /** 行内断言辅助：按 agent 展示名找到该行的 DOM 容器 */
  async function rowOf(name: string): Promise<HTMLElement> {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    void AgentsPanel
    const row = screen.getByText(name).closest('.agent-row')
    if (!row) throw new Error(`row of ${name} not found`)
    return row as HTMLElement
  }

  it('F-TERM-147：worker 退出后统计重拉——「完成 1」且无「未认领任何项」', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    // 第一次拉取（子 agent 一出现就拉）：run 尚未推进，item 全 pending
    let detail: RunDetail = runDetail([{ state: 'pending' }])
    const fetchRun = vi.fn(async () => detail as never)
    const running = makeAgent('a-w', 'exec-w', {
      status: 'running',
      execs: [makeExec('exec-w', 'RUN-1')],
    })
    const base = await basePanelProps()
    const { rerender } = render(<AgentsPanel {...base} fetchRun={fetchRun} agents={[running]} />)
    await waitFor(() => expect(fetchRun).toHaveBeenCalledTimes(1))
    // worker 退出 + run 推进（executorActor 指向该 exec）
    detail = runDetail([{ state: 'done', executorActor: 'mcp:9/exec:exec-w' }])
    const exited = makeAgent('a-w', 'exec-w', {
      status: 'exited',
      attachment: 'none',
      execs: [makeExec('exec-w', 'RUN-1')],
    })
    rerender(<AgentsPanel {...base} fetchRun={fetchRun} agents={[exited]} />)
    // 修复前：runId 缓存挡住重拉，行上永远显示首拉的「未认领任何项」
    await waitFor(() => expect(fetchRun).toHaveBeenCalledTimes(2))
    await waitFor(() => expect(screen.getByText(/完成 1 \/ 失败 0/)).toBeTruthy())
    expect(screen.queryByText('未认领任何项')).toBeNull()
  })

  it('F-TERM-165：窗口隐藏时定时器跳过——不再扫 run/list / run/get', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      const count = (pred: (c: unknown[]) => boolean) =>
        invokeMock.mock.calls.filter(c => pred(c)).length
      const runList = () => count(c => (c[1] as { method?: string })?.method === 'run/list')
      invokeMock.mockImplementation(async (_cmd: string, args?: { method?: string }) => {
        // 孤儿 running run：定时器一直有活干
        if (args?.method === 'run/list')
          return { runs: [{ runId: 'RUN-ORPHAN', status: 'running' }] }
        return {}
      })
      const base = await basePanelProps()
      render(<AgentsPanel {...base} agents={[makeAgent('a-h', 'exec-h')]} />)
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      const visibleCalls = runList()
      expect(visibleCalls).toBeGreaterThanOrEqual(1)
      // jsdom 默认 'visible'；切到 hidden 后定时器必须停扫（agents 轮询同款
      // visibilityState 判定）
      Object.defineProperty(document, 'visibilityState', {
        value: 'hidden', configurable: true,
      })
      await act(async () => { await vi.advanceTimersByTimeAsync(15_000) })
      expect(runList(), '隐藏窗口不得继续扫 run/list').toBe(visibleCalls)
      Object.defineProperty(document, 'visibilityState', {
        value: 'visible', configurable: true,
      })
      await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
      expect(runList(), '恢复可见后继续').toBeGreaterThan(visibleCalls)
    } finally {
      vi.useRealTimers()
      Object.defineProperty(document, 'visibilityState', {
        value: 'visible', configurable: true,
      })
    }
  })

  it('F-TERM-165：持续失败的 run/get 指数退避——60s 内不再每 5s 一次', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      // 孤儿 running run + run/get 恒失败（跨工作区 home 未打开的形态）
      invokeMock.mockImplementation(async (_cmd: string, args?: { method?: string }) => {
        if (args?.method === 'run/list')
          return { runs: [{ runId: 'RUN-ORPHAN', status: 'running' }] }
        return {}
      })
      const fetchRun = vi.fn(async () => {
        throw new Error('FORBIDDEN home-not-scoped')
      })
      const base = await basePanelProps()
      render(<AgentsPanel {...base} fetchRun={fetchRun} agents={[makeAgent('a-h2', 'exec-h2')]} />)
      // 60s：无退避时是 ~13 次（首轮 + 12 个 tick）；5→10→20→40 退避下
      // 应是 4 次（t0、t5、t15、t35——t75 在窗外）
      await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(fetchRun.mock.calls.length).toBeLessThanOrEqual(5)
      expect(fetchRun.mock.calls.length).toBeGreaterThanOrEqual(3)
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-166：跨工作区 run 的待确认项在别处解决——定时器直接按键重拉，弹窗收口', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      // 跨工作区子 agent 的 run 首拉就带待确认项；随后在别处（该工作区的
      // 面板 / CLI admin report）被确认 → done
      let detail: RunDetail = {
        run: { id: 'RUN-FAR', status: 'running' },
        items: [{ nodeId: 'T-FAR', state: 'awaiting_confirmation', attempts: 1, title: '远端' }],
      }
      const fetchRun = vi.fn(async () => detail as never)
      const base = await basePanelProps()
      const master = makeAgent('a-m5', 'exec-m5')
      const cross = makeAgent('a-x5', 'exec-x5', {
        status: 'exited',
        attachment: 'none',
        parent: { homeId: 'h1', agentId: 'a-m5' },
        execs: [makeExec('exec-x5', 'RUN-FAR')],
      })
      render(
        <AgentsPanel
          {...base}
          fetchRun={fetchRun}
          agents={[master]}
          crossHomeChildren={[{ homeId: 'h_far', agent: cross }]}
        />,
      )
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(screen.getByRole('alertdialog')).toBeTruthy()
      const pullsSoFar = fetchRun.mock.calls.length
      // 别处解决 → 定时器直接按键重拉（修复前：run/list 空转、run/get 0 次，
      // 弹窗滞留）
      detail = {
        run: { id: 'RUN-FAR', status: 'completed' },
        items: [{ nodeId: 'T-FAR', state: 'done', attempts: 1 }],
      }
      await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(fetchRun.mock.calls.length).toBeGreaterThan(pullsSoFar)
      expect(screen.queryByRole('alertdialog')).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-166：本 home 挂 agent 且 run 仍 running 的待确认项——别处解决后同样收口', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      let detail: RunDetail = {
        run: { id: 'RUN-LOC', status: 'running' },
        items: [{ nodeId: 'T-LOC', state: 'awaiting_confirmation', attempts: 1, title: '本地' }],
      }
      const fetchRun = vi.fn(async () => detail as never)
      const base = await basePanelProps()
      const worker = makeAgent('a-w5', 'exec-w5', {
        status: 'exited',
        attachment: 'none',
        execs: [makeExec('exec-w5', 'RUN-LOC')],
      })
      render(<AgentsPanel {...base} fetchRun={fetchRun} agents={[worker]} />)
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(screen.getByRole('alertdialog')).toBeTruthy()
      // run 仍 running、agent 状态不变（sig 不变）——修复前定时器只扫
      // run/list 不重拉，弹窗滞留
      detail = {
        run: { id: 'RUN-LOC', status: 'running' },
        items: [{ nodeId: 'T-LOC', state: 'done', attempts: 1 }],
      }
      await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(screen.queryByRole('alertdialog')).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-161：定时器不空转——无待跟进的 run 时不再扫 run/list', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      const runListCalls = () => invokeMock.mock.calls.filter(c => (c[1] as { method?: string })?.method === 'run/list').length
      invokeMock.mockImplementation(async (_cmd: string, args?: { method?: string }) => {
        // run/list 只报已结束的 run：无 agentless running、无待确认
        if (args?.method === 'run/list')
          return { runs: [{ runId: 'RUN-OLD', status: 'completed' }] }
        return {}
      })
      const base = await basePanelProps()
      const agent = makeAgent('a-quiet', 'exec-quiet', {
        execs: [makeExec('exec-quiet', 'RUN-Q')],
      })
      render(<AgentsPanel {...base} agents={[agent]} />)
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      const after = runListCalls()
      expect(after).toBeGreaterThanOrEqual(1)
      // 三个周期过去：没有无 agent 的 running run、没有失败重试、缓存里没有
      // 待确认项——定时器必须停转（不空转 run/list）
      await act(async () => { await vi.advanceTimersByTimeAsync(15_000) })
      expect(runListCalls()).toBe(after, '无事可跟进时不得继续扫 run/list')
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-151：跨工作区子 agent 与本地 run 同号——fetchRun 以子 agent 的 homeId 调用，行上是它自己的统计', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    // 本地也有一个 RUN-1（挂在与跨工作区子 agent 相同编号的本地 run 上）
    const master = makeAgent('a-m', 'exec-m', {
      status: 'exited',
      attachment: 'none',
      execs: [makeExec('exec-m', 'RUN-1')],
    })
    const cross = makeAgent('a-x', 'exec-x', {
      status: 'exited',
      attachment: 'none',
      parent: { homeId: 'h_here', agentId: 'a-m' },
      execs: [makeExec('exec-x', 'RUN-1')],
    })
    // 两个 home 各有一个 RUN-1：h_far 的完成 1/失败 1，h_here 的完成 1/失败 0
    const details: Record<string, RunDetail> = {
      h_here: runDetail([{ state: 'done', executorActor: 'mcp:1/exec:exec-m' }]),
      h_far: runDetail([
        { state: 'done', executorActor: 'mcp:2/exec:exec-x' },
        { state: 'failed', executorActor: 'mcp:2/exec:exec-x' },
      ]),
    }
    const fetchRun = vi.fn(async (runId: string, homeId?: string) =>
      details[homeId ?? 'h_here'] as never)
    render(
      <AgentsPanel
        {...await basePanelProps()}
        homeId="h_here"
        fetchRun={fetchRun}
        agents={[master]}
        crossHomeChildren={[{ homeId: 'h_far', agent: cross }]}
      />,
    )
    // 修复前：缓存键只有 runId，跨工作区行显示的是本地同号 run 的统计
    await waitFor(() => expect(fetchRun).toHaveBeenCalledWith('RUN-1', 'h_far'))
    const crossRow = await rowOf('Agent a-x')
    expect(within(crossRow).getByText(/完成 1 \/ 失败 1/)).toBeTruthy()
    expect(within(crossRow).queryByText(/完成 1 \/ 失败 0/)).toBeNull()
    const masterRow = await rowOf('Agent a-m')
    expect(within(masterRow).getByText(/完成 1 \/ 失败 0/)).toBeTruthy()
  })

  it('F-TERM-151：跨工作区子 agent 的 nodeId 与本地工单同号——不显示本地标题，显示远端标题', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const master = makeAgent('a-m2', 'exec-m2')
    const cross = makeAgent('a-x2', 'exec-x2', {
      status: 'exited',
      attachment: 'none',
      parent: { homeId: 'h_here', agentId: 'a-m2' },
      execs: [{ ...makeExec('exec-x2', 'RUN-2'), nodeId: 'TICKET-6' }],
    })
    const farDetail: RunDetail = {
      run: { id: 'RUN-2', status: 'completed' },
      items: [{ nodeId: 'TICKET-6', state: 'done', attempts: 1, title: '远端工单标题', executorActor: 'mcp:2/exec:exec-x2' }],
    }
    const fetchRun = vi.fn(async (_runId: string, homeId?: string) =>
      (homeId === 'h_far' ? farDetail : runDetail([])) as never)
    render(
      <AgentsPanel
        {...await basePanelProps()}
        homeId="h_here"
        fetchRun={fetchRun}
        agents={[master]}
        crossHomeChildren={[{ homeId: 'h_far', agent: cross }]}
        nodes={[{ id: 'TICKET-6', type: 'ticket', title: '本地工单标题', status: 'open', priority: 0 }]}
      />,
    )
    // 修复前：跨工作区行用本地 titleById 查 nodeId，显示本地 TICKET-6 的标题
    await waitFor(() => expect(screen.getByText('远端工单标题')).toBeTruthy())
    expect(screen.queryByText('本地工单标题')).toBeNull()
  })

  it('F-TERM-151：fetchRun 对跨工作区 home 拒绝时行上留白、不报错', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const master = makeAgent('a-m3', 'exec-m3')
    const cross = makeAgent('a-x3', 'exec-x3', {
      status: 'exited',
      attachment: 'none',
      parent: { homeId: 'h_here', agentId: 'a-m3' },
      execs: [makeExec('exec-x3', 'RUN-3')],
    })
    const fetchRun = vi.fn(async (runId: string, homeId?: string) => {
      if (homeId === 'h_far') throw new Error('FORBIDDEN: home not in credential scope')
      return runDetail([]) as never
    })
    render(
      <AgentsPanel
        {...await basePanelProps()}
        homeId="h_here"
        fetchRun={fetchRun}
        agents={[master]}
        crossHomeChildren={[{ homeId: 'h_far', agent: cross }]}
      />,
    )
    // 行照常渲染、统计留白（无 完成/失败、无 未认领），不出现错误横幅
    await waitFor(() => expect(fetchRun).toHaveBeenCalledWith('RUN-3', 'h_far'))
    const crossRow = await rowOf('Agent a-x3')
    expect(within(crossRow).queryByText(/完成 \d/)).toBeNull()
    expect(within(crossRow).queryByText('未认领任何项')).toBeNull()
    expect(screen.queryByText(/FORBIDDEN/)).toBeNull()
    expect(document.querySelector('.error-banner')).toBeNull()
  })

  it('F-TERM-157/161：外部执行者的 run 首拉后才出现待确认项——定时器重扫后弹窗出现（agents 引用不变）', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      // 首拉时 item 还在 running；外部执行者随后上报完成 → awaiting_confirmation
      let detail: RunDetail = {
        run: { id: 'RUN-EXT', status: 'running' },
        items: [{ nodeId: 'T-EXT', state: 'running', attempts: 1, title: '外部' }],
      }
      const fetchRun = vi.fn(async () => detail as never)
      invokeMock.mockImplementation(async (_cmd: string, args?: { method?: string }) => {
        if (args?.method === 'run/list')
          return { runs: [{ runId: 'RUN-EXT', status: 'running' }] }
        return {}
      })
      const base = await basePanelProps()
      // 本地 agent 不挂 run——RUN-EXT 只经兜底扫描发现（外部执行者形态）；
      // §104：5s 静默轮询在数据不变时不产生新引用，effect 不会重跑——
      // agents 用**稳定引用**，只有定时器能带来下一轮
      const agents = [makeAgent('a-local', 'exec-local')]
      render(<AgentsPanel {...base} fetchRun={fetchRun} agents={agents} />)
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(fetchRun).toHaveBeenCalledWith('RUN-EXT', 'h1')
      expect(screen.queryByRole('alertdialog')).toBeNull()
      // 待确认项在首拉之后才出现；5s 后定时器重扫（修复前：等不到那一轮）
      detail = {
        run: { id: 'RUN-EXT', status: 'running' },
        items: [{ nodeId: 'T-EXT', state: 'awaiting_confirmation', attempts: 1, title: '外部' }],
      }
      await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(screen.getByRole('alertdialog')).toBeTruthy()
      expect(screen.getByRole('alertdialog').textContent).toContain('外部')
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-157/161：弹窗中的外部 run 结束——定时器重扫收口待确认项（agents 引用不变）', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      let runs = [{ runId: 'RUN-EXT', status: 'running' }]
      let detail: RunDetail = {
        run: { id: 'RUN-EXT', status: 'running' },
        items: [{ nodeId: 'T-EXT', state: 'awaiting_confirmation', attempts: 1, title: '外部' }],
      }
      const fetchRun = vi.fn(async () => detail as never)
      invokeMock.mockImplementation(async (_cmd: string, args?: { method?: string }) => {
        if (args?.method === 'run/list') return { runs }
        return {}
      })
      const base = await basePanelProps()
      const agents = [makeAgent('a-local', 'exec-local')]
      render(<AgentsPanel {...base} fetchRun={fetchRun} agents={agents} />)
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(screen.getByRole('alertdialog')).toBeTruthy()
      // run 收口 completed、item done；run/list 不再报 running——修复前
      // 非 running 的 run 被扫描跳过、且没有下一轮扫描，待确认项永不消失
      runs = [{ runId: 'RUN-EXT', status: 'completed' }]
      detail = {
        run: { id: 'RUN-EXT', status: 'completed' },
        items: [{ nodeId: 'T-EXT', state: 'done', attempts: 1 }],
      }
      await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(screen.queryByRole('alertdialog')).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-158/161：worker 退出时 run/get 失败——定时器在下一轮重试，统计更新（无需 agent 变化）', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      // 首拉 pending；worker 退出瞬间的重拉失败（daemon 卡顿等）；再下一轮恢复
      let detail: RunDetail = runDetail([{ state: 'pending' }])
      let fail = false
      const fetchRun = vi.fn(async () => {
        if (fail) throw new Error('connection closed')
        return detail as never
      })
      const base = await basePanelProps()
      const running = makeAgent('a-w2', 'exec-w2', {
        status: 'running',
        execs: [makeExec('exec-w2', 'RUN-2')],
      })
      const exited = makeAgent('a-w2', 'exec-w2', {
        status: 'exited',
        attachment: 'none',
        execs: [makeExec('exec-w2', 'RUN-2')],
      })
      const { rerender } = render(<AgentsPanel {...base} fetchRun={fetchRun} agents={[running]} />)
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(fetchRun).toHaveBeenCalledTimes(1)
      // worker 退出 + 恰好拉取失败——此后 agents 引用不再变化（5s 静默轮询
      // 数据不变时跳过 setState），修复前签名虽被清除也等不到下一轮
      fail = true
      detail = runDetail([{ state: 'done', executorActor: 'mcp:9/exec:exec-w2' }])
      rerender(<AgentsPanel {...base} fetchRun={fetchRun} agents={[exited]} />)
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(fetchRun).toHaveBeenCalledTimes(2)
      expect(screen.queryByText(/完成 1/)).toBeNull()
      // 拉取恢复：5s 后定时器带着「待重试」重扫（不再依赖 agents 变化）
      fail = false
      await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(fetchRun).toHaveBeenCalledTimes(3)
      expect(screen.getByText(/完成 1 \/ 失败 0/)).toBeTruthy()
      expect(screen.queryByText('未认领任何项')).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-171：失败落在两次 tick 之间——退避期内不丢待重试，到期后仍重拉', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      let detail: RunDetail = runDetail([{ state: 'pending' }])
      let fail = false
      const fetchRun = vi.fn(async () => {
        if (fail) throw new Error('connection closed')
        return detail as never
      })
      const base = await basePanelProps()
      const running = makeAgent('a-w3', 'exec-w3', {
        status: 'running',
        execs: [makeExec('exec-w3', 'RUN-3')],
      })
      const exited = makeAgent('a-w3', 'exec-w3', {
        status: 'exited',
        attachment: 'none',
        execs: [makeExec('exec-w3', 'RUN-3')],
      })
      const { rerender } = render(<AgentsPanel {...base} fetchRun={fetchRun} agents={[running]} />)
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(fetchRun).toHaveBeenCalledTimes(1)
      // 真实形态：失败不在定时器相位 0。下一个 tick 必落在 5s 退避期内，
      // 这一轮什么都不拉，但待重试不能丢——否则定时器停转、行上一直是旧统计
      await act(async () => { await vi.advanceTimersByTimeAsync(2000) })
      fail = true
      detail = runDetail([{ state: 'done', executorActor: 'mcp:9/exec:exec-w3' }])
      rerender(<AgentsPanel {...base} fetchRun={fetchRun} agents={[exited]} />)
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(fetchRun).toHaveBeenCalledTimes(2)
      fail = false
      await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
      expect(fetchRun, '退避期内不发请求').toHaveBeenCalledTimes(2)
      await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
      await act(async () => { for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(0) })
      expect(fetchRun).toHaveBeenCalledTimes(3)
      expect(screen.getByText(/完成 1 \/ 失败 0/)).toBeTruthy()
    } finally {
      vi.useRealTimers()
    }
  })

  it('跨工作区子 run 移出当前索引后，待确认项和轮询一起停止，迟到的响应被丢弃', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      const child = makeAgent('child', 'exec-far', {
        parent: { homeId: 'h1', agentId: 'master' },
        execs: [makeExec('exec-far', 'RUN-1')],
      })
      const late = deferred<RunDetail>()
      const approval = runDetail([{ state: 'awaiting_confirmation' }])
      const fetchRun = vi.fn().mockResolvedValueOnce(approval).mockReturnValue(late.promise)
      const base = { ...await basePanelProps(), agents: [makeAgent('master', 'exec-here')], fetchRun }
      const { rerender } = render(
        <AgentsPanel {...base} crossHomeChildren={[{ homeId: 'h_far', agent: child }]} />,
      )
      await act(async () => { await vi.advanceTimersByTimeAsync(0) })
      expect(screen.getByRole('alertdialog').textContent).toContain('h_far')
      await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
      expect(fetchRun).toHaveBeenCalledTimes(2)
      rerender(<AgentsPanel {...base} />)
      expect(screen.queryByRole('alertdialog')).toBeNull()
      await act(async () => { late.resolve(approval) })
      await act(async () => { await vi.advanceTimersByTimeAsync(15_000) })
      expect(screen.queryByRole('alertdialog')).toBeNull()
      expect(fetchRun).toHaveBeenCalledTimes(2)
    } finally {
      vi.useRealTimers()
    }
  })

  it('慢轮询共享同一个请求，打回后的刷新优先于裁决前的响应', async () => {
    vi.useFakeTimers()
    try {
      const { AgentsPanel } = await import('../src/AgentsPanel')
      const base = await basePanelProps()
      const child = makeAgent('child', 'exec-far', {
        parent: { homeId: 'h1', agentId: 'master' },
        execs: [makeExec('exec-far', 'RUN-1')],
      })
      const late = deferred<RunDetail>()
      const approval = runDetail([{ state: 'awaiting_confirmation' }])
      const fetchRun = vi.fn()
        .mockResolvedValueOnce(approval)
        .mockReturnValueOnce(late.promise)
        .mockResolvedValueOnce(approval) // 打回前独立核对，不能借用轮询中尚未返回的结果
        .mockResolvedValue(runDetail([{ state: 'interrupted' }]))
      render(
        <AgentsPanel
          {...base}
          agents={[makeAgent('master', 'exec-here')]}
          fetchRun={fetchRun}
          crossHomeChildren={[{ homeId: 'h_far', agent: child }]}
        />,
      )
      await act(async () => { await vi.advanceTimersByTimeAsync(10_000) })
      expect(fetchRun).toHaveBeenCalledTimes(2)
      const dialog = screen.getByRole('alertdialog')
      fireEvent.click(within(dialog).getByRole('button', { name: '打回' }))
      await act(async () => { await vi.advanceTimersByTimeAsync(0) })
      expect(invokeMock).toHaveBeenCalledWith('omt_call', {
        method: 'node/update', params: { homeId: 'h_far', nodeId: 'T-1', changes: { status: 'open' } },
      })
      expect(fetchRun).toHaveBeenCalledTimes(4)
      expect(screen.queryByRole('alertdialog')).toBeNull()
      await act(async () => { late.resolve(approval) })
      expect(screen.queryByRole('alertdialog')).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-151：跨工作区 run 的信任门裁决发往 item 所属的 home', async () => {
    const { AgentsPanel } = await import('../src/AgentsPanel')
    const master = makeAgent('a-m4', 'exec-m4')
    const cross = makeAgent('a-x4', 'exec-x4', {
      status: 'exited',
      attachment: 'none',
      parent: { homeId: 'h_here', agentId: 'a-m4' },
      execs: [makeExec('exec-x4', 'RUN-G')],
    })
    let farDetail: RunDetail = {
      run: { id: 'RUN-G', status: 'running' },
      items: [{ nodeId: 'T-G', state: 'awaiting_confirmation', attempts: 1, title: '远端待确认' }],
    }
    const fetchRun = vi.fn(async (_runId: string, homeId?: string) =>
      (homeId === 'h_far' ? farDetail : runDetail([])) as never)
    const calls: Array<Record<string, unknown>> = []
    invokeMock.mockImplementation(async (_cmd: string, args?: { method?: string; params?: Record<string, unknown> }) => {
      if (args?.method === 'run/report') {
        calls.push(args.params ?? {})
        farDetail = { run: { id: 'RUN-G', status: 'running' }, items: [{ nodeId: 'T-G', state: 'done', attempts: 1 }] }
        return {}
      }
      return {}
    })
    render(
      <AgentsPanel
        {...await basePanelProps()}
        homeId="h_here"
        fetchRun={fetchRun}
        agents={[master]}
        crossHomeChildren={[{ homeId: 'h_far', agent: cross }]}
        knownWorkspaces={[{ homeId: 'h_far', name: '远端项目' }]}
      />,
    )
    const dialog = await waitFor(() => screen.getByRole('alertdialog'))
    expect(dialog.textContent).toContain('远端待确认')
    expect(within(dialog).getByText('远端项目').title).toBe('h_far')
    fireEvent.click(within(dialog).getByRole('button', { name: '确认' }))
    // 修复前：裁决用面板当前的 homeId，会发往错误的 home
    await waitFor(() => expect(calls.length).toBeGreaterThan(0))
    expect(calls[0]).toMatchObject({ homeId: 'h_far', runId: 'RUN-G', nodeId: 'T-G', outcome: 'done' })
  })
})


describe('接管裁决：已删除节点的清除重试', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    invokeMock.mockReset()
  })
  afterEach(() => { vi.useRealTimers() })

  const tick = async (ms: number) => {
    await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
  }
  const props = () => ({
    agents: [makeAgent('cleanup', 'takeover', {
      status: 'exited',
      attachment: 'none',
      execs: [
        { ...makeExec('worker'), nodeId: 'T-1' },
        { ...makeExec('takeover'), mode: 'interactive', role: 'takeover', pendingStatusDecision: true },
      ],
    })],
    nodes: [],
    nodesLoaded: true,
    onUpdateNodeStatus: vi.fn(),
    onResolved: vi.fn(),
  })

  it('清除失败后退避重试，重渲染不重复发起，成功通知最新的回调', async () => {
    const { StatusDecisionDialog } = await import('../src/StatusDecisionDialog')
    invokeMock.mockRejectedValueOnce(new Error('busy')).mockResolvedValue(undefined)
    const initial = props()
    const { rerender } = render(<StatusDecisionDialog {...initial} />)
    await tick(0)
    expect(invokeMock).toHaveBeenCalledExactlyOnceWith('takeover_decision_clear', { execId: 'takeover' })
    const refreshed = props()
    rerender(<StatusDecisionDialog {...refreshed} />)
    await tick(999)
    expect(invokeMock).toHaveBeenCalledTimes(1)
    await tick(1)
    await tick(60_000)
    expect(invokeMock).toHaveBeenCalledTimes(2)
    expect(initial.onResolved).not.toHaveBeenCalled()
    expect(refreshed.onResolved).toHaveBeenCalledTimes(1)
    expect(refreshed.onUpdateNodeStatus).not.toHaveBeenCalled()
  })

  it('持续失败只自动尝试三次，之后显示可操作的重试入口', async () => {
    const { StatusDecisionDialog } = await import('../src/StatusDecisionDialog')
    invokeMock.mockRejectedValue(new Error('busy'))
    const initial = props()
    render(<StatusDecisionDialog {...initial} />)
    await tick(0)
    await tick(1000)
    await tick(2000)
    await tick(60_000)
    expect(invokeMock).toHaveBeenCalledTimes(3)
    expect(initial.onResolved).not.toHaveBeenCalled()
    invokeMock.mockResolvedValue(undefined)
    fireEvent.click(screen.getByRole('button', { name: '重试清除' }))
    await tick(0)
    expect(initial.onResolved).toHaveBeenCalledTimes(1)
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('节点重现或组件卸载会取消尚未发起的重试', async () => {
    const { StatusDecisionDialog } = await import('../src/StatusDecisionDialog')
    const clear = vi.fn().mockRejectedValue(new Error('busy'))
    invokeMock.mockImplementation((cmd: string, args: unknown) =>
      cmd === 'takeover_decision_clear' ? clear(args) : Promise.resolve({}))
    const initial = props()
    const { rerender, unmount } = render(<StatusDecisionDialog {...initial} />)
    await tick(0)
    expect(clear.mock.calls).toEqual([[{ execId: 'takeover' }]])
    rerender(
      <StatusDecisionDialog {...initial}
        nodes={[{ id: 'T-1', type: 'ticket', status: 'open', title: '已恢复', priority: 1 }]}
      />,
    )
    expect(screen.getByRole('dialog')).toBeTruthy()
    await tick(5000)
    expect(clear.mock.calls).toEqual([[{ execId: 'takeover' }]])
    rerender(<StatusDecisionDialog {...initial} />)
    await tick(0)
    unmount()
    await tick(5000)
    expect(clear.mock.calls).toEqual([[{ execId: 'takeover' }], [{ execId: 'takeover' }]])
  })
})

// ── U10：store 的终端会话生命周期（R13/F2）───────────────────────────────
describe('U10 store：终端重连与恢复', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    invokeMock.mockResolvedValue({})
  })

  it('F-TERM-26：refreshAgents 见到活动的交互式 exec 只登记条目（不占连接）', async () => {
    const interactiveAgent: AgentRecord = {
      ...makeAgent('agent-t1', 'exec-t1', { status: 'running' }),
      harness: 'claude',
      execs: [{
        ...makeAgent('agent-t1', 'exec-t1').execs[0],
        mode: 'interactive',
        role: 'master',
      }],
    }
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'agents_list') {
        return Promise.resolve({ agents: [interactiveAgent], agentSeq: 1, parseFailed: false })
      }
      return Promise.resolve({})
    })
    const { result } = await setupStore()
    await act(async () => {
      await result.current.selectHome({ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' })
    })
    // 条目登记为 reconnecting；store 绝不 attach（面板选中时才连接）
    expect(result.current.state.terminalSessions['exec-t1']).toEqual({
      execId: 'exec-t1',
      agentId: 'agent-t1',
      conn: 'reconnecting',
    })
    expect(invokeMock).not.toHaveBeenCalledWith('terminal_attach', expect.anything())
  })

  it('F-PB-1/F-TERM-26：重复 refreshAgents 绝不 attach（store 不占连接）', async () => {
    const interactiveAgent: AgentRecord = {
      ...makeAgent('agent-t9', 'exec-t9', { status: 'running' }),
      harness: 'claude',
      execs: [{
        ...makeAgent('agent-t9', 'exec-t9').execs[0],
        mode: 'interactive',
        role: 'master',
      }],
    }
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'agents_list') {
        return Promise.resolve({ agents: [interactiveAgent], agentSeq: 1, parseFailed: false })
      }
      return Promise.resolve({})
    })
    const { result } = await setupStore()
    await act(async () => {
      await result.current.selectHome({ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' })
    })
    // 多次非静默刷新（窗口聚焦 / 派发后重拉的形态）——store 从不占连接
    //（重复 attach 会踢掉面板的活跃连接）
    await act(async () => { await result.current.refreshAgents() })
    await act(async () => { await result.current.refreshAgents() })
    expect(invokeMock).not.toHaveBeenCalledWith('terminal_attach', expect.anything())
    expect(result.current.state.terminalSessions['exec-t9']?.conn).toBe('reconnecting')
  })

  it('resumeTerminalSession：成功后登记新会话并选中；失败返回 false', async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'terminal_resume') {
        return Promise.resolve({ execId: 'exec-new', agentId: 'agent-m1', runId: null, warnings: [] })
      }
      return Promise.resolve({})
    })
    const { result } = await setupStore()
    await act(async () => {
      await result.current.selectHome({ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' })
    })
    let ok = false
    await act(async () => {
      ok = await result.current.resumeTerminalSession('exec-old')
    })
    expect(ok).toBe(true)
    expect(result.current.state.terminalSessions['exec-new']).toEqual({
      execId: 'exec-new',
      agentId: 'agent-m1',
      conn: 'starting',
    })
    expect(result.current.state.terminalSessions['exec-old']).toBeUndefined()
    expect(result.current.state.selectedAgentId).toBe('agent-m1')

    // 失败路径
    invokeMock.mockImplementation((cmd: string) =>
      cmd === 'terminal_resume' ? Promise.reject('LAUNCH_FAILED: boom') : Promise.resolve({}),
    )
    let failed = true
    await act(async () => {
      failed = await result.current.resumeTerminalSession('exec-new')
    })
    expect(failed).toBe(false)
  })
})

// ── U12：父子嵌套 / 跨 home 标注 / 停止主 agent 询问（R30）──────────────

describe('U12 AgentsPanel：父子嵌套与停止询问', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    invokeMock.mockResolvedValue({})
    askMock.mockReset()
    askMock.mockResolvedValue(false)
  })

  it('子 agent 嵌套在主 agent 行下；跨 home 子行带「跨工作区」标注（不在图标栏时点名）', async () => {
    const master = makeAgent('a-master', 'exec-m1', { harness: 'claude' })
    master.execs[0].mode = 'interactive'
    const child = makeAgent('a-child', 'exec-c1', {
      harness: 'pi',
      parent: { homeId: 'h_here', agentId: 'a-master' },
    })
    const crossChild = makeAgent('a-cross', 'exec-c2', {
      harness: 'pi',
      parent: { homeId: 'h_here', agentId: 'a-master' },
    })
    await renderPanel({
      homeId: 'h_here',
      agents: [master, child],
      crossHomeChildren: [{ homeId: 'h_far', agent: crossChild }],
      knownHomeIds: ['h_here'],
      onStopAgent: noop,
    })
    // 同 home 子 agent 与跨 home 子 agent 都嵌套在主行下——递归结构：
    // 每行各有一个 .agent-nest 容器，三行都在最外层（主行）的容器内
    const nests = document.querySelectorAll('.agent-nest')
    expect(nests.length).toEqual(3)
    const outer = nests[0]
    expect(outer.querySelectorAll('.agent-row').length).toEqual(3)
    // 跨 home 子行带标注；h_far 不在图标栏 → 点名
    expect(screen.getByText('跨工作区·未在列表')).toBeTruthy()
    // 跨 home 子行不可选中（展示面）
    const crossRow = screen.getByText(`Agent a-cross`).closest('.agent-row')!
    expect(crossRow.classList.contains('foreign-row')).toBe(true)
  })

  it('父级已删除的子 agent 升顶层并标注；同 home 的孤儿子 agent 不再嵌套', async () => {
    const child = makeAgent('a-orphan-child', 'exec-oc', {
      harness: 'pi',
      parent: { homeId: 'h_here', agentId: 'a-gone' },
    })
    await renderPanel({
      homeId: 'h_here',
      agents: [child],
      crossHomeChildren: [],
      knownHomeIds: ['h_here'],
    })
    expect(screen.getByText('父级已删除')).toBeTruthy()
    // 顶层渲染：无子行（自己的 nest 块里只有一行）
    const nests = document.querySelectorAll('.agent-nest')
    expect(nests.length).toEqual(1)
    expect(nests[0].querySelectorAll('.agent-row').length).toEqual(1)
  })

  it('§89 F-TERM-112：父级已删除的本 home 子 agent 只渲染一次（正常分组 + 标注）', async () => {
    const child = makeAgent('a-dup', 'exec-dup', {
      harness: 'pi',
      parent: { homeId: 'h_home', agentId: 'a-gone' },
    })
    await renderPanel({
      homeId: 'h_home',
      agents: [child],
      crossHomeChildren: [],
      knownHomeIds: ['h_home'],
    })
    expect(screen.getByText('父级已删除')).toBeTruthy()
    expect(document.querySelectorAll('.agent-row').length).toEqual(1)
  })

  it('§89 F-TERM-112：orphan 状态的子 agent 嵌套在父行下，不在顶层重复', async () => {
    const master = makeAgent('a-orp-m', 'exec-orp-m', { harness: 'claude' })
    const orphanKid = makeAgent('a-orp-k', 'exec-orp-k', {
      harness: 'pi',
      attachment: 'orphan',
      parent: { homeId: 'h_home', agentId: 'a-orp-m' },
    })
    await renderPanel({
      homeId: 'h_home',
      agents: [master, orphanKid],
      crossHomeChildren: [],
    })
    const nests = document.querySelectorAll('.agent-nest')
    expect(nests.length).toEqual(2)
    const outer = nests[0]
    expect(outer.querySelectorAll('.agent-row').length).toEqual(2)
    expect(document.querySelectorAll('.agent-row').length).toEqual(2)
  })

  it('§95 F-TERM-131(3)：已结束主 agent 下运行中的子 agent 不留空的「运行中」标签（R30 形态）', async () => {
    const master = makeAgent('a-r30', 'exec-r30m', {
      harness: 'claude',
      status: 'exited',
      attachment: 'none',
    })
    const runningKid = makeAgent('a-r30k', 'exec-r30k', {
      harness: 'pi',
      status: 'running',
      attachment: 'live',
      parent: { homeId: 'h_home', agentId: 'a-r30' },
    })
    await renderPanel({
      homeId: 'h_home',
      agents: [master, runningKid],
      crossHomeChildren: [],
    })
    expect(screen.getByText('Agent a-r30k')).toBeTruthy()
    expect(screen.queryByText('运行中')).toBeNull()
    expect(screen.getByText('已结束')).toBeTruthy()
  })

  it('§95 F-TERM-131(3)：嵌套的孤儿子 agent 不留空的「不受控」标签', async () => {
    const master = makeAgent('a-orp3', 'exec-orp3m', {
      harness: 'claude',
      status: 'running',
      attachment: 'live',
    })
    const orphanKid = makeAgent('a-orp3k', 'exec-orp3k', {
      harness: 'pi',
      attachment: 'orphan',
      parent: { homeId: 'h_home', agentId: 'a-orp3' },
    })
    await renderPanel({
      homeId: 'h_home',
      agents: [master, orphanKid],
      crossHomeChildren: [],
    })
    expect(screen.getByText('Agent a-orp3k')).toBeTruthy()
    expect(screen.queryByText('不受控（执行进程已丢失）')).toBeNull()
    expect(screen.getByText('运行中')).toBeTruthy()
  })

  it('§93 F-TERM-130(3)/V2：子 agent 全嵌套时不留空的「已结束」标签', async () => {
    const master = makeAgent('a-v2m', 'exec-v2m', {
      harness: 'claude',
      status: 'running',
      attachment: 'live',
    })
    const finishedKid = makeAgent('a-v2k', 'exec-v2k', {
      harness: 'pi',
      status: 'exited',
      parent: { homeId: 'h_home', agentId: 'a-v2m' },
    })
    await renderPanel({
      homeId: 'h_home',
      agents: [master, finishedKid],
      crossHomeChildren: [],
    })
    // 嵌套行存在；「已结束」分组为空——标签不得渲染（回退到 groups.X.length
    // 的变异在此失败）
    expect(screen.getByText('Agent a-v2k')).toBeTruthy()
    expect(screen.queryByText('已结束')).toBeNull()
  })

  it('§91 F-TERM-126：跨 home 子 agent 与本地父级 agentId 撞车不崩（visited 守卫）', async () => {
    const local = makeAgent('a-collide', 'exec-local', { harness: 'claude' })
    // 跨 home 子 agent 的 id 与本地 agent 相同（拷贝/复制 agent 目录的形态）
    const cross = makeAgent('a-collide', 'exec-cross', {
      harness: 'pi',
      parent: { homeId: 'h_home', agentId: 'a-collide' },
    })
    await renderPanel({
      homeId: 'h_home',
      agents: [local],
      crossHomeChildren: [{ homeId: 'h_far', agent: cross }],
      knownHomeIds: ['h_home'],
    })
    // 不抛 RangeError（无限递归），行照常渲染
    expect(document.querySelectorAll('.agent-row').length).toBeGreaterThanOrEqual(2)
    expect(screen.getByText('跨工作区·未在列表')).toBeTruthy()
  })

  it('§89 F-TERM-112：孙辈递归嵌套（子 agent 的子 agent 也显示）', async () => {
    const master = makeAgent('a-g0', 'exec-g0', { harness: 'claude' })
    const kid = makeAgent('a-g1', 'exec-g1', {
      harness: 'pi',
      parent: { homeId: 'h_home', agentId: 'a-g0' },
    })
    const grandkid = makeAgent('a-g2', 'exec-g2', {
      harness: 'pi',
      status: 'running',
      attachment: 'live',
      parent: { homeId: 'h_home', agentId: 'a-g1' },
    })
    await renderPanel({
      homeId: 'h_home',
      agents: [master, kid, grandkid],
      crossHomeChildren: [],
    })
    // 三行都渲染（修复前孙辈完全不可见），grandkid 在嵌套结构里
    expect(document.querySelectorAll('.agent-row').length).toEqual(3)
    const kidRow = screen.getByText('Agent a-g2').closest('.agent-row')!
    expect(kidRow.closest('.agent-nest')).not.toBeNull()
  })

  it.each([
    { harness: 'claude', stopChildren: false },
    { harness: 'claude', stopChildren: true },
    { harness: 'codex', stopChildren: false },
    { harness: 'codex', stopChildren: true },
  ])('R30/U19：停止 $harness 主控，按选择处理本地和跨工作区子 agent（stopChildren=$stopChildren）', async ({ harness, stopChildren }) => {
    askMock.mockResolvedValue(stopChildren)
    const onStopAgent = vi.fn()
    const master = makeAgent('a-master', 'exec-master', { harness })
    master.execs[0].mode = 'interactive'
    master.execs[0].role = 'master'
    const parent = { homeId: 'h_here', agentId: master.id }
    const local = makeAgent('a-local', 'exec-local', { harness: 'pi', parent })
    const remote = makeAgent('a-remote', 'exec-remote', { harness: 'claude', parent })
    const done = makeAgent('a-done', 'exec-done', { status: 'exited', parent })
    const unrelated = makeAgent('a-other', 'exec-other')
    await renderPanel({
      homeId: 'h_here',
      agents: [master, local, done, unrelated],
      crossHomeChildren: [{ homeId: 'h_elsewhere', agent: remote }],
      onStopAgent,
    })

    const row = within(screen.getByText(master.displayName).closest<HTMLElement>('.agent-row')!)
    fireEvent.click(row.getByRole('button', { name: '终止' }))
    fireEvent.click(row.getByRole('button', { name: '确认终止' }))
    await waitFor(() => expect(askMock).toHaveBeenCalledTimes(1))
    expect(askMock.mock.calls[0][0]).toContain('2 个运行中的子 agent')
    const expected = stopChildren ? ['exec-local', 'exec-master', 'exec-remote'] : ['exec-master']
    await waitFor(() => expect(onStopAgent.mock.calls.map(([id]) => id).sort()).toEqual(expected))
  })

  it('F-TERM-152：询问框打不开时不停任何 agent，错误上屏', async () => {
    askMock.mockRejectedValue('dialog.message not allowed')
    const onStopAgent = vi.fn()
    const master = makeAgent('a-master4', 'exec-m4', { harness: 'claude' })
    master.execs[0].mode = 'interactive'
    const kid = makeAgent('a-k4', 'exec-k4', {
      harness: 'pi',
      parent: { homeId: 'h_here', agentId: 'a-master4' },
    })
    await renderPanel({
      homeId: 'h_here',
      agents: [master, kid],
      onStopAgent,
      fetchRun: vi.fn().mockResolvedValue(runDetail([])),
    })
    fireEvent.click(screen.getAllByRole('button', { name: '终止' })[0])
    fireEvent.click(screen.getByRole('button', { name: '确认终止' }))
    expect(await screen.findByText(/无法询问是否一并停止子 agent.*dialog\.message not allowed/)).toBeTruthy()
    expect(onStopAgent).not.toHaveBeenCalled()
  })

  it('没有运行中子 agent 的主 agent 停止时不询问', async () => {
    const onStopAgent = vi.fn()
    const master = makeAgent('a-solo', 'exec-s1', { harness: 'claude' })
    master.execs[0].mode = 'interactive'
    await renderPanel({
      homeId: 'h_here',
      agents: [master],
      onStopAgent,
      fetchRun: vi.fn().mockResolvedValue(runDetail([])),
    })
    fireEvent.click(screen.getByRole('button', { name: '终止' }))
    fireEvent.click(screen.getByRole('button', { name: '确认终止' }))
    await waitFor(() => expect(onStopAgent).toHaveBeenCalledWith('exec-s1'))
    expect(askMock).not.toHaveBeenCalled()
  })
})
