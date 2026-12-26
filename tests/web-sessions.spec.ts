import { afterEach, describe, expect, it, vi } from 'vitest'
import { mainSession } from '../src/client/main-session.ts'
import { OmtController } from '../src/client/controller.ts'
import type { RpcResultLike } from '../src/client/trigger/source.ts'

type Payload = { id?: string; sessionId?: string; scope?: string; expectedHomeId?: string; attemptId?: string }
const id = 'TICKET-0001'
const run = 'RUN-0001'
const ok = (value: unknown): RpcResultLike => ({ ok: true, value })
const doc = (title: string, scope = 'workspace') => ok({
  home: '/sample', scope, body: title, node: { id, title, status: 'open', priority: 1 },
})
const composerDoc = () => ok({ home: '/sample', homeId: 'original', scope: 'workspace', node: { id, revision: 1 } })
const receipt = (attemptId: string | undefined) => ({ id, attemptId, sessionId: 'A', homeId: 'original', revision: 2 })
function deferred() {
  let resolve!: (result: RpcResultLike) => void
  const result = new Promise<RpcResultLike>(done => { resolve = done })
  return { resolve, result }
}

function setup(override?: (method: string, args: Payload) => Promise<RpcResultLike> | undefined) {
  const calls: { method: string; args: Payload }[] = []
  const controller = new OmtController({
    async call(_channel, method, payload) {
      const args = payload as Payload
      calls.push({ method, args })
      const value = override?.(method, args)
      if (value) return value
      if (method === 'tree') return ok([{ id, title: args.sessionId }])
      if (method === 'get') return doc(args.sessionId ?? 'original', args.scope)
      const homeId = args.sessionId ?? 'global'
      if (method === 'run-show') return ok({ run: { id: run, homeId, title: args.sessionId }, items: [] })
      if (method === 'run-list') return ok({ homeId, runs: [] })
      if (method === 'run-create') return ok({ run: { id: run, homeId }, added: [id], addedRunning: [], skippedDone: 0, skippedArchived: 0 })
      if (method === 'create') return ok({ id: 'EPIC-0001' })
      return ok([])
    },
  })
  return { controller, calls }
}

afterEach(() => {
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

describe('DSH Web workspace changes', () => {
  it('reads and caches qualified references by owner and rejects mismatched replies', async () => {
    const original = id + '@old%2Chome'
    const replacement = id + '@new'
    let homeId = 'old,home'
    const { controller, calls } = setup(method => method === 'get'
      ? Promise.resolve(ok({ homeId, scope: 'workspace', node: { id, title: homeId } })) : undefined)
    controller.noteSession('A')
    await controller.ensureSummaries('A', [original, replacement, id, id + '@bad%'])
    expect(calls.map(c => c.args.expectedHomeId)).toEqual(['old,home', 'new', undefined])
    expect(controller.summaries.getSnapshot()).toMatchObject({ [original]: { id, title: 'old,home' } })
    expect(controller.summaries.getSnapshot()[replacement]).toBeUndefined()
    expect(controller.summaries.getSnapshot()[id]).toBeUndefined()
    homeId = 'new'
    await controller.ensureSummaries('A', [original, replacement])
    expect(calls).toHaveLength(4)
    expect(controller.summaries.getSnapshot()[replacement]?.title).toBe('new')
    expect(controller.summaries.getSnapshot()[original]?.title).toBe('old,home')
    await controller.select(original, 'A')
    expect(calls.at(-1)?.args).toMatchObject({ id, expectedHomeId: 'old,home' })
    expect(controller.doc.getSnapshot()).toMatchObject({ status: 'error', id, homeId: 'old,home' })
    expect(controller.active.getSnapshot()).toBeUndefined()
    await controller.select(replacement, 'A')
    expect(controller.active.getSnapshot()).toMatchObject({ id, homeId: 'new' })
    controller.dispose()
  })

  it('uses the opened document owner on updates, execution and run joins at a reused path', async () => {
    const ack = deferred()
    const homeId = 'original'
    const { controller, calls } = setup(method => {
      if (method === 'get') return Promise.resolve(ok({ homeId, home: '/same', scope: 'workspace', body: 'v1', node: { id, revision: 1 } }))
      if (method === 'execute') return ack.result
      if (method === 'run-list') return Promise.resolve(ok({ homeId: 'replacement', runs: [] }))
    })
    controller.noteSession('A')
    await controller.select(id, 'A', 'workspace')
    expect(controller.active.getSnapshot()).toMatchObject({ id, homeId })
    await controller.setPriority(id, 1, 'A', 'workspace')
    await controller.setStatus(id, 'open', 'A', 'workspace')
    await controller.rename(id, 'title', 'A', 'workspace')
    await controller.appendNote(id, 'note', 'A', 'workspace')
    await controller.setArchived(id, false, 'A', 'workspace')
    await controller.saveBody(id, 'draft', 1, 'A', 'workspace')
    expect(calls.filter(c => c.method === 'update').map(c => c.args.expectedHomeId)).toEqual(Array(6).fill(homeId))
    expect(calls.filter(c => c.method === 'get').slice(1).every(c => c.args.expectedHomeId === homeId)).toBe(true)
    await controller.joinRun(id, 'A', homeId)
    expect(calls.some(c => c.method === 'run-create')).toBe(false)
    const submit = vi.fn(() => true)
    const result = controller.executeTicket(id, 'A', homeId, submit)
    expect(calls.at(-1)?.args).toMatchObject({ id, expectedHome: '/same', expectedHomeId: homeId })
    const current = controller.doc.getSnapshot()
    if (current.status !== 'ready') throw new Error('document not ready')
    controller.doc.set({ ...current, data: { ...current.data, homeId: 'replacement' } })
    ack.resolve(ok(receipt(calls.at(-1)?.args.attemptId)))
    expect(await result).toBe(false)
    expect(await controller.executeTicket(id, 'A', homeId, submit)).toBe(false)
    expect(submit).not.toHaveBeenCalled()
    expect(calls.filter(c => c.method === 'execute')).toHaveLength(1)
    controller.dispose()
  })

  it.each(['accepted', 'denied', 'offline', 'same-id', 'session', 'closed', 'disposed', 'wrong-id', 'wrong-attempt', 'wrong-home'])(
    'only hands a confirmed execution for the current document to the composer (%s)', async outcome => {
      const ack = deferred()
      const { controller, calls } = setup((method, args) => {
        if (method === 'get') return Promise.resolve(composerDoc())
        if (method === 'execute-confirm') return Promise.resolve(ok({ ...receipt(args.attemptId), running: { sessionId: 'A' } }))
        if (method !== 'execute') return
        if (outcome === 'offline') return Promise.reject(new Error('transport detail'))
        return ack.result
      })
      controller.noteSession('A')
      await controller.select(id, 'A', 'workspace')
      const submit = vi.fn(() => true)
      const result = controller.executeTicket(id, 'A', 'original', submit)
      expect(calls.at(-1)).toMatchObject({ method: 'execute', args: { id, sessionId: 'A', expectedHome: '/sample', expectedHomeId: 'original', expectedRevision: 1 } })
      const claim = receipt(calls.at(-1)?.args.attemptId)
      if (outcome === 'wrong-id') claim.id = 'TICKET-9999'
      if (outcome === 'wrong-attempt') claim.attemptId = 'wrong'
      if (outcome === 'wrong-home') claim.homeId = 'other'
      if (outcome === 'session') {
        controller.noteSession('B')
        controller.noteSession('A')
      }
      if (outcome === 'same-id') await controller.select(id, 'A', 'workspace')
      if (outcome === 'closed') controller.closeDoc()
      if (outcome === 'disposed') controller.dispose()
      ack.resolve(outcome === 'denied'
        ? { ok: false, error: { message: 'denied' } }
        : ok(claim))
      expect(await result).toBe(outcome === 'accepted')
      expect(submit).toHaveBeenCalledTimes(outcome === 'accepted' ? 1 : 0)
      controller.dispose()
    },
  )

  it('discards an ordinary execution reply if a restriction arrives while waiting', async () => {
    const ack = deferred()
    const { controller, calls } = setup(method => method === 'execute' ? ack.result : method === 'get' ? Promise.resolve(composerDoc()) : undefined)
    controller.noteSession('A')
    await controller.select(id, 'A', 'workspace')
    const result = controller.executeTicket(id, 'A', 'original', () => true)
    const current = controller.doc.getSnapshot()
    if (current.status !== 'ready') throw new Error('document not ready')
    controller.doc.set({ ...current, data: { ...current.data, executionRestricted: true } })
    ack.resolve(ok(receipt(calls.at(-1)?.args.attemptId)))
    expect(await result).toBe(false)
    controller.dispose()
  })

  it('does not request execution of a restricted document even with a composer', async () => {
    const { controller, calls } = setup(method => method === 'get'
      ? Promise.resolve(ok({ home: '/sample', homeId: 'original', scope: 'workspace', node: { id, revision: 1 }, executionRestricted: true }))
      : undefined)
    controller.noteSession('A')
    await controller.select(id, 'A', 'workspace')
    expect(await controller.executeTicket(id, 'A', 'original', () => true)).toBe(false)
    expect(calls.some(call => call.method === 'execute')).toBe(false)
    controller.dispose()
  })

  it('reads only the main view and supports older snapshots', () => {
    expect(mainSession({ current: 'legacy' })).toBe('legacy')
    expect(mainSession({ byId: {} })).toBeUndefined()
    expect(mainSession({ current: 'old', byId: {
      a: { id: 'a', retainedBy: { mainView: 0 } },
      b: { id: 'b', retainedBy: { mainView: 1 } },
    } })).toBe('b')
  })

  it('does not carry cached or late @ references and pins across sessions', async () => {
    const old = deferred()
    const { controller } = setup((method, args) =>
      method === 'get' && args.id === 'TICKET-0002' ? old.result : undefined)
    controller.noteSession('A')
    await controller.ensureSummaries('A', [id])
    const pending = controller.ensureSummaries('A', ['TICKET-0002'])
    controller.noteSession('B')
    await controller.ensureSummaries('B', [id])
    old.resolve(doc('late A'))
    await pending
    expect(controller.summaries.getSnapshot()[id]?.title).toBe('B')
    await controller.select(id, 'B', 'workspace')
    controller.forget(id, 'A')
    expect(controller.active.getSnapshot()).toMatchObject({ sessionId: 'B' })
    expect(controller.doc.getSnapshot()).toMatchObject({ status: 'ready', sessionId: 'B' })
  })

  it('rejects an earlier tree reply and an edit refresh from a different session', async () => {
    const first = deferred()
    let delayed = true
    const { controller, calls } = setup((method, args) => {
      if (method === 'tree' && args.sessionId === 'A' && delayed) return first.result
    })
    controller.noteSession('A')
    await controller.select(id, 'A', 'workspace')
    const pending = controller.refreshTree('A')
    controller.noteSession('B')
    await controller.refreshTree('B')
    const current = controller.tree.getSnapshot()
    first.resolve(ok([{ id, title: 'stale' }]))
    await pending
    expect(controller.tree.getSnapshot()).toBe(current)
    delayed = false
    await controller.rename(id, 'A edit', 'A', 'workspace')
    expect(calls.filter(c => c.method === 'tree').map(c => c.args.sessionId)).toEqual(['A', 'B'])
    expect(controller.tree.getSnapshot()).toBe(current)
  })

  it('rejects late run reads, stale links, controls and picker commits across equal IDs', async () => {
    const old = deferred()
    const list = deferred()
    const { controller, calls } = setup((method, args) => {
      if (method === 'run-show' && args.sessionId === 'A') return old.result
      if (method === 'run-list' && args.sessionId === 'A') return list.result
    })
    controller.noteSession('A')
    const detail = controller.openRun(run, 'A')
    const adding = controller.joinRun(id, 'A')
    controller.noteSession('B')
    await controller.openRun(run, 'B')
    const current = controller.runDetail.getSnapshot()
    old.resolve(ok({ run: { id: run, title: 'stale' }, items: [] }))
    list.resolve(ok({ runs: [] }))
    await Promise.all([detail, adding])
    expect(controller.runDetail.getSnapshot()).toBe(current)
    await controller.showRunInPanel(run, 'A')
    await controller.runControl(run, 'cancel', undefined, 'A')
    await controller.runConfirm(run, id, 'confirm', 'A')
    expect(calls.map(c => c.method)).toEqual(['run-show', 'run-list', 'run-show'])
    expect(controller.runDetail.getSnapshot()).toBe(current)
    controller.noteSession('C')
    expect(controller.runDetail.getSnapshot()).toEqual({ status: 'idle' })
  })

  it('does not apply an old run mutation to a new session after navigating away and back', async () => {
    const reply = deferred()
    const { controller } = setup(method => method === 'run-control' ? reply.result : undefined)
    controller.noteSession('A')
    await controller.openRun(run, 'A')
    const change = controller.runControl(run, 'pause', undefined, 'A')
    controller.noteSession('B')
    controller.noteSession('A')
    await controller.openRun(run, 'A')
    const current = controller.runDetail.getSnapshot()
    reply.resolve(ok({ run: { id: run, title: 'out of date' } }))
    await change
    expect(controller.runDetail.getSnapshot()).toBe(current)
  })

  it('discards global Run state and outstanding reads and actions when creating a workspace in the same session', async () => {
    const list = deferred()
    const detail = deferred()
    const action = deferred()
    const globalRuns = [{ id: run, homeId: 'global', active: true }, { id: 'RUN-0002', homeId: 'global', active: true }]
    let pending = false
    const { controller, calls } = setup(method => {
      if (method === 'run-list') return pending ? list.result : Promise.resolve(ok({ homeId: 'global', runs: globalRuns }))
      if (method === 'run-show') return pending ? detail.result : Promise.resolve(ok({ run: globalRuns[0], items: [] }))
      if (method === 'run-control') return action.result
    })
    controller.noteSession('A')
    await controller.joinRun(id, 'A')
    await controller.openRun(run, 'A')
    expect(controller.runPicker.getSnapshot()?.options).toHaveLength(2)
    expect(controller.runDetail.getSnapshot().status).toBe('ready')
    pending = true
    const older = [controller.refreshRuns('A'), controller.openRun(run, 'A'), controller.runControl(run, 'pause', undefined, 'A')]
    controller.showTickets()
    await controller.createNode({ type: 'epic', title: 'First', scope: 'workspace' }, 'A')
    expect(controller.runDetail.getSnapshot().status).toBe('idle')
    expect(controller.runPicker.getSnapshot()).toBeUndefined()
    expect(controller.runs.getSnapshot().status).toBe('idle')
    await controller.pickRun(run, 'A')
    expect(calls.some(call => call.method === 'run-add')).toBe(false)
    list.resolve(ok({ homeId: 'global', runs: globalRuns }))
    detail.resolve(ok({ run: globalRuns[0], items: [] }))
    action.resolve({ ok: false, error: { message: 'stale action' } })
    await Promise.all(older)
    expect(controller.runDetail.getSnapshot().status).toBe('idle')
    expect(controller.runs.getSnapshot().status).toBe('idle')
    expect(controller.notice.getSnapshot()).toBeUndefined()
  })

  it('allows a new workspace join while a previous global join is still pending', async () => {
    const global = deferred()
    const local = deferred()
    let reads = 0
    const { controller, calls } = setup(method => {
      if (method === 'run-list') return ++reads === 1 ? global.result : local.result
    })
    controller.noteSession('A')
    const first = controller.joinRun(id, 'A')
    await controller.createNode({ type: 'epic', title: 'First', scope: 'workspace' }, 'A')
    const second = controller.joinRun(id, 'A')
    global.resolve(ok({ homeId: 'global', runs: [] }))
    await first
    const duplicate = controller.joinRun(id, 'A')
    expect(calls.map(call => call.method)).toEqual(['run-list', 'create', 'run-list'])
    expect(controller.runs.getSnapshot().status).toBe('idle')
    local.resolve(ok({ homeId: 'A', runs: [] }))
    await Promise.all([second, duplicate])
    expect(calls.filter(call => call.method === 'run-create')).toHaveLength(1)
    expect(controller.runs.getSnapshot()).toMatchObject({ homeId: 'A', runs: [{ id: run, homeId: 'A' }] })
    controller.dispose()
  })

  it('keeps the displayed Run home on reads and mutations even when the list moves to a namesake', async () => {
    let homeId = 'global'
    const { controller, calls } = setup(method => {
      if (method === 'run-list') return Promise.resolve(ok({ homeId, runs: [{ id: run, homeId }] }))
      if (method === 'run-show') return Promise.resolve(ok({ run: { id: run, homeId }, items: [] }))
      if (method === 'run-control' || method === 'run-confirm') {
        return Promise.resolve(ok({ run: { id: run, homeId: 'global', title: 'updated' } }))
      }
    })
    controller.noteSession('A')
    await controller.refreshRuns('A')
    await controller.openRun(run, 'A')
    homeId = 'local'
    await controller.refreshRuns('A')
    await controller.runControl(run, 'pause', undefined, 'A')
    await controller.runConfirm(run, id, 'reject', 'A')
    expect(calls.filter(c => c.method !== 'run-list').map(c => c.args.expectedHomeId)).toEqual(['global', 'global', 'global'])
    expect(controller.runs.getSnapshot()).toMatchObject({ runs: [{ id: run, homeId: 'local' }] })
    expect(controller.runDetail.getSnapshot()).toMatchObject({ data: { run: { id: run, homeId: 'global', title: 'updated' } } })
  })
})

function eventStream(controller: OmtController) {
  vi.useFakeTimers()
  let source!: { onmessage?: (e: { data: string }) => void }
  vi.stubGlobal('EventSource', class {
    constructor() { source = this }
    onmessage?: (e: { data: string }) => void
    close() {}
  })
  controller.connectEvents()
  return async () => {
    source.onmessage!({ data: '{}' })
    await vi.advanceTimersByTimeAsync(301)
  }
}

describe('DSH Web document refresh', () => {
  it.each(['offline', 'body', 'home'] as const)('protects the base if editing begins during a same-ticket read (%s)', async change => {
    const reply = deferred()
    const base = { homeId: 'one', home: '/same', scope: 'workspace', body: 'v1', node: { id, revision: 1 } }
    let reads = 0
    const { controller } = setup(method => method === 'get' ? (++reads === 1 ? Promise.resolve(ok(base)) : reply.result) : undefined)
    await controller.select(id, 'A', 'workspace')
    const before = controller.doc.getSnapshot()
    const pin = controller.active.getSnapshot()
    const read = controller.select(id, 'A', undefined, 'one')
    controller.setBodyEditing(true)
    if (change === 'offline') reply.resolve({ ok: false, error: { message: 'offline' } })
    if (change === 'body') reply.resolve(ok({ ...base, body: 'v1\n', node: { id, revision: 2 } }))
    if (change === 'home') reply.resolve(ok({ ...base, homeId: 'two' }))
    await read
    expect(controller.doc.getSnapshot()).toBe(before)
    expect(controller.active.getSnapshot()).toBe(pin)
    controller.dispose()
  })

  it('ignores a reselect reply that predates an acknowledged save', async () => {
    const old = deferred()
    const base = { homeId: 'one', home: '/same', scope: 'workspace', body: 'v1', node: { id, revision: 1 } }
    let reads = 0
    const { controller } = setup(method => {
      if (method !== 'get') return
      if (++reads === 1) return Promise.resolve(ok(base))
      if (reads === 2) return old.result
      return Promise.resolve(ok({ ...base, body: 'saved', node: { id, revision: 2 } }))
    })
    await controller.select(id, 'A', 'workspace')
    controller.setBodyEditing(true)
    const reselection = controller.select(id, 'A', 'workspace', 'one')
    await controller.saveBody(id, 'saved', 1, 'A', 'workspace', 'one')
    controller.setBodyEditing(false)
    old.resolve(ok(base))
    await reselection
    expect(controller.doc.getSnapshot()).toMatchObject({ status: 'ready', data: { body: 'saved', node: { revision: 2 } } })
    controller.dispose()
  })

  it('leaves a new draft untouched if an earlier save finishes after closing and reopening', async () => {
    const reply = deferred()
    const { controller, calls } = setup(method => method === 'update' ? reply.result : undefined)
    await controller.select(id, 'A', 'workspace')
    controller.setBodyEditing(true)
    const first = controller.saveBody(id, 'old draft', 1, 'A', 'workspace')
    controller.closeDoc()
    await controller.select(id, 'A', 'workspace')
    controller.setBodyEditing(true)
    const current = controller.doc.getSnapshot()
    reply.resolve(ok({}))
    await first
    expect(calls.filter(c => c.method === 'get')).toHaveLength(2)
    expect(controller.doc.getSnapshot()).toBe(current)
  })

  it.each(['close', 'dispose', 'reselect'])('invalidates interrupted refreshes and their queued reads on %s', async how => {
    const old = deferred()
    let reads = 0
    const { controller } = setup(method => method === 'get' && ++reads === 2 ? old.result : undefined)
    const emit = eventStream(controller)
    await controller.select(id, 'A', 'workspace')
    await emit()
    await emit()
    if (how === 'close') controller.closeDoc()
    if (how === 'dispose') controller.dispose()
    if (how === 'reselect') await controller.select(id, 'B', 'global')
    const current = controller.doc.getSnapshot()
    const count = reads
    old.resolve(doc('superseded'))
    await vi.advanceTimersByTimeAsync(305)
    expect(controller.doc.getSnapshot()).toBe(current)
    expect(reads).toBe(count)
    controller.dispose()
  })

  it('replays visible run state on reconnect and ignores a retired stream', async () => {
    vi.useFakeTimers()
    const streams: { onopen?: () => void; onmessage?: (event: { data: string }) => void }[] = []
    vi.stubGlobal('EventSource', class {
      constructor() { streams.push(this) }
      onopen?: () => void
      onmessage?: (e: { data: string }) => void
      close() {}
    })
    const { controller, calls } = setup()
    controller.noteSession('A')
    await controller.openRun(run, 'A')
    const stop = controller.connectEvents()
    streams[0]!.onmessage!({ data: JSON.stringify({ run: { id: run } }) })
    stop()
    controller.connectEvents()
    stop()
    const live = streams[1]!
    live.onopen!()
    live.onmessage!({ data: '{}' })
    await vi.advanceTimersByTimeAsync(305)
    expect(calls.filter(c => c.method === 'run-show')).toHaveLength(1)
    live.onopen!()
    await vi.advanceTimersByTimeAsync(305)
    expect(calls.filter(c => c.method === 'run-show')).toHaveLength(2)
    controller.dispose()
  })

  it.each(['loading', 'error'])('retries a Run in the %s state on SSE reconnect without accepting a stale reply', async status => {
    vi.useFakeTimers()
    let stream!: { onopen?: () => void }
    vi.stubGlobal('EventSource', class {
      constructor() { stream = this }
      onopen?: () => void
      close() {}
    })
    const old = deferred()
    let reads = 0
    const { controller, calls } = setup(method => {
      if (method === 'run-list') return Promise.resolve(ok({ homeId: 'local', runs: [{ id: run, homeId: 'local' }] }))
      if (method !== 'run-show') return
      if (++reads === 1) return status === 'loading' ? old.result : Promise.reject(new Error('offline'))
      return Promise.resolve(ok({ run: { id: run, homeId: 'local', status: 'paused' }, items: [] }))
    })
    controller.noteSession('A')
    controller.connectEvents()
    stream.onopen!()
    await controller.refreshRuns('A')
    const first = controller.openRun(run, 'A')
    if (status === 'error') await first
    expect(controller.runDetail.getSnapshot().status).toBe(status)
    stream.onopen!()
    await vi.advanceTimersByTimeAsync(305)
    old.resolve(ok({ run: { id: run, homeId: 'local', status: 'running' }, items: [] }))
    await first
    expect(controller.runDetail.getSnapshot()).toMatchObject({ status: 'ready', data: { run: { status: 'paused' } } })
    expect(calls.filter(c => c.method === 'run-show').map(c => c.args.expectedHomeId)).toEqual(['local', 'local'])
    stream.onopen!()
    controller.closeRunDetail()
    await controller.openRun(run, 'A')
    await vi.advanceTimersByTimeAsync(305)
    expect(reads).toBe(3)
    controller.dispose()
  })

  it('preserves the scope of an interrupted selection and permits retry', async () => {
    const { controller } = setup(method => method === 'get' ? Promise.reject(new Error('transport')) : undefined)
    await controller.select(id, 'A', 'global')
    expect(controller.doc.getSnapshot()).toMatchObject({ status: 'error', id, sessionId: 'A', scope: 'global' })
  })

  it('keeps the ready doc through a disconnect and coalesces the next change during a read', async () => {
    const slow = deferred()
    let reads = 0
    const { controller } = setup(method => {
      if (method !== 'get') return
      reads++
      if (reads === 2) return Promise.reject(new Error('transport'))
      if (reads === 3) return slow.result
      return Promise.resolve(doc('version ' + reads))
    })
    const emit = eventStream(controller)
    await controller.select(id, 'A', 'workspace')
    await emit()
    expect(controller.doc.getSnapshot()).toMatchObject({ status: 'ready', data: { body: 'version 1' } })
    await emit()
    await emit()
    await emit()
    expect(reads).toBe(3)
    slow.resolve(doc('stale'))
    await vi.advanceTimersByTimeAsync(301)
    expect(reads).toBe(4)
    expect(controller.doc.getSnapshot()).toMatchObject({ status: 'ready', data: { body: 'version 4' } })
    controller.dispose()
  })

  it('updates a closed pin without reopening the document or resurrecting a cleared pin', async () => {
    const old = deferred()
    let reads = 0
    const { controller, calls } = setup(method => {
      if (method === 'get') return ++reads === 3 ? old.result : Promise.resolve(doc('v' + reads, 'global'))
    })
    const emit = eventStream(controller)
    await controller.select(id, 'A', 'global')
    controller.closeDoc()
    await emit()
    expect(controller.doc.getSnapshot().status).toBe('idle')
    expect(controller.active.getSnapshot()?.title).toBe('v2')
    expect(calls.filter(c => c.method === 'get').at(-1)?.args).toEqual({ id, sessionId: 'A', scope: 'global' })
    await emit()
    controller.clearActive()
    old.resolve(doc('late'))
    await vi.advanceTimersByTimeAsync(5)
    expect(controller.active.getSnapshot()).toBeUndefined()
    controller.dispose()
  })
})
