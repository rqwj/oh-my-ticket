import { describe, expect, it } from 'vitest'
import { groupTurns, usageLabel } from '../../desktop-shared/transcript'

const base = { execId: 'exec', ts: '1' }

describe('groupTurns', () => {
  it('keeps an unidentified Pi result separate when both calls have recovered IDs', () => {
    const [turn] = groupTurns([
      { ...base, seq: 1, kind: 'tool_call', name: 'read', input: {}, toolId: 'A' },
      { ...base, seq: 2, kind: 'tool_call', name: 'test', input: {}, toolId: 'B' },
      { ...base, seq: 3, kind: 'tool_result', summary: 'ambiguous', isError: false },
      { ...base, seq: 4, kind: 'tool_result', summary: 'failed', isError: true, toolId: 'B' },
    ])
    expect(turn.entries).toMatchObject([
      { kind: 'tool', toolId: 'A', pendingResult: true, summary: '' },
      { kind: 'tool', toolId: 'B', pendingResult: false, summary: 'failed', isError: true },
      { kind: 'raw', text: '↳ ambiguous' },
    ])
  })

  it('matches an unidentified result to the latest pending call without an ID', () => {
    const [turn] = groupTurns([
      { ...base, seq: 1, kind: 'tool_call', name: 'first', input: {} },
      { ...base, seq: 2, kind: 'tool_call', name: 'second', input: {} },
      { ...base, seq: 3, kind: 'tool_call', name: 'third', input: {}, toolId: 'C' },
      { ...base, seq: 4, kind: 'tool_result', summary: 'done', isError: false },
    ])
    expect(turn.entries).toMatchObject([
      { name: 'first', pendingResult: true },
      { name: 'second', pendingResult: false, summary: 'done' },
      { name: 'third', pendingResult: true },
    ])
  })

  it('sums message usage across a tool step and answer, then resets for the next turn', () => {
    const turns = groupTurns([
      { ...base, seq: 1, kind: 'tool_call', name: 'bash', input: {} },
      { ...base, seq: 2, kind: 'tool_result', summary: 'ok', isError: false },
      { ...base, seq: 3, kind: 'usage', scope: 'message', tokens: 100, cost: 0.01 },
      { ...base, seq: 4, kind: 'assistant_text', text: 'answer' },
      { ...base, seq: 5, kind: 'usage', scope: 'message', tokens: 30, cost: 0.02 },
      { ...base, seq: 6, kind: 'assistant_text', text: 'next' },
      { ...base, seq: 7, kind: 'usage', scope: 'message', tokens: 7, cost: 0 },
    ])
    expect(turns.map(turn => turn.usage)).toEqual([
      { scope: 'message', tokens: 130, cost: 0.03 },
      { scope: 'message', tokens: 7, cost: 0 },
    ])
  })

  it('preserves unavailable usage fields and explicit zeroes', () => {
    const turns = groupTurns([
      { ...base, seq: 1, kind: 'assistant_text', text: 'tokens only' },
      { ...base, seq: 2, kind: 'usage', scope: 'message', tokens: 8, cost: null },
      { ...base, seq: 3, kind: 'usage', scope: 'message', tokens: 2 },
      { ...base, seq: 4, kind: 'assistant_text', text: 'cost only' },
      { ...base, seq: 5, kind: 'usage', scope: 'message', cost: 0 },
      { ...base, seq: 6, kind: 'usage', scope: 'message', tokens: null, cost: 0 },
    ])
    expect(turns.map(turn => turn.usage)).toEqual([
      { scope: 'message', tokens: 10, cost: null },
      { scope: 'message', tokens: null, cost: 0 },
    ])
  })

  it.each(['cumulative', undefined] as const)('uses the latest %s snapshot over message usage', scope => {
    const [turn] = groupTurns([
      { ...base, seq: 1, kind: 'assistant_text', text: 'answer' },
      { ...base, seq: 2, kind: 'usage', scope: 'message', tokens: 10, cost: 0.01 },
      { ...base, seq: 3, kind: 'usage', scope, tokens: 100, cost: 0.05 },
      { ...base, seq: 4, kind: 'usage', scope, tokens: 130, cost: null },
      { ...base, seq: 5, kind: 'usage', scope: 'message', tokens: 30, cost: 0.02 },
    ])
    expect(turn.usage).toEqual({ scope, tokens: 130, cost: null })
    if (scope === 'cumulative') expect(usageLabel(turn.usage!, 'codex')).toBe('会话累计用量 · 130 tok')
  })
})
