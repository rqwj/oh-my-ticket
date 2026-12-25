// @vitest-environment jsdom
/**
 * §100 F-TERM-135：按键映射对着**真实** xterm 6 跑——attachCustomKeyEventHandler
 * 的返回值是「xterm 是否继续处理该事件」（false = 不处理）。此前 keymap 把
 * 约定写反、单测只对 mock 断言，真机上 Enter/方向键/Esc/Ctrl+C 全部失效，
 * Shift+Enter 还会多发一个 \r 直接提交。
 */
import { beforeAll, describe, expect, it } from 'vitest'
import { Terminal } from '@xterm/xterm'
import { handleTerminalKey } from '../src/terminalKeymap'

beforeAll(() => {
  // jsdom 没有 matchMedia / canvas：xterm 只用它们测 DPR 和颜色，桩掉即可
  window.matchMedia = ((query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener() {},
    removeListener() {},
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia
  HTMLCanvasElement.prototype.getContext = (() => null) as unknown as HTMLCanvasElement['getContext']
})

/** 与 TerminalPane 同款接线：onData 与 keymap 的 send 都记进同一条输出流 */
function mount(harness: string) {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const terminal = new Terminal()
  terminal.open(host)
  const sent: string[] = []
  terminal.onData(data => sent.push(data))
  terminal.attachCustomKeyEventHandler(event =>
    handleTerminalKey(harness, {
      type: event.type as 'keydown' | 'keypress' | 'keyup',
      key: event.key,
      shiftKey: event.shiftKey,
      ctrlKey: event.ctrlKey,
      altKey: event.altKey,
      metaKey: event.metaKey,
    }, bytes => sent.push(bytes)),
  )
  const press = (init: KeyboardEventInit & { keyCode: number }) => {
    for (const type of ['keydown', 'keypress', 'keyup']) {
      terminal.textarea!.dispatchEvent(new KeyboardEvent(type, { bubbles: true, cancelable: true, ...init }))
    }
  }
  return { terminal, sent, press }
}

describe('terminal keymap × real xterm', () => {
  it('leaves non-shift-enter keys to xterm (Enter, arrows, Esc, Backspace, Tab, Ctrl+C)', () => {
    const { sent, press } = mount('claude')
    press({ key: 'Enter', keyCode: 13 })
    press({ key: 'ArrowUp', keyCode: 38 })
    press({ key: 'ArrowLeft', keyCode: 37 })
    press({ key: 'Escape', keyCode: 27 })
    press({ key: 'Backspace', keyCode: 8 })
    press({ key: 'Tab', keyCode: 9 })
    press({ key: 'c', keyCode: 67, ctrlKey: true })
    expect(sent).toEqual(['\r', '\x1b[A', '\x1b[D', '\x1b', '\x7f', '\t', '\x03'])
  })

  it('shift+enter sends only the harness sequence — no extra \\r (claude)', () => {
    const { sent, press } = mount('claude')
    press({ key: 'Enter', keyCode: 13, shiftKey: true })
    expect(sent).toEqual(['\x1b\r'])
  })

  it('shift+enter sends only the harness sequence — no extra \\r (pi)', () => {
    const { sent, press } = mount('pi')
    press({ key: 'Enter', keyCode: 13, shiftKey: true })
    expect(sent).toEqual(['\x1b[13;2u'])
  })

  it('encodes Codex Shift+Enter separately from plain Enter', () => {
    const { sent, press } = mount('codex')
    press({ key: 'Enter', keyCode: 13, shiftKey: true })
    expect(sent).toEqual(['\x1b[13;2u'])
    press({ key: 'Enter', keyCode: 13 })
    expect(sent).toEqual(['\x1b[13;2u', '\r'])
  })

  it('unknown harness: shift+enter falls through to xterm', () => {
    const { sent, press } = mount('nope')
    press({ key: 'Enter', keyCode: 13, shiftKey: true })
    expect(sent).toEqual(['\r'])
  })
})
