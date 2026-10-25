// @vitest-environment node
/**
 * U8 / KTD15：终端按键映射——Shift+Enter 按 harness 分流（claude/opencode
 * `ESC CR`，pi/omp `CSI 13;2u`）；只在 keydown 发送，keypress/keyup 吞掉；
 * Ctrl/Cmd/Alt 组合与未知 harness 原样交还 xterm。
 */
import { describe, expect, it, vi } from 'vitest'
import { handleTerminalKey, shiftEnterSequence } from '../src/terminalKeymap'

function keyEvent(overrides: Partial<Parameters<typeof handleTerminalKey>[1]>) {
  return {
    type: 'keydown' as const,
    key: 'Enter',
    shiftKey: true,
    ctrlKey: false,
    altKey: false,
    metaKey: false,
    ...overrides,
  }
}

describe('terminalKeymap', () => {
  it('maps shift+enter per harness', () => {
    expect(shiftEnterSequence('claude')).toBe('\x1b\r')
    expect(shiftEnterSequence('opencode')).toBe('\x1b\r')
    expect(shiftEnterSequence('pi')).toBe('\x1b[13;2u')
    expect(shiftEnterSequence('omp')).toBe('\x1b[13;2u')
    expect(shiftEnterSequence('unknown-harness')).toBeNull()
  })

  it('sends the sequence only on keydown and swallows keypress/keyup', () => {
    const send = vi.fn()
    expect(handleTerminalKey('claude', keyEvent({}), send)).toBe(true)
    expect(send).toHaveBeenCalledExactlyOnceWith('\x1b\r')

    send.mockClear()
    expect(handleTerminalKey('pi', keyEvent({ type: 'keypress' }), send)).toBe(true)
    expect(handleTerminalKey('pi', keyEvent({ type: 'keyup' }), send)).toBe(true)
    expect(send).not.toHaveBeenCalled('同一按键链只发一次')
  })

  it('passes non-shift-enter and modifier combos back to xterm', () => {
    const send = vi.fn()
    // 裸 Enter（无 Shift）：xterm 默认处理
    expect(handleTerminalKey('claude', keyEvent({ shiftKey: false }), send)).toBe(false)
    // Shift+Ctrl+Enter 等组合：不是换行语义
    expect(handleTerminalKey('claude', keyEvent({ ctrlKey: true }), send)).toBe(false)
    expect(handleTerminalKey('claude', keyEvent({ metaKey: true }), send)).toBe(false)
    expect(handleTerminalKey('claude', keyEvent({ altKey: true }), send)).toBe(false)
    // 其他键
    expect(handleTerminalKey('claude', keyEvent({ key: 'a' }), send)).toBe(false)
    expect(send).not.toHaveBeenCalled()

    // 未知 harness：不吞
    expect(handleTerminalKey('nope', keyEvent({}), send)).toBe(false)
  })
})
