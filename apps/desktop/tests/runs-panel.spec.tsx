/**
 * U14：信任门（awaiting_confirmation）的人工裁决面——Runs 面板确认/打回
 * 与 Transcript 流尾提示。RPC 组合契约：确认 = admin run/report done；
 * 打回 = node/update open（daemon 联动 item → interrupted）。
 */
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest'
import { act, cleanup, render, screen, waitFor, fireEvent } from '@testing-library/react'

afterEach(cleanup)

const invokeMock = vi.fn()
vi.mock('@tauri-apps/api/core', () => {
  class ChannelMock {
    onmessage: ((message: unknown) => void) | null = null
    send(message: unknown) { this.onmessage?.(message) }
    toJSON() { return '__CHANNEL__' }
  }
  return {
    invoke: (...args: unknown[]) => invokeMock(...args),
    Channel: ChannelMock,
  }
})

import { RunsPanel } from '../src/RunsPanel'
import type { HomeInfo, RunDetail, RunSummary } from '../src/types'

const home: HomeInfo = { homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' }

const runDetailOf = (items: Array<{ nodeId: string; state: string }>): RunDetail =>
  ({
    run: { id: 'RUN-1', status: 'running' },
    items: items.map(i => ({ nodeId: i.nodeId, state: i.state, attempts: 1 })),
  }) as never

const runs: RunSummary[] = [{ id: 'RUN-1', status: 'running' }] as never[]

beforeEach(() => {
  invokeMock.mockReset()
})

describe('RunsPanel 信任门裁决 (U14)', () => {
  const pair = [...runs, { id: 'RUN-2', status: 'pending' }]
  const details = (id: string): RunDetail => ({
    run: { id, status: 'running' },
    executionRestricted: id === 'RUN-1',
    canCancel: true,
    items: [{ nodeId: id + '-ticket', state: 'running', attempts: 1 }],
  })

  it('drops an open cancellation when another run is selected', async () => {
    render(<RunsPanel home={home} runs={pair} fetchRun={async id => details(id)} onChanged={vi.fn()} />)
    fireEvent.click(screen.getByText('RUN-1'))
    fireEvent.click(await screen.findByText('cancel'))
    expect(screen.getByText('是')).toBeTruthy()
    fireEvent.click(screen.getByText('RUN-2'))
    await screen.findByText('RUN-2-ticket')
    expect(screen.queryByText('是')).toBeNull()
    expect(screen.getByText('cancel')).toBeTruthy()
    expect(invokeMock).not.toHaveBeenCalled()
  })

  it('a late ordinary response cannot replace the selected restricted run', async () => {
    let resolve!: (v: RunDetail) => void
    const first = new Promise<RunDetail>(done => { resolve = done })
    const fetchRun = async (id: string) => id === 'RUN-2' ? first : details(id)
    render(<RunsPanel home={home} runs={pair} fetchRun={fetchRun} onChanged={vi.fn()} />)
    fireEvent.click(screen.getByText('RUN-2'))
    fireEvent.click(screen.getByText('RUN-1'))
    await screen.findByText('RUN-1-ticket')
    await act(async () => { resolve(details('RUN-2')) })
    expect(screen.getByText('RUN-1-ticket')).toBeTruthy()
    expect(screen.queryByText('resume')).toBeNull()
  })

  it('a late control receipt refreshes the list without reopening its old run', async () => {
    let done!: () => void
    invokeMock.mockImplementationOnce(() => new Promise<void>(resolve => { done = resolve }))
    const changed = vi.fn()
    render(<RunsPanel home={home} runs={pair} fetchRun={async id => details(id)} onChanged={changed} />)
    fireEvent.click(screen.getByText('RUN-1'))
    fireEvent.click(await screen.findByText('cancel'))
    fireEvent.click(screen.getByText('是'))
    fireEvent.click(screen.getByText('RUN-2'))
    await screen.findByText('RUN-2-ticket')
    await act(async () => { done() })
    expect(changed).toHaveBeenCalledOnce()
    expect(screen.getByText('RUN-2-ticket')).toBeTruthy()
    expect(invokeMock.mock.calls[0][1].params.runId).toBe('RUN-1')
  })

  const setup = (detail: RunDetail) => {
    let current = detail
    invokeMock.mockImplementation(async (_cmd: string, args?: { method?: string }) => {
      if (args?.method === 'run/get') return current
      // 动作后的刷新返回更新后的形态（由用例内改写 current）
      if (args?.method === 'run/report') { current = runDetailOf([{ nodeId: 'T-1', state: 'done' }]); return {} }
      if (args?.method === 'node/update') { current = runDetailOf([{ nodeId: 'T-1', state: 'interrupted' }]); return {} }
      return {}
    })
    return render(
      <RunsPanel home={home} runs={runs} fetchRun={async () => current} onChanged={() => {}} />,
    )
  }

  it('awaiting_confirmation item → 确认按钮触发 admin run/report done', async () => {
    setup(runDetailOf([{ nodeId: 'T-1', state: 'awaiting_confirmation' }]))
    fireEvent.click(screen.getByText('RUN-1'))
    const confirm = await waitFor(() => screen.getByRole('button', { name: '确认' }))
    fireEvent.click(confirm)
    await waitFor(() => {
      const call = invokeMock.mock.calls.find(c => (c[1] as { method: string }).method === 'run/report')
      expect(call).toBeTruthy()
      const params = (call![1] as { params: Record<string, unknown> }).params
      expect(params).toMatchObject({ homeId: 'h1', runId: 'RUN-1', nodeId: 'T-1', outcome: 'done' })
    })
    // 刷新后不再有待确认按钮
    await waitFor(() => expect(screen.queryByRole('button', { name: '确认' })).toBeNull())
    expect(screen.getByText('done')).toBeTruthy()
  })

  it('打回按钮触发 node/update open（daemon 联动 interrupted）', async () => {
    setup(runDetailOf([{ nodeId: 'T-1', state: 'awaiting_confirmation' }]))
    fireEvent.click(screen.getByText('RUN-1'))
    const reject = await waitFor(() => screen.getByRole('button', { name: '打回' }))
    fireEvent.click(reject)
    await waitFor(() => {
      const call = invokeMock.mock.calls.find(c => (c[1] as { method: string }).method === 'node/update')
      expect(call).toBeTruthy()
      const params = (call![1] as { params: Record<string, unknown> }).params
      expect(params).toMatchObject({ homeId: 'h1', nodeId: 'T-1', changes: { status: 'open' } })
    })
    await waitFor(() => expect(screen.getByText('interrupted')).toBeTruthy())
  })

  it.each([
    ['restricted', { executionRestricted: true, canCancel: true }],
    ['settled', runDetailOf([{ nodeId: 'T-1', state: 'done' }])],
    ['other item', runDetailOf([{ nodeId: 'T-2', state: 'awaiting_confirmation' }])],
    ['other home', { run: { id: 'RUN-1', homeId: 'h2', status: 'running' } }],
    ['other run', { run: { id: 'RUN-2', status: 'running' } }],
  ] as const)('does not reopen a ticket when the latest review changed (%s)', async (_, change) => {
    const before = runDetailOf([{ nodeId: 'T-1', state: 'awaiting_confirmation' }])
    const fetchRun = vi.fn().mockResolvedValueOnce(before).mockResolvedValue({ ...before, ...change })
    render(<RunsPanel home={home} runs={runs} fetchRun={fetchRun} onChanged={vi.fn()} />)
    fireEvent.click(screen.getByText('RUN-1'))
    fireEvent.click(await screen.findByText('打回'))
    await act(async () => { await Promise.resolve() })
    expect(fetchRun).toHaveBeenCalledTimes(2)
    expect(invokeMock).not.toHaveBeenCalled()
  })

  it('drops a pending reject check when the selection changes', async () => {
    const before = runDetailOf([{ nodeId: 'T-1', state: 'awaiting_confirmation' }])
    let finish!: (detail: RunDetail) => void
    const checking = new Promise<RunDetail>(resolve => { finish = resolve })
    const fetchRun = vi.fn().mockResolvedValueOnce(before).mockReturnValueOnce(checking).mockResolvedValue(details('RUN-2'))
    render(<RunsPanel home={home} runs={pair} fetchRun={fetchRun} onChanged={vi.fn()} />)
    fireEvent.click(screen.getByText('RUN-1'))
    fireEvent.click(await screen.findByText('打回'))
    fireEvent.click(screen.getByText('RUN-2'))
    await screen.findByText('RUN-2-ticket')
    await act(async () => { finish(before) })
    expect(invokeMock).not.toHaveBeenCalled()
    expect(screen.getByText('RUN-2-ticket')).toBeTruthy()
  })

  it('普通状态 item 不渲染裁决按钮', async () => {
    setup(runDetailOf([{ nodeId: 'T-2', state: 'running' }]))
    fireEvent.click(screen.getByText('RUN-1'))
    await waitFor(() => expect(screen.getByText('running')).toBeTruthy())
    expect(screen.queryByRole('button', { name: '确认' })).toBeNull()
    expect(screen.queryByRole('button', { name: '打回' })).toBeNull()
  })
})
