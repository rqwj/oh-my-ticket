/**
 * U8 / KTD15：内嵌终端的按键映射——按 harness 区分 Shift+Enter 的发送序列：
 * claude / opencode 发 `ESC CR`（`\x1b\r`），pi / omp 发 kitty keyboard
 * protocol 的 `CSI 13;2u`（`\x1b[13;2u`）。只在 keydown 发送；keypress 和
 * keyup 一律吞掉（同一按键事件链不得重复发送）。
 */

/** Shift+Enter 的换行序列；未知 harness 返回 null（浏览器默认行为）。 */
export function shiftEnterSequence(harness: string): string | null {
  switch (harness) {
    case 'claude':
    case 'opencode':
      return '\x1b\r'
    case 'pi':
    case 'omp':
      return '\x1b[13;2u'
    default:
      return null
  }
}

export type TerminalKey = 'keydown' | 'keypress' | 'keyup'

/**
 * xterm 的 attachCustomKeyEventHandler 回调内核（纯函数以便单测）。
 * 返回 true = 事件已处理（xterm 不再走默认处理）；false = 交还 xterm。
 *
 * `send` 把序列写入 PTY；handler 自身不直接碰 terminal_write——发送失败
 * 的重试语义归调用方（TerminalPane）。
 */
export function handleTerminalKey(
  harness: string,
  event: { type: TerminalKey; key: string; shiftKey: boolean; ctrlKey: boolean; altKey: boolean; metaKey: boolean },
  send: (bytes: string) => void,
): boolean {
  const isEnter = event.key === 'Enter'
  // 只认裸的 Shift+Enter——Ctrl/Cmd/Alt 组合（选择、快捷键）原样交还
  const bareShiftEnter = isEnter && event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey
  if (!bareShiftEnter) return false
  const sequence = shiftEnterSequence(harness)
  if (sequence === null) return false
  switch (event.type) {
    case 'keydown':
      send(sequence)
      return true
    // keypress / keyup：吞掉，不再发送（同一按键链只发一次）
    case 'keypress':
    case 'keyup':
      return true
  }
}
