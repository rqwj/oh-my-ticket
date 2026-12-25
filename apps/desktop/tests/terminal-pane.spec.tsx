// @vitest-environment jsdom
/**
 * U8 / KTD15：TerminalPane——attach 契约（Channel 推流 → xterm write）、
 * R28 状态机（attached / exit / stale / evicted）、快照期间暂停输入转发、
 * resize 防抖 150ms、按键映射接线、execId 缓存实例跨切换保持（同一 Terminal
 * 对象）。xterm 经 terminalCache mock（jsdom 无法承载真实渲染循环）。
 */
import '@testing-library/jest-dom/vitest'
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest'
import { cleanup, fireEvent, render, screen, act, waitFor } from '@testing-library/react'
import type { Terminal } from '@xterm/xterm'

afterEach(cleanup)

// vi.hoisted：mock 工厂与测试体共享的 holder（先于工厂求值）
const { invokeMock, channelRegistry, observerRegistry, ackRegistry } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  channelRegistry: {
    instances: [] as Array<{ onmessage: ((message: unknown) => void) | null; send: (message: unknown) => void }>,
  },
  observerRegistry: {
    callbacks: [] as Array<() => void>,
  },
  ackRegistry: { mock: undefined as undefined | ((...args: unknown[]) => Promise<void>) },
}))
// §3.6.8：类定义收在工厂内（vi.mock 工厂先于模块体求值，外部声明踩 TDZ）
vi.mock('@tauri-apps/api/core', () => {
  class ChannelMock {
    onmessage: ((message: unknown) => void) | null = null
    constructor() {
      channelRegistry.instances.push(this)
    }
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

const attachMock = vi.fn()
const writeMock = vi.fn()
const resizeMock = vi.fn()
const detachMock = vi.fn()
const screenMock = vi.fn().mockResolvedValue('')
vi.mock('../src/bridge', async importOriginal => {
  const original = await importOriginal<typeof import('../src/bridge')>()
  return {
    ...original,
    terminalAttach: (...args: Parameters<typeof original.terminalAttach>) => attachMock(...args),
    terminalWrite: (...args: Parameters<typeof original.terminalWrite>) => writeMock(...args),
    terminalResize: (...args: Parameters<typeof original.terminalResize>) => resizeMock(...args),
    terminalDetach: (...args: Parameters<typeof original.terminalDetach>) => detachMock(...args),
    terminalAck: (...args: unknown[]) => ackRegistry.mock?.(...args) ?? Promise.resolve(undefined),
    terminalScreen: (...args: Parameters<typeof original.terminalScreen>) => screenMock(...args),
  }
})

/** 假 Terminal：记录 write/onData/handler，跨挂载按 execId 复用（模拟缓存）。 */
class FakeTerminal {
  static byExec = new Map<string, FakeTerminal>()
  writes: Array<string | Uint8Array> = []
  dataHandlers: Array<(data: string) => void> = []
  keyHandlers: Array<(event: unknown) => boolean> = []
  cols = 80
  rows = 24
  /** F-TERM-138：模拟 xterm 6.0.0 解析抛错后 WriteBuffer 卡死——写回调永不落地 */
  stuck = false
  onData(handler: (data: string) => void) {
    this.dataHandlers.push(handler)
    return {
      dispose: () => {
        this.dataHandlers = this.dataHandlers.filter(h => h !== handler)
      },
    }
  }
  attachCustomKeyEventHandler(handler: (event: unknown) => boolean) {
    this.keyHandlers.push(handler)
    return {
      dispose: () => {
        this.keyHandlers = this.keyHandlers.filter(h => h !== handler)
      },
    }
  }
  write(data: string | Uint8Array, callback?: () => void) {
    this.writes.push(data)
    if (!this.stuck) callback?.()
  }
  open() {/* jsdom：无渲染 */}
  dispose() {/* 由缓存管理 */}
}

let fitCalls = 0
const offsets = new Map<string, { offset: number; hasContent: boolean }>()
const acquireMock = vi.fn((execId: string, _harness: string, _parent: HTMLElement) => {
  let fake = FakeTerminal.byExec.get(execId)
  if (!fake) {
    fake = new FakeTerminal()
    FakeTerminal.byExec.set(execId, fake)
  }
  if (!offsets.has(execId)) offsets.set(execId, { offset: 0, hasContent: false })
  return {
    terminal: fake as unknown as Terminal,
    fit: {
      fit: () => { fitCalls += 1 },
    },
    container: document.createElement('div'),
    get offset() { return offsets.get(execId)!.offset },
    get hasContent() { return offsets.get(execId)!.hasContent },
  }
})
const hideMock = vi.fn()
const dropMock = vi.fn((execId: string) => {
  FakeTerminal.byExec.delete(execId)
  offsets.delete(execId)
})
vi.mock('../src/terminalCache', () => ({
  dropTerminal: (...args: unknown[]) => dropMock(...(args as [string])),
  acquireTerminal: (...args: unknown[]) => acquireMock(...(args as [string, string, HTMLElement])),
  hideTerminal: (...args: unknown[]) => hideMock(...(args as [string])),
  noteOffset: (execId: string, offset: number, hasContent?: boolean) => {
    const entry = offsets.get(execId)
    if (entry) {
      entry.offset = offset
      if (hasContent !== undefined) entry.hasContent = hasContent
      else entry.hasContent = true
    }
  },
  offsetOf: (execId: string) => offsets.get(execId)?.offset ?? 0,
  hasContent: (execId: string) => offsets.get(execId)?.hasContent ?? false,
}))

import { SNAPSHOT_OFFSET, TerminalPane, WRITE_STALL_MS, type TerminalConn } from '../src/TerminalPane'

const ackMock = vi.fn().mockResolvedValue(undefined)
ackRegistry.mock = (...args: unknown[]) => ackMock(args[0] as string, args[1] as number, args[2] as number)

function renderPane(over: {
  execId?: string
  harness?: string
  conn?: TerminalConn
  role?: 'worker' | 'master' | 'takeover'
  onResumeSession?: (execId: string) => void
  onConnChange?: TerminalPaneProps0['onConnChange']
  onOpenPolicySettings?: () => void
} = {}) {
  const onConnChange = over.onConnChange ?? vi.fn()
  const utils = render(
    <TerminalPane
      execId={over.execId ?? 'exec-1'}
      harness={over.harness ?? 'claude'}
      conn={over.conn ?? 'starting'}
      role={over.role}
      onOpenPolicySettings={over.onOpenPolicySettings}
      onConnChange={onConnChange}
      onResumeSession={over.onResumeSession}
    />,
  )
  return { ...utils, onConnChange }
}
type TerminalPaneProps0 = Parameters<typeof TerminalPane>[0]

/** 发 ReplayEnd 并等写链微任务落地（暂停解除发生在 write 回调里）。 */
async function unpauseViaReplayEnd() {
  act(() => {
    lastChannel().send({ type: 'replayEnd' })
  })
  await new Promise(resolve => setTimeout(resolve, 30))
}

/** 伪造了 setInterval 时 waitFor 的轮询不跑——用真实 setTimeout 轮询条件 */
async function settle(check: () => boolean) {
  for (let i = 0; i < 100 && !check(); i++) {
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 10)) })
  }
  expect(check()).toBe(true)
}

function lastChannel() {
  const channel = channelRegistry.instances[channelRegistry.instances.length - 1]
  if (!channel) throw new Error('没有创建 Channel')
  return channel
}

beforeEach(() => {
  vi.clearAllMocks()
  channelRegistry.instances.length = 0
  FakeTerminal.byExec.clear()
  offsets.clear()
  fitCalls = 0
  invokeMock.mockImplementation((cmd: string) => {
    if (cmd === 'terminal_attach') {
      return Promise.resolve({ status: 'attached', offset: 0 })
    }
    return Promise.resolve({})
  })
  attachMock.mockResolvedValue({ status: 'attached', offset: 0, generation: 7 })
  writeMock.mockResolvedValue(undefined)
  resizeMock.mockResolvedValue(undefined)
  detachMock.mockResolvedValue(undefined)
  // jsdom 没有 ResizeObserver：默认 no-op 替身（resize 用例手动触发回调）
  observerRegistry.callbacks.length = 0
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(callback: () => void) {
        observerRegistry.callbacks.push(callback)
      }
      observe() {}
      disconnect() {}
      unobserve() {}
    },
  )
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('TerminalPane', () => {
  it('R21/AE3：派发授权未开启时主 agent 面板提示并指向派发策略；takeover 不提示', async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'desktop_settings_get') {
        return Promise.resolve({
          settings: { desktopMaxDurationSec: 7200, interactiveMaxDurationSec: null, terminalMasterDispatch: false },
          defaults: {}, source: 'default', path: '/d.json', warning: null,
        })
      }
      if (cmd === 'terminal_attach') return Promise.resolve({ status: 'attached', offset: 0, generation: 7 })
      return Promise.resolve({})
    })
    const openPolicy = vi.fn()
    renderPane({ onOpenPolicySettings: openPolicy })
    const banner = await screen.findByText(/派发授权未开启/, { exact: false })
    expect(banner).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '打开派发策略' }))
    expect(openPolicy).toHaveBeenCalledTimes(1)
    // 关掉提示后不再出现
    fireEvent.click(screen.getByRole('button', { name: '知道了' }))
    expect(screen.queryByText(/派发授权未开启/)).not.toBeInTheDocument()
  })

  it('R21：terminalMasterDispatch 开启时不显示提示；takeover 面板一律不提示', async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'desktop_settings_get') {
        return Promise.resolve({
          settings: { desktopMaxDurationSec: 7200, interactiveMaxDurationSec: null, terminalMasterDispatch: true },
          defaults: {}, source: 'default', path: '/d.json', warning: null,
        })
      }
      if (cmd === 'terminal_attach') return Promise.resolve({ status: 'attached', offset: 0, generation: 7 })
      return Promise.resolve({})
    })
    const openPolicy = vi.fn()
    renderPane({ onOpenPolicySettings: openPolicy })
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    await new Promise(resolve => setTimeout(resolve, 20))
    expect(screen.queryByText(/派发授权未开启/)).not.toBeInTheDocument()
    // takeover：不适用主 agent 授权提示（受嵌套闸门约束）
    renderPane({ role: 'takeover', onOpenPolicySettings: openPolicy, execId: 'exec-2' })
    await waitFor(() => expect(attachMock).toHaveBeenCalled())
    expect(screen.queryByText(/派发授权未开启/)).not.toBeInTheDocument()
    expect(openPolicy).not.toHaveBeenCalled()
  })

  it('attaches and pipes channel bytes into the terminal; status becomes 已连接', async () => {
    const { onConnChange } = renderPane()
    await waitFor(() =>
      // F-TERM-138：无内容的新实例请求快照，不整段回放历史
      expect(attachMock).toHaveBeenCalledWith(expect.objectContaining({ execId: 'exec-1', lastOffset: SNAPSHOT_OFFSET })),
    )
    await waitFor(() => expect(onConnChange).toHaveBeenCalledWith('exec-1', 'attached'))
    expect(screen.getByText('已连接')).toBeInTheDocument()

    const fake = FakeTerminal.byExec.get('exec-1')!
    const bytes = new TextEncoder().encode('hello')
    act(() => {
      lastChannel().send(bytes.buffer)
    })
    await waitFor(() => expect(fake.writes).toContainEqual(bytes))
  })

  it('F-TERM-25：重挂载（execId 切回）不叠加 onData 监听——按键只写一遍', async () => {
    const first = renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    await unpauseViaReplayEnd()
    const fake = FakeTerminal.byExec.get('exec-1')!
    act(() => {
      fake.dataHandlers.forEach(h => h('x'))
    })
    await waitFor(() => expect(writeMock).toHaveBeenCalledTimes(1))
    // 卸载 → 重挂同一 execId：旧监听已 dispose，总数回到 1
    first.unmount()
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    await unpauseViaReplayEnd()
    writeMock.mockClear()
    act(() => {
      fake.dataHandlers.forEach(h => h('x'))
    })
    await waitFor(() => expect(writeMock).toHaveBeenCalledTimes(1))
  })

  it('F-TERM-27：防抖回调先 fit 再上报 resize（非 80×24）', async () => {
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    vi.useFakeTimers()
    try {
      const fake = FakeTerminal.byExec.get('exec-1')!
      fake.cols = 132
      fake.rows = 41
      observerRegistry.callbacks.at(-1)!()
      act(() => {
        vi.advanceTimersByTime(160)
      })
      expect(fitCalls).toBeGreaterThanOrEqual(1)
      expect(resizeMock).toHaveBeenCalledWith('exec-1', 7, 132, 41)
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-138：xterm 写回调超时不落地 → 丢弃卡死实例、以快照重新 attach，新实例照常写入', async () => {
    // 只伪造看门狗用到的 setInterval 与时钟（waitFor 仍走真实 setTimeout）
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'Date'] })
    try {
      renderPane()
      await settle(() => screen.queryByText('已连接') !== null)
      const stuckFake = FakeTerminal.byExec.get('exec-1')!
      stuckFake.stuck = true
      act(() => {
        lastChannel().send({ type: 'hello', offset: 100 })
        lastChannel().send(new TextEncoder().encode('lost').buffer as ArrayBuffer)
      })
      await settle(() => stuckFake.writes.length > 0)
      act(() => {
        vi.advanceTimersByTime(WRITE_STALL_MS - 1_000)
      })
      expect(dropMock).not.toHaveBeenCalled()
      act(() => {
        vi.advanceTimersByTime(3_000)
      })
      expect(dropMock).toHaveBeenCalledWith('exec-1')
      await settle(() => attachMock.mock.calls.length === 2)
      // 卡死实例的缓存偏移（104）不再沿用：新实例无内容 → 快照路径
      expect(attachMock).toHaveBeenLastCalledWith(expect.objectContaining({ execId: 'exec-1', lastOffset: SNAPSHOT_OFFSET }))
      const freshFake = FakeTerminal.byExec.get('exec-1')!
      expect(freshFake).not.toBe(stuckFake)
      const bytes = new TextEncoder().encode('again')
      act(() => {
        lastChannel().send(bytes.buffer as ArrayBuffer)
      })
      await settle(() => freshFake.writes.length > 0)
      expect(freshFake.writes).toContainEqual(bytes)
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-138：写回调按时落地时看门狗不触发', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'Date'] })
    try {
      renderPane()
      await settle(() => screen.queryByText('已连接') !== null)
      const fake = FakeTerminal.byExec.get('exec-1')!
      act(() => {
        lastChannel().send(new TextEncoder().encode('fine').buffer as ArrayBuffer)
      })
      await settle(() => fake.writes.length > 0)
      act(() => {
        vi.advanceTimersByTime(WRITE_STALL_MS * 3)
      })
      expect(dropMock).not.toHaveBeenCalled()
      expect(attachMock).toHaveBeenCalledTimes(1)
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-39：「接管」触发真正的重连（attach 再次发起）', async () => {
    renderPane()
    await waitFor(() => expect(attachMock).toHaveBeenCalledTimes(1))
    act(() => {
      lastChannel().send({ type: 'evicted' })
    })
    expect(await screen.findByText('已在别处连接')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '接管' }))
    await waitFor(() => expect(attachMock).toHaveBeenCalledTimes(2))
  })

  it('F-TERM-40(2)：已结束（exitInfo 传入）不 attach；stale 映射终态', async () => {
    renderPane({
      conn: 'exited',
      exitInfo: { code: 0, killReason: null },
    })
    await waitFor(() => expect(screen.getByText('正常退出')).toBeInTheDocument())
    expect(attachMock).not.toHaveBeenCalled()
    // screen 回放路径（缓存无内容）
    await waitFor(() => expect(screenMock).toHaveBeenCalledWith('exec-1'))
  })

  it('exit frame (code 1) → 异常退出 + 恢复会话入口', async () => {
    const resume = vi.fn()
    renderPane({ conn: 'attached', onResumeSession: resume })
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    act(() => {
      lastChannel().send({ type: 'exit', code: 1, killReason: null })
    })
    expect(await screen.findByText('异常退出')).toBeInTheDocument()
    expect(screen.getByText('退出码 1')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '恢复会话' }))
    expect(resume).toHaveBeenCalledWith('exec-1')
  })

  it('maxduration exit → 被时长上限终止', async () => {
    renderPane({ conn: 'attached' })
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    act(() => {
      lastChannel().send({ type: 'exit', code: null, killReason: 'maxduration' })
    })
    expect(await screen.findByText('被时长上限终止')).toBeInTheDocument()
  })

  it('stale attach result → 无法恢复', async () => {
    attachMock.mockResolvedValue({ status: 'stale' })
    const { onConnChange } = renderPane()
    await waitFor(() => expect(screen.getByText(/无法恢复/)).toBeInTheDocument())
    expect(onConnChange).toHaveBeenCalledWith('exec-1', 'unrecoverable')
  })

  it('evicted → 已在别处连接 + 接管按钮', async () => {
    renderPane({ conn: 'attached' })
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    act(() => {
      lastChannel().send({ type: 'evicted' })
    })
    expect(await screen.findByText('已在别处连接')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '接管' })).toBeInTheDocument()
  })

  it('F-TERM-85：快照路径（无 ReplayEnd）attach 后输入仍可用——SnapshotEnd 落地即解除暂停', async () => {
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    const fake = FakeTerminal.byExec.get('exec-1')!
    // attach 起暂停；走快照路径（Begin..End，没有 ReplayEnd）
    act(() => {
      lastChannel().send({ type: 'snapshotBegin' })
      lastChannel().send(new TextEncoder().encode('screen').buffer as ArrayBuffer)
      lastChannel().send({ type: 'snapshotEnd', offset: 42 })
    })
    await new Promise(resolve => setTimeout(resolve, 50))
    act(() => {
      fake.dataHandlers.forEach(h => h('after-snapshot'))
    })
    await waitFor(() =>
      expect(writeMock).toHaveBeenCalledWith('exec-1', 7, new TextEncoder().encode('after-snapshot')),
    )
  })

  it('快照结束帧写回前的实时字节计入重连偏移，输入仍暂停到写回', async () => {
    const first = renderPane()
    await screen.findByText('已连接')
    const fake = FakeTerminal.byExec.get('exec-1')!
    const snapshot = new TextEncoder().encode('screen')
    const live = new TextEncoder().encode('新ab')
    act(() => {
      lastChannel().send({ type: 'hello', offset: 10 })
      lastChannel().send({ type: 'replayEnd' })
      lastChannel().send({ type: 'snapshotBegin' })
      lastChannel().send(snapshot.buffer)
    })
    await waitFor(() => expect(fake.writes).toContainEqual(snapshot))
    expect(offsets.get('exec-1')?.offset).toBe(10)

    // 让结束标记卡在 xterm 写链上，模拟渲染慢于 Channel 收帧。
    let finishSnapshot: (() => void) | undefined
    vi.spyOn(fake, 'write').mockImplementationOnce((data, done) => {
      fake.writes.push(data)
      finishSnapshot = done
    })
    act(() => lastChannel().send({ type: 'snapshotEnd', offset: 100 }))
    await waitFor(() => expect(finishSnapshot).toBeDefined())
    act(() => {
      lastChannel().send(live.buffer)
      fake.dataHandlers.forEach(h => h('\x1b[?1;2c'))
    })
    expect(writeMock).not.toHaveBeenCalled()
    expect(offsets.get('exec-1')?.offset).toBe(105)

    act(() => finishSnapshot!())
    await waitFor(() => expect(fake.writes).toContainEqual(live))
    act(() => fake.dataHandlers.forEach(h => h('ok')))
    expect(writeMock).toHaveBeenCalledWith('exec-1', 7, new TextEncoder().encode('ok'))
    first.unmount()
    renderPane()
    await screen.findByText('已连接')
    expect(attachMock).toHaveBeenLastCalledWith(expect.objectContaining({ lastOffset: 105 }))
  })

  it('F-TERM-94：exit 帧 killReason=user 显示正常退出（与列表推导一致）', async () => {
    renderPane({ conn: 'attached' })
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    act(() => {
      lastChannel().send({ type: 'exit', code: null, killReason: 'user' })
    })
    expect(await screen.findByText('正常退出')).toBeInTheDocument()
    // 对照：maxduration 仍是异常退出（同一状态条的区分度）
    const utils = renderPane({ conn: 'attached' })
    await waitFor(() => expect(screen.getAllByText('已连接').length).toBeGreaterThan(0))
    act(() => {
      channelRegistry.instances[channelRegistry.instances.length - 1].send({
        type: 'exit',
        code: null,
        killReason: 'maxduration',
      })
    })
    expect(await screen.findByText('被时长上限终止')).toBeInTheDocument()
    utils.unmount()
  })

  it('F-TERM-87：hello 帧携带代号——回放期（attach resolve 前）的 ack 不再带代 0', async () => {
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    // hello（首帧）先于 attach resolve 到达：前端应立即采用帧内代号
    act(() => {
      lastChannel().send({ type: 'hello', offset: 0, generation: 12 })
    })
    // 推超过 ack 批量的数据 → write 回调触发 terminal_ack，须带代 12
    const chunk = new Uint8Array(160 * 1024)
    act(() => {
      lastChannel().send(chunk.buffer as ArrayBuffer)
    })
    await waitFor(() =>
      expect(ackMock).toHaveBeenCalledWith('exec-1', 12, expect.any(Number)),
    )
  })

  it('F-TERM-70：attach resolve 的瞬时 offset 不覆盖帧累计的偏移', async () => {
    attachMock.mockResolvedValue({ status: 'attached', offset: 999, generation: 3 })
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    // Hello 起点 + 一段 Data——帧到达后累计偏移应保持，不被 resolve 的 999 覆盖
    act(() => {
      lastChannel().send({ type: 'hello', offset: 10 })
      lastChannel().send(new TextEncoder().encode('abcde').buffer as ArrayBuffer)
    })
    await new Promise(resolve => setTimeout(resolve, 50))
    // 卸载重挂：下次 attach 的 lastOffset 用缓存累计值（15），而不是 resolve
    // 带回的瞬时 999（F-TERM-70 回退时此处断言失败）
    const utils = renderPane()
    utils.unmount()
    attachMock.mockClear()
    renderPane()
    await waitFor(() => expect(attachMock).toHaveBeenCalled())
    expect(attachMock).toHaveBeenCalledWith(expect.objectContaining({ lastOffset: 15 }))
  })

  it('F-TERM-37：回放期间暂停输入转发（attach 起即暂停），replayEnd 落地后恢复', async () => {
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    const fake = FakeTerminal.byExec.get('exec-1')!
    // attach 已发出但 ReplayEnd 未到——onData 不得转发（回放中 DA/DSR 不应答）
    act(() => {
      fake.dataHandlers.forEach(h => h('\x1b[?1;2c'))
    })
    await new Promise(resolve => setTimeout(resolve, 20))
    expect(writeMock).not.toHaveBeenCalled()
    act(() => {
      lastChannel().send({ type: 'replayEnd' })
    })
    await new Promise(resolve => setTimeout(resolve, 20))
    act(() => {
      fake.dataHandlers.forEach(h => h('ok'))
    })
    await waitFor(() => expect(writeMock).toHaveBeenCalledWith('exec-1', 7, new TextEncoder().encode('ok')))
  })

  it('F-TERM-37（旧用例，保留）：replayEnd 之后再转发', async () => {
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    const fake = FakeTerminal.byExec.get('exec-1')!
    act(() => {
      lastChannel().send({ type: 'replayEnd' })
    })
    await new Promise(resolve => setTimeout(resolve, 10))
    act(() => {
      fake.dataHandlers.forEach(h => h('after-replay'))
    })
    await waitFor(() => expect(writeMock).toHaveBeenCalledWith('exec-1', 7, new TextEncoder().encode('after-replay')))
  })

  it('forwards onData to terminal_write, paused during snapshot restore', async () => {
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    await unpauseViaReplayEnd()
    const fake = FakeTerminal.byExec.get('exec-1')!

    act(() => {
      fake.dataHandlers.forEach(h => h('a'))
    })
    await waitFor(() => expect(writeMock).toHaveBeenCalled())
    writeMock.mockClear()

    // 快照恢复期间：onData 不转发（DA/DSR 应答不进 agent）
    act(() => {
      lastChannel().send({ type: 'snapshotBegin' })
      fake.dataHandlers.forEach(h => h('\x1b[?1;2c'))
    })
    expect(writeMock).not.toHaveBeenCalled()
    act(() => {
      lastChannel().send({ type: 'snapshotEnd', offset: 42 })
    })
    // 快照结束 + 宽限期后恢复转发
    await new Promise(resolve => setTimeout(resolve, 80))
    act(() => {
      fake.dataHandlers.forEach(h => h('b'))
    })
    await waitFor(() => expect(writeMock).toHaveBeenCalled())
  })

  it('shift+enter uses the harness keymap (claude → ESC CR)', async () => {
    renderPane({ harness: 'claude' })
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    await unpauseViaReplayEnd()
    const fake = FakeTerminal.byExec.get('exec-1')!
    const handler = fake.keyHandlers[fake.keyHandlers.length - 1]
    // §100 F-TERM-135：xterm 约定 false = 不再处理——Shift+Enter 自行发送并
    // 拦下 xterm（否则多发 \r）；其他键交还 xterm（返回 true）
    let handled: boolean | undefined
    act(() => {
      handled = handler({ type: 'keydown', key: 'Enter', shiftKey: true, ctrlKey: false, altKey: false, metaKey: false })
    })
    expect(handled).toBe(false)
    expect(handler({ type: 'keydown', key: 'ArrowUp', shiftKey: false, ctrlKey: false, altKey: false, metaKey: false })).toBe(true)
    await waitFor(() => expect(writeMock).toHaveBeenCalledWith('exec-1', 7, new TextEncoder().encode('\x1b\r')))
  })

  it('debounces resize to one terminal_resize per 150ms window', async () => {
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    const fake = FakeTerminal.byExec.get('exec-1')!
    fake.cols = 100
    fake.rows = 30
    // F-TERM-76：attach 落定时补发一次 fit+resize——先等它落地并清零，
    // 防抖窗口内只数防抖那次
    await new Promise(resolve => setTimeout(resolve, 30))
    resizeMock.mockClear()
    vi.useFakeTimers()
    try {
      // 同一 150ms 窗口内连续两次尺寸变化：只发一次 terminal_resize
      observerRegistry.callbacks.at(-1)!()
      observerRegistry.callbacks.at(-1)!()
      act(() => {
        vi.advanceTimersByTime(160)
      })
      expect(resizeMock).toHaveBeenCalledTimes(1)
      expect(resizeMock).toHaveBeenCalledWith('exec-1', 7, 100, 30)
      // 下一窗口再次触发照常工作
      resizeMock.mockClear()
      fake.cols = 120
      observerRegistry.callbacks.at(-1)!()
      act(() => {
        vi.advanceTimersByTime(160)
      })
      expect(resizeMock).toHaveBeenCalledTimes(1)
      expect(resizeMock).toHaveBeenCalledWith('exec-1', 7, 120, 30)
    } finally {
      vi.useRealTimers()
    }
  })

  it('keeps the same terminal instance across execId switches', async () => {
    const first = renderPane({ execId: 'exec-a' })
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    const fakeA = FakeTerminal.byExec.get('exec-a')!
    first.rerender(
      <TerminalPane execId="exec-b" harness="claude" conn="starting" onConnChange={vi.fn()} />,
    )
    await waitFor(() => expect(FakeTerminal.byExec.get('exec-b')).toBeDefined())
    first.rerender(
      <TerminalPane execId="exec-a" harness="claude" conn="attached" onConnChange={vi.fn()} />,
    )
    await waitFor(() => expect(acquireMock).toHaveBeenCalledWith('exec-a', 'claude', expect.any(HTMLElement)))
    // 同一 FakeTerminal 实例（缓存的复用语义；真实路径由 terminalCache 保证）
    expect(FakeTerminal.byExec.get('exec-a')).toBe(fakeA)
    // 写入仍落在同一实例上
    const bytes = new TextEncoder().encode('back')
    act(() => {
      lastChannel().send(bytes.buffer)
    })
    await waitFor(() => expect(fakeA.writes).toContainEqual(bytes))
  })

  it('U9：拖 ticket 投放（已连接）→ terminal_write 收到 bracketed paste；未连接不接受', async () => {
    const { rerender } = renderPane({ conn: 'attached' })
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    // F-TERM-90：attach 起回放暂停、拖放同样受约束——回放结束后投放
    await unpauseViaReplayEnd()
    const pane = document.querySelector('.terminal-pane') as HTMLElement
    const dataTransfer = {
      getData: (type: string) =>
        type === 'application/x-omt-node'
          ? JSON.stringify({ id: 'TICKET-0084', title: '站内消息' })
          : 'TICKET-0084',
    }
    fireEvent.drop(pane, { dataTransfer })
    await waitFor(() =>
      expect(writeMock).toHaveBeenCalledWith(
        'exec-1',
        7,
        new TextEncoder().encode('\x1b[200~TICKET-0084（站内消息）\x1b[201~'),
      ),
    )
    writeMock.mockClear()

    // 重连中：不接受投放（不写、无高亮）
    rerender(
      <TerminalPane execId="exec-1" harness="claude" conn="reconnecting" onConnChange={vi.fn()} />,
    )
    fireEvent.drop(pane, { dataTransfer })
    await new Promise(resolve => setTimeout(resolve, 20))
    expect(writeMock).not.toHaveBeenCalled()
  })
})
