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
const { invokeMock, channelRegistry, observerRegistry } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  channelRegistry: {
    instances: [] as Array<{ onmessage: ((message: unknown) => void) | null; send: (message: unknown) => void }>,
  },
  observerRegistry: {
    callbacks: [] as Array<() => void>,
  },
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
vi.mock('../src/bridge', async importOriginal => {
  const original = await importOriginal<typeof import('../src/bridge')>()
  return {
    ...original,
    terminalAttach: (...args: Parameters<typeof original.terminalAttach>) => attachMock(...args),
    terminalWrite: (...args: Parameters<typeof original.terminalWrite>) => writeMock(...args),
    terminalResize: (...args: Parameters<typeof original.terminalResize>) => resizeMock(...args),
    terminalDetach: (...args: Parameters<typeof original.terminalDetach>) => detachMock(...args),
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
  onData(handler: (data: string) => void) {
    this.dataHandlers.push(handler)
    return { dispose: () => {} }
  }
  attachCustomKeyEventHandler(handler: (event: unknown) => boolean) {
    this.keyHandlers.push(handler)
    return { dispose: () => {} }
  }
  write(data: string | Uint8Array, callback?: () => void) {
    this.writes.push(data)
    callback?.()
  }
  open() {/* jsdom：无渲染 */}
  dispose() {/* 由缓存管理 */}
}

const acquireMock = vi.fn((execId: string, _harness: string, _parent: HTMLElement) => {
  let fake = FakeTerminal.byExec.get(execId)
  if (!fake) {
    fake = new FakeTerminal()
    FakeTerminal.byExec.set(execId, fake)
  }
  return {
    terminal: fake as unknown as Terminal,
    fit: { fit: () => {} },
    container: document.createElement('div'),
  }
})
const hideMock = vi.fn()
vi.mock('../src/terminalCache', () => ({
  acquireTerminal: (...args: unknown[]) => acquireMock(...(args as [string, string, HTMLElement])),
  hideTerminal: (...args: unknown[]) => hideMock(...(args as [string])),
}))

import { TerminalPane, type TerminalConn } from '../src/TerminalPane'

function renderPane(over: {
  execId?: string
  harness?: string
  conn?: TerminalConn
  onResumeSession?: (execId: string) => void
  onConnChange?: TerminalPaneProps0['onConnChange']
} = {}) {
  const onConnChange = over.onConnChange ?? vi.fn()
  const utils = render(
    <TerminalPane
      execId={over.execId ?? 'exec-1'}
      harness={over.harness ?? 'claude'}
      conn={over.conn ?? 'starting'}
      onConnChange={onConnChange}
      onResumeSession={over.onResumeSession}
    />,
  )
  return { ...utils, onConnChange }
}
type TerminalPaneProps0 = Parameters<typeof TerminalPane>[0]

function lastChannel() {
  const channel = channelRegistry.instances[channelRegistry.instances.length - 1]
  if (!channel) throw new Error('没有创建 Channel')
  return channel
}

beforeEach(() => {
  vi.clearAllMocks()
  channelRegistry.instances.length = 0
  FakeTerminal.byExec.clear()
  invokeMock.mockImplementation((cmd: string) => {
    if (cmd === 'terminal_attach') {
      return Promise.resolve({ status: 'attached', offset: 0 })
    }
    return Promise.resolve({})
  })
  attachMock.mockResolvedValue({ status: 'attached', offset: 0 })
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
  it('attaches and pipes channel bytes into the terminal; status becomes 已连接', async () => {
    const { onConnChange } = renderPane()
    await waitFor(() =>
      expect(attachMock).toHaveBeenCalledWith(expect.objectContaining({ execId: 'exec-1', lastOffset: 0 })),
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

  it('forwards onData to terminal_write, paused during snapshot restore', async () => {
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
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
    const fake = FakeTerminal.byExec.get('exec-1')!
    const handler = fake.keyHandlers[fake.keyHandlers.length - 1]
    act(() => {
      handler({ type: 'keydown', key: 'Enter', shiftKey: true, ctrlKey: false, altKey: false, metaKey: false })
    })
    await waitFor(() => expect(writeMock).toHaveBeenCalledWith('exec-1', new TextEncoder().encode('\x1b\r')))
  })

  it('debounces resize to one terminal_resize per 150ms window', async () => {
    renderPane()
    await waitFor(() => expect(screen.getByText('已连接')).toBeInTheDocument())
    vi.useFakeTimers()
    try {
      // 同一 150ms 窗口内连续两次尺寸变化：只发一次 terminal_resize
      observerRegistry.callbacks.at(-1)!()
      observerRegistry.callbacks.at(-1)!()
      act(() => {
        vi.advanceTimersByTime(160)
      })
      expect(resizeMock).toHaveBeenCalledTimes(1)
      expect(resizeMock).toHaveBeenCalledWith('exec-1', 80, 24)
      // 下一窗口再次触发照常工作
      resizeMock.mockClear()
      observerRegistry.callbacks.at(-1)!()
      act(() => {
        vi.advanceTimersByTime(160)
      })
      expect(resizeMock).toHaveBeenCalledTimes(1)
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
