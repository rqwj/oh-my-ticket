/**
 * U8 / KTD15：xterm 实例的进程内缓存。按 execId 缓存——切走 agent 时隐藏
 * 容器、不销毁实例（scrollback 与未发送输入得以保留），最多 8 个、按 LRU
 * 淘汰。DOM 渲染器（spike 结论：WebGL 在 resize 时闪烁明显，DOM +
 * NO_FLICKER 输出时不闪）。unicode11 提供中文宽字符的正确测量。
 */
import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { Unicode11Addon } from '@xterm/addon-unicode11'
import '@xterm/xterm/css/xterm.css'

const MAX_INSTANCES = 8

export interface CachedTerminal {
  terminal: Terminal
  fit: FitAddon
  /** 实例自己的挂载容器（切走时从 DOM 摘下、隐藏，不销毁） */
  container: HTMLDivElement
  /** F-TERM-37：字节偏移跟实例走（而非组件实例）——重挂载时增量重连从
   * 缓存的 offset 继续，不整段重放；也用于背压 ack 的对账。 */
  offset: number
  /** F-TERM-37：是否已有回放内容（决定重挂载时是否走快照/允许直接写） */
  hasContent: boolean
}

interface CacheEntry {
  cached: CachedTerminal
  /** LRU 时钟：每次 acquire 触碰 */
  lastUsed: number
  /** F-TERM-76：terminal.open 只在容器挂载后执行一次 */
  opened: boolean
}

const cache = new Map<string, CacheEntry>()
let clock = 0

export function createTerminal(harness: string): CachedTerminal {
  const container = document.createElement('div')
  container.className = 'terminal-container'
  const terminal = new Terminal({
    // KTD15：DOM 渲染器是 xterm 6 的默认（spike：WebGL resize 闪烁明显）
    convertEol: false,
    cursorBlink: true,
    // F-TERM-61：字面字体栈——canvas 测宽不认 CSS var()，`var(--mono-font)`
    // 会令测得宽度与 DOM 渲染不一致（中文格子错位）
    fontFamily: 'ui-monospace, SFMono-Regular, Menlo, monospace',
    fontSize: 13,
    scrollback: 10_000,
    // macOS 的 option 键作为字符输入（中文输入法组合）——不劫持成 Alt 前缀
    macOptionIsMeta: false,
    allowProposedApi: true,
  })
  const fit = new FitAddon()
  const unicode = new Unicode11Addon()
  terminal.loadAddon(fit)
  terminal.loadAddon(unicode)
  terminal.unicode.activeVersion = '11'
  // harness 标记进 dataset：测试与调试可定位实例归属
  container.dataset.terminalHarness = harness
  return { terminal, fit, container, offset: 0, hasContent: false }
}

/** 取（或建）execId 的终端实例并挂进目标父容器；LRU 触碰 + 超限淘汰。 */
export function acquireTerminal(execId: string, harness: string, parent: HTMLElement): CachedTerminal {
  let entry = cache.get(execId)
  if (!entry) {
    entry = { cached: createTerminal(harness), lastUsed: 0, opened: false }
    cache.set(execId, entry)
  }
  entry.lastUsed = ++clock
  evictOverLimit()
  const { container } = entry.cached
  container.classList.remove('hidden')
  if (container.parentElement !== parent) {
    parent.appendChild(container)
  }
  // F-TERM-76：open 在容器挂进 DOM **之后**——未挂载时 open 的初始测量为
  // 0，挂载阶段的 fit 无效、attach 只能发 80×24
  if (!entry.opened) {
    entry.cached.terminal.open(container)
    entry.opened = true
  }
  return entry.cached
}

/** 切走：只隐藏，不销毁（R15：切回不丢 scrollback 与未发送输入）。 */
export function hideTerminal(execId: string): void {
  cache.get(execId)?.cached.container.classList.add('hidden')
}

function evictOverLimit(): void {
  while (cache.size > MAX_INSTANCES) {
    let oldestKey: string | null = null
    let oldestUsed = Infinity
    for (const [key, entry] of cache) {
      if (entry.lastUsed < oldestUsed) {
        oldestUsed = entry.lastUsed
        oldestKey = key
      }
    }
    if (oldestKey === null) break
    const entry = cache.get(oldestKey)
    cache.delete(oldestKey)
    if (entry) {
      entry.cached.container.remove()
      entry.cached.terminal.dispose()
    }
  }
}

/** 测试与「全部断开」路径：显式丢弃一个实例。 */
export function dropTerminal(execId: string): void {
  const entry = cache.get(execId)
  if (!entry) return
  cache.delete(execId)
  entry.cached.container.remove()
  entry.cached.terminal.dispose()
}

/** F-TERM-37：记录该实例当前的字节偏移（Data 前进 / SnapshotEnd 权威）。 */
export function noteOffset(execId: string, offset: number, hasContent = true): void {
  const entry = cache.get(execId)
  if (!entry) return
  entry.cached.offset = offset
  if (hasContent) entry.cached.hasContent = true
}

/** F-TERM-37：读实例偏移（无缓存条目时 0）。 */
export function offsetOf(execId: string): number {
  return cache.get(execId)?.cached.offset ?? 0
}

/** F-TERM-40(3)：实例是否已有内容（无内容且已结束时用 .screen 回放）。 */
export function hasContent(execId: string): boolean {
  return cache.get(execId)?.cached.hasContent ?? false
}

/** 测试辅助：当前缓存的 execId 集合。 */
export function cachedExecIds(): string[] {
  return [...cache.keys()]
}

/** 同一 execId 是否仍是同一个 Terminal 实例（AE 场景断言用）。 */
export function isSameInstance(execId: string, terminal: Terminal): boolean {
  return cache.get(execId)?.cached.terminal === terminal
}
