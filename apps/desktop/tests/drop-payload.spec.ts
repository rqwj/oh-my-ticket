// @vitest-environment jsdom
/**
 * U9 / KTD16：拖 ticket 进终端——载荷提取（自定义类型优先、text/plain 兜
 * 底）、标题净化（C0/C1 全剥）、一次 bracketed paste 的写入序列；结束标
 * 记不可能被标题提前拼出。
 */
import { describe, expect, it } from 'vitest'
import {
  OMT_NODE_MIME,
  bracketedPasteBytes,
  payloadFromDataTransfer,
  sanitizeTitle,
} from '../src/dropPayload'

function dataTransferWith(entries: Record<string, string>): DataTransfer {
  const store = new Map(Object.entries(entries))
  return {
    getData: (type: string) => store.get(type) ?? '',
  } as unknown as DataTransfer
}

describe('dropPayload（KTD16）', () => {
  it('自定义载荷优先；text/plain 兜底（id 单独成词）', () => {
    const payload = payloadFromDataTransfer(
      dataTransferWith({
        [OMT_NODE_MIME]: JSON.stringify({ id: 'TICKET-0084', title: '站内消息' }),
        'text/plain': 'TICKET-0084',
      }),
    )
    expect(payload).toEqual({ id: 'TICKET-0084', title: '站内消息' })

    const fallback = payloadFromDataTransfer(dataTransferWith({ 'text/plain': 'TICKET-0084 extra words' }))
    expect(fallback).toEqual({ id: 'TICKET-0084', title: '' })

    expect(payloadFromDataTransfer(dataTransferWith({}))).toBeNull()
    // 损坏的自定义载荷 → 兜底
    const corrupt = payloadFromDataTransfer(
      dataTransferWith({ [OMT_NODE_MIME]: '{broken', 'text/plain': 'TICKET-9' }),
    )
    expect(corrupt).toEqual({ id: 'TICKET-9', title: '' })
  })

  it('F-TERM-36：id 净化 + 白名单；外部文本不匹配拒收', () => {
    // 自定义 MIME 的 id 带控制字符——剥掉后仍须匹配形态
    expect(payloadFromDataTransfer(dataTransferWith({
      [OMT_NODE_MIME]: JSON.stringify({ id: 'TICKET-0084\r', title: '' }),
    }))).toEqual({ id: 'TICKET-0084', title: '' })
    // 形态不匹配（ESC 序列开头的任意文本）→ 拒收
    expect(payloadFromDataTransfer(dataTransferWith({
      [OMT_NODE_MIME]: JSON.stringify({ id: '\x1b[201~^C^D', title: '' }),
    }))).toBeNull()
    // text/plain 兜底同样过白名单：`ESC[201~^C^D…` 的首词不是 ID → 拒收
    expect(payloadFromDataTransfer(dataTransferWith({ 'text/plain': '\x1b[201~^C^D inject' }))).toBeNull()
    // 合法短横线形态仍接受
    expect(payloadFromDataTransfer(dataTransferWith({ 'text/plain': 'TICKET-0084 some words' })))
      .toEqual({ id: 'TICKET-0084', title: '' })
  })

  it('写入序列：ESC[200~ ID（标题） ESC[201~', () => {
    const bytes = bracketedPasteBytes({ id: 'TICKET-0084', title: '站内消息' })
    expect(new TextDecoder().decode(bytes)).toBe('\x1b[200~TICKET-0084（站内消息）\x1b[201~')
    // 无标题时只有 ID
    expect(new TextDecoder().decode(bracketedPasteBytes({ id: 'TICKET-1', title: '' })))
      .toBe('\x1b[200~TICKET-1\x1b[201~')
  })

  it('标题剥掉 C0/C1 控制字符（CR/LF/ESC/DEL/C1 区）；结束标记无法提前拼出', () => {
    // 只剥控制字符本身——ESC 后的 [Z 是普通文本（无害：无 ESC 就组不成序列）
    const hostile = 'a\rb\nc\x1b[Zd\x7f\u0085e\u009bf'
    expect(sanitizeTitle(hostile)).toBe('abc[Zdef')
    // 含 ESC[201~ 的标题：ESC 被剥后只剩普通文本 [201~（无 ESC 组不成结束
    // 标记）；完整内容里 ESC[201~ 只出现一次（末尾那个）
    const bytes = bracketedPasteBytes({ id: 'T', title: 'x\x1b[201~y' })
    const text = new TextDecoder().decode(bytes)
    expect(text).toBe('\x1b[200~T（x[201~y）\x1b[201~')
    expect(text.indexOf('\x1b[201~')).toBe(text.length - 6)
    expect(text.split('\x1b[201~').length).toBe(2)
  })
})
