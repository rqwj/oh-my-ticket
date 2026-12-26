// @vitest-environment jsdom
/**
 * ReferencedBar tests (TICKET-0005): occurrence-table derivation (dedup,
 * ticket-only) and controller summary caching.
 */
import { describe, expect, it, vi } from 'vitest'
import { createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { act } from 'react-dom/test-utils'
import { ReferencedBar, ticketRefs } from '../src/client/components/ReferencedBar.tsx'
import { OmtController } from '../src/client/controller.ts'
import { zh } from '../src/client/locales.ts'
import type { RpcResultLike } from '../src/client/trigger/source.ts'

/* eslint-disable @typescript-eslint/no-explicit-any */

describe('ticketRefs', () => {
  it('extracts ticket refs, deduped, order preserved', () => {
    const input = {
      occurrences: [
        { source: 'ticket', ref: 'TICKET-0001', label: 'TICKET-0001 a' },
        { source: 'subagent', ref: 'agent-1', label: 'agent-1' },
        { source: 'ticket', ref: 'STORY-0003', label: 'STORY-0003 b' },
        { source: 'ticket', ref: 'TICKET-0001', label: 'TICKET-0001 a' },
      ],
    }
    expect(ticketRefs(input)).toEqual(['TICKET-0001', 'STORY-0003'])
  })

  it('handles absent input and empty occurrences', () => {
    expect(ticketRefs(undefined)).toEqual([])
    expect(ticketRefs({})).toEqual([])
    expect(ticketRefs({ occurrences: [] })).toEqual([])
  })
})

it('keeps same-number references distinct when batching, rendering and opening their tickets', () => {
  const id = 'TICKET-0001'
  const original = `${id}@h_global%2C1`
  const replacement = `${id}@h_workspace`
  const uncached = `${id}@h_project`
  const missingLegacy = 'TICKET-0002'
  const occurrences = [original, replacement, original, uncached, missingLegacy].map(ref => ({ source: 'ticket', ref, label: id }))
  const node = { id, type: 'ticket', title: '新票', priority: 0, archived: false, status: 'open' } as const
  const ensureSummaries = vi.fn()
  const select = vi.fn()
  const container = document.createElement('div')
  const root = createRoot(container)
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true)
  try {
    act(() => root.render(createElement(ReferencedBar, {
      input: { occurrences }, sessionId: 's1', ensureSummaries, select,
      useSummaries: selector => selector({ [id]: { ...node, title: '无归属' }, [replacement]: node }),
      t: (key, params) => zh[key].replace('{ref}', String(params?.ref)),
    })))
    expect(ensureSummaries).toHaveBeenCalledWith('s1', [original, uncached, missingLegacy])
    const buttons = container.querySelectorAll('button')
    expect(buttons).toHaveLength(4)
    expect(buttons[0]!.title).toBe(id)
    expect(buttons[0]!.textContent).toBe(id)
    expect(buttons[1]!.textContent).toContain(`${id} 新票`)
    expect(buttons[3]!.disabled).toBe(true)
    expect(buttons[3]!.title).toBe(zh['serialize.unverified'].replace('{ref}', missingLegacy))
    buttons[3]!.click()
    expect(select).not.toHaveBeenCalled()
    expect(container.innerHTML).not.toContain('h_global')
    expect(container.innerHTML).not.toContain('无归属')
    buttons[0]!.click()
    buttons[1]!.click()
    expect(select.mock.calls).toEqual([[id, 's1', undefined, 'h_global,1'], [id, 's1', undefined, 'h_workspace']])
  } finally {
    act(() => root.unmount())
    vi.unstubAllGlobals()
  }
})

describe('controller.ensureSummaries', () => {
  it('fetches only missing summaries and caches them', async () => {
    const fetched: string[] = []
    const rpc = {
      async call(_c: string, endpoint: string, payload: any): Promise<RpcResultLike> {
        if (endpoint === 'get') {
          fetched.push(payload.id)
          return {
            ok: true,
            value: { node: { id: payload.id, type: 'ticket', title: `标题-${payload.id}`, status: 'open' } },
          }
        }
        return { ok: false, error: { message: 'unexpected' } }
      },
    }
    const controller = new OmtController(rpc, { openDetails: () => {}, closeDetails: () => {} })

    await controller.ensureSummaries('s1', ['TICKET-0001', 'TICKET-0002'])
    expect(fetched).toEqual(['TICKET-0001', 'TICKET-0002'])
    expect(controller.summaries.getSnapshot()['TICKET-0001']?.title).toBe('标题-TICKET-0001')

    // Second call: everything cached, no new fetches.
    await controller.ensureSummaries('s1', ['TICKET-0001', 'TICKET-0002'])
    expect(fetched).toHaveLength(2)
  })
})
