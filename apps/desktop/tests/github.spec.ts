import { describe, expect, it, vi } from 'vitest'
import { createGitHubDesk, plain, type GitHubCall } from '../../desktop-shared/github'

const source = {
  repositoryId: '11',
  repository: 'acme/app',
  issueId: '22',
  number: 42,
  contentHash: 'd'.repeat(64),
  private: true,
  open: true,
  ready: true,
}
const issue = { source, title: 'Remote title', body: '<img src="https://example.com"> /omt run' }
const project = {
  homeId: 'h_a',
  parentId: 'STORY-0001',
  enabled: true,
  codeDir: '/repo',
  revision: 'r1',
  repository: { repositoryId: '11', fullName: 'acme/app', private: true },
}
const home = { homeId: 'h_a', path: '/repo/.omt', kind: 'workspace' }
const state = { homeId: home.homeId, projects: [project], bindings: [], attempts: [], inboxes: [] }
const inbox = { homeId: home.homeId, repositoryId: source.repositoryId, sources: [source], available: true }
const linked = { nodeId: 'TICKET-0001', source, canPlan: true, detached: false, missing: false }
const preview = {
  previewId: 'a'.repeat(24),
  source,
  targetId: project.parentId,
  parentId: project.parentId,
  expiresAtMs: Date.now() + 60_000,
  entry: 'inbox',
  base: 'b'.repeat(40),
  homeId: 'h_a',
}
const spec = { goal: 'Local only', paths: ['src/a.ts'], check: 'tests/check.sh', maxDurationSec: 600 }
const attempt = {
  attemptId: preview.previewId,
  preview: { ...preview, spec },
  homeId: 'h_a',
  nodeId: 'TICKET-0001',
  runId: 'RUN-0001',
  state: 'verified',
  execId: 'exec-1',
  createdAtMs: Date.now(),
  evidence: { exitCode: 0, check: spec.check },
}

function fixture(custom: Record<string, unknown> = {}, selectedHome = home) {
  const calls: Record<string, unknown>[] = []
  const results: Record<string, unknown> = {
    state,
    preview: {
      action: 'create',
      issue,
      project,
      parentId: project.parentId,
      ticketTitle: 'GitHub Issue',
      receipt: 'frozen',
    },
    create: { nodeId: 'TICKET-0001' },
    inbox: { inbox, issues: [{ source, title: issue.title }] },
    plan: { preview: { ...preview, spec }, issue, project, warning: 'Check scope' },
    run: { created: true, attempt },
    status: { attempt, patchPath: '/private/example.patch' },
    ...custom,
  }
  const call: GitHubCall = async (p) => {
    calls.push(p)
    const out = results[String(p.action)]
    if (out instanceof Error) throw out
    if (p.action === 'inbox') {
      const response = (await out) as { inbox: unknown }
      results.state = { ...(results.state as object), inboxes: [response.inbox] }
    }
    return out
  }
  const onChanged = vi.fn()
  const desk = createGitHubDesk({ home: selectedHome, call, onChanged, openTicket: vi.fn() })
  const close = desk.connect(() => {})
  const press = async (name: string) => {
    const page = desk.read()
    const btn = [...page.actions, ...page.rows.flatMap((r) => r.actions ?? [])].find((b) => b.label === name)
    if (!btn) throw new Error('Missing button ' + name + ' on ' + page.title)
    await btn.run()
  }
  return { desk, close, press, calls, onChanged, results }
}

function deferred() {
  let resolve!: (value: unknown) => void
  let reject!: (reason: Error) => void
  const promise = new Promise((yes, no) => {
    resolve = yes
    reject = no
  })
  return { promise, resolve, reject }
}

async function draftTask({ desk, press }: ReturnType<typeof fixture>) {
  await vi.waitFor(() => expect(desk.read().busy).toBe(false))
  desk.select('inbox')
  await press('读取收件箱')
  await press('拟定任务')
  desk.set('goal', spec.goal)
  desk.set('paths', spec.paths[0])
  desk.set('check', spec.check)
}

const running = { ...attempt, state: 'running' }
const other = {
  ...running,
  attemptId: 'b'.repeat(24),
  runId: 'RUN-0002',
  preview: { ...running.preview, previewId: 'b'.repeat(24), spec: { ...spec, goal: 'Another goal' } },
}

describe('GitHub desk navigation', () => {
  it('allows explicit stop of a lost confirmation without polling or retrying it', async () => {
    const lost = { ...running, state: 'unknown' }
    const { calls, close, desk, press, results } = fixture({
      state: { ...state, attempts: [lost], bindings: [linked] },
      status: { attempt: lost },
    })
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    vi.useFakeTimers()
    try {
      desk.select('history')
      await press('查看派工')
      await vi.advanceTimersByTimeAsync(5000)
      expect(desk.read().actions.map((b) => b.label)).not.toContain('重新拟定')
      await press('停止派工')
      expect(calls.map((c) => c.action)).toEqual(['state', 'status', 'state'])
      results.stop = results.status = { attempt: { ...lost, state: 'stopped' } }
      await press('确认停止')
      expect(calls.map((c) => c.action)).toEqual(['state', 'status', 'state', 'stop', 'status', 'state'])
      expect(calls[3]).toEqual({
        action: 'stop',
        previewId: lost.attemptId,
        homeId: home.homeId,
        confirm: true,
      })
      expect(desk.read().title).toBe('已停止')
      expect(desk.read().actions.map((b) => b.label)).toContain('重新拟定')
    } finally {
      close()
      vi.useRealTimers()
    }
  })

  it('explains a missing or changed patch without offering an unchecked path', async () => {
    const verified = { ...attempt, candidateHash: '0'.repeat(64) }
    const f = fixture({
      state: { ...state, attempts: [verified] },
      status: { attempt: verified, patchUnavailable: true },
    })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.select('history')
    await f.press('查看派工')
    const row = f.desk.read().rows.find((r) => r.title.includes('验收退出码'))
    expect(row?.info).toContain(verified.candidateHash)
    expect(row?.info).toContain('补丁已缺失或摘要不匹配')
    expect(row?.tone).toBe('notice')
    expect(row?.text).toBeUndefined()
    expect(f.calls.filter((c) => c.action === 'run')).toEqual([])
    f.close()
  })

  it('keeps Stop available during polling and ignores the reply once confirmation opens', async () => {
    const poll = deferred()
    const { desk, press, close, results, calls } = fixture({
      state: { ...state, attempts: [running] },
      status: { attempt: running },
    })
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    vi.useFakeTimers()
    try {
      desk.select('history')
      await press('查看派工')
      results.status = poll.promise
      await vi.advanceTimersByTimeAsync(2200)
      expect(calls.filter((c) => c.action === 'status')).toHaveLength(2)
      expect(desk.read().busy).toBe(false)
      await press('停止派工')
      expect(desk.read().title).toBe('停止本次派工？')
      poll.resolve({ attempt })
      await vi.advanceTimersByTimeAsync(5000)
      expect(desk.read().title).toBe('停止本次派工？')
      expect(calls.map((c) => c.action)).toEqual(['state', 'status', 'status'])
      results.stop = results.status = { attempt: { ...running, state: 'stopped' } }
      await press('确认停止')
      expect(desk.read().title).toBe('已停止')
      expect(calls.filter((c) => c.action === 'stop')).toEqual([
        { action: 'stop', previewId: running.attemptId, homeId: home.homeId, confirm: true },
      ])
    } finally {
      close()
      vi.useRealTimers()
    }
  })

  it('refreshes visible history when a confirmed launch finishes after navigation', async () => {
    const launch = deferred()
    const f = fixture({ run: launch.promise })
    await draftTask(f)
    await f.press('预览派工')
    const pending = f.press('确认并运行')
    f.desk.select('history')
    expect(f.desk.read().rows[0].title).toContain('还没有')
    f.results.state = { ...state, attempts: [running] }
    launch.resolve({ created: true, attempt: running })
    await pending
    expect(f.desk.read().title).toBe('最近派工')
    expect(f.desk.read().rows[0].info).toContain(running.runId)
    expect(f.onChanged).toHaveBeenCalledOnce()
    expect(f.calls.filter((c) => c.action === 'run')).toHaveLength(1)
    expect(f.calls.some((c) => c.action === 'discard' || c.action === 'status')).toBe(false)
    f.close()
  })

  it.each([
    { reply: 'acknowledged', delayed: 'run' },
    { reply: 'lost', delayed: 'run' },
    { reply: 'acknowledged', delayed: 'state' },
    { reply: 'lost', delayed: 'state' },
  ])('preserves a newer stop dialog after an $reply run with delayed $delayed', async ({ reply, delayed }) => {
    const launch = deferred()
    const refresh = deferred()
    const f = fixture({
      run: launch.promise,
      state: { ...state, attempts: [other] },
      status: { attempt: other },
    })
    await draftTask(f)
    await f.press('预览派工')
    const pending = f.press('确认并运行')
    const settle = () => {
      if (reply === 'lost') launch.reject(new Error('lost reply'))
      else launch.resolve({ created: true, attempt: running })
    }
    f.results.state = refresh.promise
    if (delayed === 'state') {
      f.results.status = { attempt: running }
      settle()
      await vi.waitFor(() => expect(f.calls.at(-1)?.action).toBe('state'))
      f.results.status = { attempt: other }
    }
    f.desk.select('history')
    await f.press('查看派工')
    await f.press('停止派工')
    f.results.status = { attempt: running }
    if (delayed === 'run') settle()
    refresh.resolve({ ...state, attempts: [running, other] })
    await pending
    await f.desk.reload()
    expect(f.desk.read().title).toBe('停止本次派工？')
    expect(f.desk.read().rows[0].info).toContain(other.runId)
    expect(f.onChanged).toHaveBeenCalledOnce()
    expect(f.calls.filter((c) => c.action === 'status').map((c) => c.previewId)).toEqual(
      delayed === 'state' && reply === 'lost' ? [preview.previewId, other.attemptId] : [other.attemptId],
    )
    expect(f.calls.filter((c) => c.action === 'run')).toHaveLength(1)
    f.close()
  })

  it('recovers a lost acknowledgement by reading the original preview once', async () => {
    const f = fixture({ run: new Error('lost reply'), status: { attempt: running } })
    await draftTask(f)
    await f.press('预览派工')
    f.results.state = { ...state, attempts: [running] }
    await f.press('确认并运行')
    expect(f.desk.read().title).toBe('Pi 执行中')
    expect(f.calls.filter((c) => c.action === 'status').map((c) => c.previewId)).toEqual([preview.previewId])
    expect(f.calls.filter((c) => c.action === 'run')).toHaveLength(1)
    f.close()
  })

  it.each(['absent', 'unavailable'])('recovers by ID when the history entry is %s', async (history) => {
    const f = fixture({ run: new Error('lost reply'), status: { attempt: running } })
    await draftTask(f)
    await f.press('预览派工')
    f.results.state = history === 'absent' ? state : new Error('history read failed')
    await f.press('确认并运行')
    expect(f.desk.read().title).toBe('Pi 执行中')
    expect(f.calls.filter((c) => c.action === 'status')).toEqual([
      { action: 'status', homeId: home.homeId, previewId: preview.previewId },
    ])
    expect(f.calls.filter((c) => c.action === 'run')).toHaveLength(1)
    f.close()
  })

  it('keeps the unresolved launch ID across disconnection and retries only status in the same home', async () => {
    const f = fixture({ run: new Error('lost reply'), status: new Error('disconnected') })
    await draftTask(f)
    await f.press('预览派工')
    f.results.state = new Error('history read failed')
    await f.press('确认并运行')
    const warning = f.desk.read().rows[0]
    expect(warning.title).toContain('结果未知')
    expect(warning.info).toContain(preview.previewId)
    expect(warning.tone).toBe('warning')
    expect(JSON.stringify(f.desk.read())).not.toContain('还没有已确认')
    f.desk.select('import')
    f.desk.select('history')
    f.close()
    const different = fixture({ state: { ...state, homeId: 'h_b' } }, { ...home, homeId: 'h_b' })
    await vi.waitFor(() => expect(different.desk.read().busy).toBe(false))
    different.desk.select('history')
    expect(JSON.stringify(different.desk.read())).not.toContain(preview.previewId)
    different.close()
    const next = fixture({ state: new Error('history read failed'), status: { attempt: running } })
    await vi.waitFor(() => expect(next.desk.read().busy).toBe(false))
    await next.press('核对派工状态')
    expect(next.desk.read().title).toBe('Pi 执行中')
    expect(next.calls.filter((c) => c.action === 'status')).toEqual([
      { action: 'status', homeId: home.homeId, previewId: preview.previewId },
    ])
    expect([...f.calls, ...next.calls].filter((c) => c.action === 'run')).toHaveLength(1)
    next.close()
  })

  it('clears a launch warning only for the matching unconsumed preview', async () => {
    const f = fixture({ run: new Error('rejected'), status: { preview: { ...preview, homeId: 'h_b' } } })
    await draftTask(f)
    await f.press('预览派工')
    await f.press('确认并运行')
    expect(f.desk.read().rows[0].title).toContain('结果未知')
    f.results.status = { preview }
    await f.press('核对派工状态')
    expect(f.desk.read().message).toContain('尚未确认')
    expect(f.desk.read().message).toContain(preview.previewId)
    expect(f.desk.read().rows[0].title).not.toContain('结果未知')
    expect(f.calls.filter((c) => c.action === 'run')).toHaveLength(1)
    f.close()
  })

  it('hides a launch reminder without sending a command', async () => {
    const f = fixture({ run: new Error('rejected'), status: new Error('not found') })
    await draftTask(f)
    await f.press('预览派工')
    await f.press('确认并运行')
    const count = f.calls.length
    await f.press('仅隐藏提醒，不停止派工')
    expect(f.calls).toHaveLength(count)
    expect(f.desk.read().rows[0].title).not.toContain('结果未知')
    expect(f.desk.read().message).toContain(preview.previewId)
    f.close()
  })

  it('does not replace a newer view with a delayed launch lookup', async () => {
    const lookup = deferred()
    const f = fixture({ run: new Error('lost reply'), status: lookup.promise })
    await draftTask(f)
    await f.press('预览派工')
    const recovering = f.press('确认并运行')
    await vi.waitFor(() => expect(f.calls.at(-1)?.action).toBe('status'))
    f.desk.select('config')
    f.desk.set('repository', 'acme/new')
    f.results.state = { ...state, attempts: [running] }
    lookup.resolve({ attempt: running })
    await recovering
    expect(f.desk.read().tab).toBe('config')
    expect(f.desk.read().fields?.find((field) => field.key === 'repository')?.value).toBe('acme/new')
    expect(f.calls.filter((c) => c.action === 'run')).toHaveLength(1)
    f.close()
  })

  it.each(['stopping', 'stopped'])('retains a %s receipt if the next status read fails', async (phase) => {
    const stopped = { ...running, state: phase }
    const f = fixture({
      state: { ...state, attempts: [running] },
      status: { attempt: running },
      stop: { attempt: stopped },
    })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.select('history')
    await f.press('查看派工')
    await f.press('停止派工')
    f.results.status = new Error('offline')
    await f.press('确认停止')
    expect(f.desk.read().title).toBe(phase === 'stopping' ? '停止中' : '已停止')
    expect(f.desk.read().error).toBe('offline')
    const actions = f.desk.read().actions.map((button) => button.label)
    expect(actions).not.toContain('确认停止')
    expect(actions).not.toContain('继续执行')
    f.results.status = { attempt: { ...stopped, state: 'stopped' } }
    await f.press('刷新状态')
    expect(f.desk.read().title).toBe('已停止')
    expect(f.calls.filter((c) => c.action === 'stop')).toHaveLength(1)
    f.close()
  })

  it.each([other, { ...running, homeId: 'h_b' }])('rejects a mismatched stop receipt', async (wrong) => {
    const f = fixture({
      state: { ...state, attempts: [running] },
      status: { attempt: running },
      stop: { attempt: wrong },
    })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.select('history')
    await f.press('查看派工')
    await f.press('停止派工')
    await f.press('确认停止')
    expect(f.desk.read().error).toContain('不匹配')
    expect(f.calls.at(-1)?.action).toBe('stop')
    f.close()
  })

  it.each(['consumed', 'expired'])('checks the original ID after a %s preview was not discarded', async (reason) => {
    const f = fixture({
      discard: { discarded: false },
      status: reason === 'consumed' ? { attempt: running } : new Error('expired'),
    })
    await draftTask(f)
    await f.press('预览派工')
    await f.press('取消派工')
    expect(f.calls.at(-1)).toEqual({ action: 'status', homeId: home.homeId, previewId: preview.previewId })
    expect(f.desk.read().message).not.toContain('已撤销')
    if (reason === 'consumed') expect(f.desk.read().title).toBe('Pi 执行中')
    else expect(f.desk.read().message).toContain('未找到待撤销的预览')
    expect(f.calls.some((c) => c.action === 'run')).toBe(false)
    f.close()
  })

  it('identifies a competing confirmation in history before exposing the other attempt', async () => {
    const f = fixture({ run: { created: false, attempt: other }, status: { attempt: other } })
    await draftTask(f)
    await f.press('预览派工')
    f.results.state = { ...state, attempts: [other] }
    await f.press('确认并运行')
    expect(f.desk.read().title).toBe('最近派工')
    expect(f.desk.read().message).toContain('本次任务未启动')
    expect(f.desk.read().message).toContain(other.attemptId)
    expect(JSON.stringify(f.desk.read())).not.toContain('停止派工')
    expect(f.calls.some((c) => c.action === 'status' || c.action === 'stop')).toBe(false)
    await f.press('查看已有派工')
    expect(f.calls.at(-1)).toMatchObject({ action: 'status', previewId: other.attemptId })
    expect(f.desk.read().rows[1].text).toBe(other.preview.spec.goal)
    f.close()
  })

  it('opens a same-ID replay without another launch', async () => {
    const f = fixture({ run: { created: false, attempt: running } })
    await draftTask(f)
    await f.press('预览派工')
    await f.press('确认并运行')
    expect(f.desk.read().title).toBe('Pi 执行中')
    expect(f.desk.read().message).toBe('')
    expect(f.calls.filter((c) => c.action === 'run')).toHaveLength(1)
    f.close()
  })

  it('never recovers a confirmation into another home after disconnect', async () => {
    const launch = deferred()
    const f = fixture({ run: launch.promise })
    await draftTask(f)
    await f.press('预览派工')
    const pending = f.press('确认并运行')
    f.close()
    launch.resolve({ created: true, attempt: running })
    await pending
    expect(f.calls.at(-1)?.action).toBe('run')
    expect(f.onChanged).not.toHaveBeenCalled()
  })

  it.each(['navigate', 'disconnect'])('discards a visible preview on %s, even during reload', async (exit) => {
    const f = fixture()
    await draftTask(f)
    await f.press('预览派工')
    const read = deferred()
    f.results.state = read.promise
    const reloading = f.desk.reload()
    if (exit === 'navigate') f.desk.select('history')
    f.close()
    read.resolve(state)
    await reloading
    expect(f.calls.filter((c) => c.action === 'discard')).toEqual([
      { action: 'discard', homeId: home.homeId, previewId: preview.previewId },
    ])
  })

  it('discards a late plan after navigation without replacing the current list', async () => {
    const reply = deferred()
    const f = fixture({ plan: reply.promise })
    await draftTask(f)
    const pending = f.press('预览派工')
    f.desk.select('history')
    reply.resolve({ preview: { ...preview, spec }, issue, project, warning: 'Check scope' })
    await pending
    expect(f.calls.at(-1)).toEqual({ action: 'discard', homeId: home.homeId, previewId: preview.previewId })
    expect(f.desk.read().title).toBe('最近派工')
    expect(f.desk.read().error).toBe('')
    f.close()
  })

  it('drops titles for replaced and removed revisions until an explicit remote refresh', async () => {
    const f = fixture()
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.select('inbox')
    await f.press('读取收件箱')
    const box = { repositoryId: source.repositoryId, sources: [source], available: true }
    f.results.state = { ...state, inboxes: [box] }
    await f.desk.reload()
    expect(f.desk.read().rows[1].info).toBe(issue.title)
    const revised = { ...source, contentHash: 'e'.repeat(64) }
    const currentBox = { ...box, sources: [revised] }
    f.results.state = { ...state, inboxes: [currentBox] }
    await f.desk.reload()
    expect(f.desk.read().rows[1].info).toBeUndefined()
    expect(f.calls.filter((c) => c.action === 'inbox')).toHaveLength(1)
    f.results.inbox = { inbox: currentBox, issues: [{ source: revised, title: 'New title' }] }
    await f.press('读取收件箱')
    expect(f.desk.read().rows[1].info).toBe('New title')
    f.results.state = state
    await f.desk.reload()
    f.results.state = { ...state, inboxes: [currentBox] }
    await f.desk.reload()
    expect(f.desk.read().rows[1].info).toBeUndefined()
    f.close()
  })

  it('updates local history after a late inbox read revokes a running attempt', async () => {
    const sync = deferred()
    const f = fixture({ state: { ...state, attempts: [running] }, inbox: sync.promise })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.select('inbox')
    const read = f.press('读取收件箱')
    f.desk.select('history')
    expect(f.desk.read().rows[0].info).toContain('Pi 执行中')
    f.results.state = { ...state, attempts: [{ ...running, state: 'stopping' }] }
    sync.resolve({ inbox: { ...inbox, sources: [] }, issues: [] })
    await read
    expect(f.desk.read().tab).toBe('history')
    expect(f.desk.read().rows[0].info).toContain('停止中')
    expect(f.desk.read().message).toBe('')
    expect(f.calls.map((c) => c.action)).toEqual(['state', 'inbox', 'state'])
    f.close()
  })

  it('renders an invalid legacy retry deadline without breaking the inbox', async () => {
    const f = fixture({ state: { ...state, inboxes: [{ ...inbox, retryAtMs: 9.22e18 }] } })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.select('inbox')
    expect(f.desk.read().rows[0].info).toContain('时间无效')
    expect(f.desk.read().rows[1].title).toBe('acme/app#42')
    f.close()
  })

  it('refreshes linked tickets without redirecting or clearing newer input after a delayed create', async () => {
    const create = deferred()
    const f = fixture({ create: create.promise })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.set('reference', 'acme/app#42')
    await f.press('预览 Issue')
    const write = f.press('确认创建并关联')
    f.desk.select('import')
    f.desk.set('reference', 'acme/app#43')
    f.results.state = { ...state, bindings: [linked] }
    create.resolve({ nodeId: linked.nodeId })
    await write
    expect(f.desk.read().tab).toBe('import')
    expect(f.desk.read().fields?.find((field) => field.key === 'reference')?.value).toBe('acme/app#43')
    expect(f.desk.read().message).toBe('')
    f.desk.select('links')
    expect(f.desk.read().rows[0].title).toContain(linked.nodeId)
    expect(f.onChanged).toHaveBeenCalledOnce()
    f.close()
  })

  it('refreshes a project disabled after navigation without replacing the newer screen', async () => {
    const disable = deferred()
    const f = fixture({ disable: { receipt: 'reviewed', project } })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.select('config')
    await f.press('停用')
    f.results.disable = disable.promise
    const write = f.press('确认停用项目')
    f.desk.select('inbox')
    f.results.state = { ...state, projects: [{ ...project, enabled: false }] }
    disable.resolve({})
    await write
    expect(f.desk.read().tab).toBe('inbox')
    expect(f.desk.read().rows[0].title).toContain('请先在项目中启用仓库')
    expect(f.desk.read().message).toBe('')
    expect(f.onChanged).toHaveBeenCalledOnce()
    f.close()
  })
})

describe('desktop GitHub consent', () => {
  it('confirms an attached ticket by the resolved node and omits the create-only parent', async () => {
    const f = fixture({
      preview: { action: 'attach', nodeId: linked.nodeId, project, issue, receipt: 'reviewed' },
      attach: { nodeId: linked.nodeId },
    })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.set('reference', 'acme/app#42')
    f.desk.set('parentOverride', 'STORY-0002')
    await f.press('预览 Issue')
    expect(f.calls.at(-1)).toMatchObject({ action: 'preview', parentId: 'STORY-0002' })
    await f.press('确认关联已有票')
    expect(f.calls.find((c) => c.action === 'attach')).toEqual({
      action: 'attach',
      homeId: home.homeId,
      reference: 'acme/app#42',
      nodeId: linked.nodeId,
      confirm: 'reviewed',
    })
    f.close()
  })

  it.each([
    { ...linked, canPlan: false },
    { ...linked, nodeId: 'TICKET-0002' },
    { ...linked, source: { ...source, issueId: '23' } },
    { ...linked, source: { ...source, repositoryId: '12' } },
  ])('hides history redraft for an ineligible or relinked binding', async (binding) => {
    const f = fixture({ state: { ...state, attempts: [attempt], bindings: [binding] } })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.select('history')
    await f.press('查看派工')
    expect(f.desk.read().actions.map((button) => button.label)).not.toContain('重新拟定')
    f.close()
  })

  it.each([source, { ...source, issueId: '23' }])('rechecks source identity before reusing a spec', async (fresh) => {
    const f = fixture({
      state: { ...state, attempts: [attempt], bindings: [linked] },
      preview: { action: 'accept', nodeId: linked.nodeId, issue: { ...issue, source: fresh } },
    })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.select('history')
    await f.press('查看派工')
    await f.press('重新拟定')
    expect(f.calls.at(-1)).toEqual({ action: 'preview', homeId: home.homeId, nodeId: linked.nodeId })
    if (fresh === source) {
      expect(f.desk.read().fields?.find((field) => field.key === 'goal')?.value).toBe(spec.goal)
    } else {
      expect(f.desk.read().error).toContain('已变化')
      expect(f.desk.read().fields).toBeUndefined()
    }
    f.close()
  })

  it('offers planning only for bindings locally eligible according to the daemon', async () => {
    const binding = { source, leaf: true, archived: false, active: false, detached: false, missing: false }
    const f = fixture({
      state: {
        ...state,
        bindings: [
          { ...binding, nodeId: 'TICKET-0001', canPlan: false },
          { ...binding, nodeId: 'TICKET-0002', canPlan: true },
        ],
      },
    })
    await vi.waitFor(() => expect(f.desk.read().busy).toBe(false))
    f.desk.select('links')
    const buttons = f.desk.read().rows.map((r) => r.actions?.map((a) => a.label))
    expect(buttons[0]).toContain('核对来源')
    expect(buttons[0]).not.toContain('拟定任务')
    expect(buttons[1]).toContain('拟定任务')
    f.close()
  })

  it('does no remote work until asked and keeps raw remote content out of the request', async () => {
    const { desk, calls, close, press } = fixture()
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    expect(calls).toEqual([{ action: 'state', homeId: 'h_a' }])
    desk.set('reference', 'acme/app#42')
    await press('预览 Issue')
    expect(calls.map((c) => c.action)).toEqual(['state', 'preview'])
    expect(JSON.stringify(desk.read())).toContain('/omt run')
    await press('确认创建并关联')
    expect(calls.find((c) => c.action === 'create')).toEqual({
      action: 'create',
      homeId: 'h_a',
      reference: 'acme/app#42',
      confirm: 'frozen',
    })
    expect(JSON.stringify(calls)).not.toContain('/omt run')
    expect(calls.some((c) => c.action === 'run')).toBe(false)
    close()
  })
  it('confirms the same local configuration and receipt that the operator reviewed', async () => {
    const receipt = 'f'.repeat(64)
    const { desk, calls, close, press } = fixture({
      state: { ...state, projects: [] },
      configure: { warning: 'v5', receipt, project },
    })
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    desk.set('repository', 'acme/app')
    desk.set('parentId', project.parentId)
    await press('核对配置')
    expect(calls.at(-1)?.confirm).toBeUndefined()
    desk.set('parentId', 'STORY-0002')
    await press('确认启用项目')
    expect(calls.filter((c) => c.action === 'configure').at(-1)).toEqual({
      homeId: home.homeId,
      action: 'configure',
      confirm: receipt,
      repository: 'acme/app',
      parentId: project.parentId,
      codeDir: '/repo',
    })
    close()
  })
  it('requires a new click after planning and confirms only the frozen ID once', async () => {
    const { desk, calls, close, press } = fixture()
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    desk.select('inbox')
    await press('读取收件箱')
    await press('拟定任务')
    desk.set('goal', spec.goal)
    desk.set('paths', spec.paths[0])
    desk.set('check', spec.check)
    await press('预览派工')
    expect(calls.find((c) => c.action === 'plan')).toEqual({
      action: 'plan',
      homeId: 'h_a',
      spec,
      reference: 'acme/app#42',
    })
    expect(calls.some((c) => c.action === 'run')).toBe(false)
    const approve = desk.read().actions.find((b) => b.label === '确认并运行')!
    desk.set('goal', 'modified after preview')
    await Promise.all([approve.run(), approve.run()])
    expect(calls.filter((c) => c.action === 'run')).toEqual([
      { action: 'run', previewId: preview.previewId, confirm: true, homeId: 'h_a' },
    ])
    expect(JSON.stringify(desk.read())).toContain('等待人工复核')
    expect(JSON.stringify(calls)).not.toContain('Remote title')
    close()
  })
  it('drops an approval when the issue changes while drafting, keeping local edits', async () => {
    const changed = { ...issue, body: 'revised remotely', source: { ...source, contentHash: 'e'.repeat(64) } }
    const { desk, calls, close, press } = fixture({
      plan: { preview: { ...preview, spec }, issue: changed, project, warning: 'check' },
      discard: { discarded: true },
    })
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    desk.select('inbox')
    await press('读取收件箱')
    await press('拟定任务')
    desk.set('goal', spec.goal)
    desk.set('paths', spec.paths[0])
    desk.set('check', spec.check)
    await press('预览派工')
    expect(calls.at(-1)).toMatchObject({ action: 'discard', previewId: preview.previewId })
    expect(desk.read().title).toBe('拟定本地任务')
    expect(desk.read().error).toContain('重新预览')
    expect(desk.read().fields?.find((f) => f.key === 'goal')?.value).toBe(spec.goal)
    expect(JSON.stringify(desk.read())).toContain('revised remotely')
    expect(calls.some((c) => c.action === 'run')).toBe(false)
    close()
  })
  it('cancels pending dispatch and rejects stale approvals across navigation and disconnect', async () => {
    const linked = {
      nodeId: 'TICKET-0001',
      source: { ...source, ready: false },
      leaf: true,
      canPlan: true,
      detached: false,
      missing: false,
    }
    const { desk, calls, close, press } = fixture({
      state: { ...state, bindings: [linked] },
      discard: { discarded: true },
      preview: { action: 'accept', nodeId: linked.nodeId, issue, project, changes: [], receipt: 'ticket' },
    })
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    desk.select('links')
    await press('拟定任务')
    desk.set('goal', spec.goal)
    desk.set('paths', spec.paths[0])
    desk.set('check', spec.check)
    await press('预览派工')
    const button = desk.read().actions.find((a) => a.label === '确认并运行')!
    await press('取消派工')
    await button.run()
    close()
    await button.run()
    expect(calls.map((c) => c.action)).toContain('discard')
    expect(calls.find((c) => c.action === 'plan')).toMatchObject({ nodeId: linked.nodeId })
    expect(calls.some((c) => c.action === 'run')).toBe(false)
  })
  it('keeps controls out of remote labels and drops late responses after switching workspaces', async () => {
    expect(plain('ABC\u202e.gh\u001b[2J')).not.toMatch(/[\u202e\u001b]/)
    let resolve!: (v: unknown) => void
    const p = new Promise((r) => {
      resolve = r
    })
    const { desk, close, press, onChanged } = fixture({ preview: p })
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    desk.set('reference', 'acme/app#42')
    const read = press('预览 Issue')
    close()
    resolve({ action: 'create', issue, project, receipt: 'stale' })
    await read
    expect(JSON.stringify(desk.read())).not.toContain('Remote title')
    expect(onChanged).not.toHaveBeenCalled()
  })
})
