import { dirname } from 'node:path'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { OmtController } from '../src/client/controller.ts'
import { HANDOFF_WINDOW_MS } from '../src/execute-handoff.ts'
import type { RpcCaller } from '../src/client/trigger/source.ts'
import { createOmtRpcHandler } from '../src/host/rpc.ts'
import { RunningRegistry } from '../src/host/running.ts'
import { BoundSkillGate } from '../src/host/skill-gate.ts'
import { createRuntimeFixture, type RuntimeFixture } from './mocks/runtime-fixture.ts'

function latch() {
  let release!: () => void
  const promise = new Promise<void>(resolve => { release = resolve })
  return { promise, release }
}

describe('DSH composer handoff with a real Run', () => {
  let fixture: RuntimeFixture
  let controller: OmtController
  let running: RunningRegistry
  let handler: ReturnType<typeof createOmtRpcHandler>
  let call: RpcCaller['call']
  let id: string
  let runId: string
  const dispatch = (submit: () => boolean) => controller.executeTicket(id, 'A', fixture.workspaceHome!.homeId, submit)
  const open = () => controller.select(id, 'A', 'workspace')
  const item = async () => (await fixture.service.fetchRun(fixture.workspaceHome!, runId)).items[0]!
  const owner = () => fixture.service.executorItems('A', dirname(fixture.workspaceHome!.path))

  beforeEach(async () => {
    fixture = await createRuntimeFixture({ label: 'composer', workspace: true })
    const { service, workspaceHome: home } = fixture
    const epic = await service.createNode(home!, { type: 'epic', title: 'epic' })
    const story = await service.createNode(home!, { type: 'story', title: 'story', parentId: epic.id })
    id = (await service.createNode(home!, { type: 'ticket', title: 'ticket', parentId: story.id })).id
    runId = (await service.createRun(home!, { nodeIds: [id] })).run.id
    await service.controlRun(home!, runId, 'start')
    const agents = { get: () => ({ session: { header: { cwd: dirname(home!.path) } } }) }
    running = new RunningRegistry()
    handler = createOmtRpcHandler(service, { agents, running })
    call = (_channel, method, payload) => handler(method, payload)
    controller = new OmtController({ call: (...args) => call(...args) })
    controller.noteSession('A')
    await open()
  })

  afterEach(async () => {
    vi.restoreAllMocks()
    controller?.dispose()
    await fixture?.stop()
  })

  it.each(['closed', 'switched', 'offline', 'transport-error', 'unmounted', 'rejected'])(
    'keeps an unsent claim unprivileged and retries without a new node/execute when %s', async reason => {
      const claimed = latch()
      const release = latch()
      const execute = vi.spyOn(fixture.service, 'executeNode')
      const gate = new BoundSkillGate({ getBoundSkillNames: () => ['ce-work'], hasRunningNode: s => running.forSession(s).length > 0 })
      gate.onStep('A', 1, 0)
      gate.onSkillResult('A', 'ce-work', true)
      gate.onStep('A', 1, 1)
      const guard = () => gate.guard({ sessionId: 'A', rootCallId: 'write', name: 'write', arguments: { file_path: 'src/file.ts' } })
      call = async (_channel, method, payload) => {
        const reply = await handler(method, payload)
        if (method === 'execute') {
          claimed.release()
          await release.promise
          if (reason === 'offline') throw new Error('dropped reply')
          if (reason === 'transport-error') return { ok: false, error: { code: 'internal', message: 'offline' } }
        }
        return reply
      }
      const send = vi.fn(() => {
        if (reason === 'rejected') throw new Error('composer rejected the draft')
        return reason !== 'unmounted'
      })
      const first = dispatch(send)
      await claimed.promise
      const initial = await item()
      expect(initial.state).toBe('running')
      const revision = (await fixture.service.getNodeIn(fixture.workspaceHome!, id))!.revision
      expect(guard()).toContain('in_progress')
      expect(await owner()).toEqual([])
      if (reason === 'transport-error') await open() // the new revision arrived before the transport error
      if (reason === 'closed') controller.closeDoc()
      if (reason === 'switched') {
        controller.noteSession('B')
        controller.noteSession('A')
      }
      release.release()
      expect(await first).toBe(false)
      expect(send).toHaveBeenCalledTimes(reason === 'rejected' || reason === 'unmounted' ? 1 : 0)
      expect(running.forSession('A')).toEqual([])
      call = (_channel, method, payload) => handler(method, payload)
      await open()
      const retry = vi.fn(() => true)
      expect(await dispatch(retry)).toBe(true)
      expect(retry).toHaveBeenCalledTimes(1)
      expect(execute).toHaveBeenCalledTimes(1)
      expect(await item()).toMatchObject({ state: 'running', attempts: initial.attempts })
      expect((await fixture.service.getNodeIn(fixture.workspaceHome!, id))!.revision).toBe(revision)
      expect(await owner()).toHaveLength(1)
      expect(guard()).toBeUndefined()
    },
  )

  it.each(['request', 'response'])('retries only the confirmation on a lost confirmation %s', async lost => {
    const send = vi.fn(() => true)
    const methods: string[] = []
    call = async (_channel, method, payload) => {
      methods.push(method)
      if (method === 'execute-confirm' && methods.filter(m => m === method).length === 1) {
        if (lost === 'response') await handler(method, payload)
        throw new Error('disconnected')
      }
      return handler(method, payload)
    }
    expect(await dispatch(send)).toBe(false)
    expect(running.forSession('A')).toHaveLength(lost === 'response' ? 1 : 0)
    expect(await dispatch(send)).toBe(true)
    expect(send).toHaveBeenCalledTimes(1)
    expect(methods.filter(m => m === 'execute')).toHaveLength(1)
    expect(running.forSession('A')).toHaveLength(1)
  })

  it('does not resend or grant a stale claim after a competing edit', async () => {
    expect(await dispatch(() => false)).toBe(false)
    await fixture.service.updateNodeIn(fixture.workspaceHome!, { id, title: 'revised' })
    const send = vi.fn(() => true)
    expect(await dispatch(send)).toBe(false)
    expect(send).not.toHaveBeenCalled()
    expect(running.forSession('A')).toEqual([])
    expect(await owner()).toEqual([])
    expect(await fixture.service.getNodeIn(fixture.workspaceHome!, id)).toMatchObject({ title: 'revised', status: 'in_progress' })
    await open()
    expect(await dispatch(send)).toBe(true)
    expect(send).toHaveBeenCalledTimes(1)
  })

  it('binds the receipt to one home, session, attempt and revision across concurrent Web requests', async () => {
    const { homeId, path } = fixture.workspaceHome!
    const revision = (await fixture.service.getNodeIn(fixture.workspaceHome!, id))!.revision
    const request = { id, sessionId: 'A', expectedHomeId: homeId, expectedHome: path, attemptId: 'first', expectedRevision: revision }
    const execute = vi.spyOn(fixture.service, 'executeNode')
    const results = await Promise.all(['first', 'other'].map(attemptId => handler('execute', { ...request, attemptId })))
    expect(results.filter(r => r.ok)).toHaveLength(1)
    expect(execute).toHaveBeenCalledTimes(1)
    const accepted = results.find(r => r.ok)!
    const receipt = accepted.value as { revision: number; attemptId: string }
    const confirm = { ...request, attemptId: receipt.attemptId, expectedRevision: receipt.revision }
    for (const patch of [
      { expectedHomeId: 'replacement' }, { expectedHome: '/elsewhere' }, { sessionId: 'B' },
      { attemptId: 'unrelated' }, { expectedRevision: receipt.revision + 1 },
    ]) expect((await handler('execute-confirm', { ...confirm, ...patch })).ok).toBe(false)
    expect((await handler('execute', { id, sessionId: 'B' })).ok).toBe(false)
    expect(running.forSession('A')).toEqual([])
    expect(running.forSession('B')).toEqual([])
    await fixture.service.updateNodeIn(fixture.workspaceHome!, { id, status: 'done' })
    expect((await handler('execute-confirm', confirm)).ok).toBe(false)
    expect(running.forSession('A')).toEqual([])
    expect(await owner()).toEqual([])
  })

  it('expires abandoned claims without delivering a delayed reply or blocking another browser', async () => {
    let clock = Date.now()
    vi.spyOn(Date, 'now').mockImplementation(() => clock)
    const send = vi.fn(() => true)
    call = async (_channel, method, payload) => {
      const reply = await handler(method, payload)
      if (method === 'execute') clock += HANDOFF_WINDOW_MS + 1
      return reply
    }
    expect(await dispatch(send)).toBe(false)
    expect(send).not.toHaveBeenCalled()
    expect(running.forSession('A')).toEqual([])
    controller.dispose()
    controller = new OmtController({ call: (_channel, method, payload) => handler(method, payload) })
    controller.noteSession('A')
    await open()
    expect(await dispatch(send)).toBe(true)
    expect(send).toHaveBeenCalledTimes(1)
    expect(running.forSession('A')).toHaveLength(1)
  })

  it('requires a separate user action to start over after a submitted but unconfirmed attempt expires', async () => {
    const send = vi.fn(() => true)
    call = async (_channel, method, payload) => {
      if (method === 'execute-confirm') throw new Error('offline')
      return handler(method, payload)
    }
    expect(await dispatch(send)).toBe(false)
    await open()
    vi.spyOn(Date, 'now').mockReturnValue(Date.now() + HANDOFF_WINDOW_MS + 1)
    call = (_channel, method, payload) => handler(method, payload)
    expect(await dispatch(send)).toBe(false)
    expect(send).toHaveBeenCalledTimes(1)
    expect(running.forSession('A')).toEqual([])
    await open()
    expect(await dispatch(send)).toBe(true)
    expect(send).toHaveBeenCalledTimes(2)
  })

  it('keeps early and post-confirmation clicks from overtaking an outstanding get', async () => {
    const send = vi.fn(() => true)
    const slow = latch()
    const methods: string[] = []
    call = async (_channel, method, payload) => {
      methods.push(method)
      const reply = await handler(method, payload)
      if (method === 'get') await slow.promise
      return reply
    }
    const read = open()
    const first = dispatch(send)
    expect(await dispatch(send)).toBe(false)
    expect(await first).toBe(true)
    expect(controller.doc.getSnapshot()).toMatchObject({ data: { running: { sessionId: 'A' } } })
    expect(await dispatch(send)).toBe(false)
    slow.release()
    await read
    expect(controller.doc.getSnapshot()).toMatchObject({ data: { running: { sessionId: 'A' } } })
    expect(send).toHaveBeenCalledTimes(1)
    expect(methods.filter(m => m === 'execute')).toHaveLength(1)
  })
})
