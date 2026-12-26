/**
 * RPC layer tests: the `/omt` channel handler against a REAL omt-daemon
 * (U7a) — endpoint payloads (zod-validated), result envelopes, and error
 * folding. Filter persistence assertions moved from the adapter-side
 * `ui-filters.json` file to daemon-owned storage (documented rewrite).
 */
import { existsSync, mkdirSync, writeFileSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { createOmtRpcHandler } from '../src/host/rpc.ts'
import { RecentRegistry } from '../src/host/recent.ts'
import type { OmtService } from '../src/host/service.ts'
import { createRuntimeFixture, type RuntimeFixture } from './mocks/runtime-fixture.ts'

/* eslint-disable @typescript-eslint/no-explicit-any */

type Handler = (endpoint: string, payload: unknown) => Promise<any>

let fixture: RuntimeFixture
let service: OmtService
let handler: Handler

beforeEach(async () => {
  fixture = await createRuntimeFixture({ label: 'rpc', workspace: true })
  service = fixture.service
  handler = createOmtRpcHandler(service)

  const epic = await service.createNode(fixture.globalHome, { type: 'epic', title: '用户体系' })
  const story = await service.createNode(fixture.globalHome, { type: 'story', title: '登录', parentId: epic.id })
  await service.createNode(fixture.globalHome, { type: 'ticket', title: '登录接口', parentId: story.id, body: '支持 OAuth 授权码模式' })
})

afterEach(async () => {
  await fixture.stop()
})

it('initializes an absent .omt only for explicit workspace Epic creation', async () => {
  const cwd = join(fixture.root, 'fresh-project')
  mkdirSync(cwd)
  const path = join(cwd, '.omt')
  const sessionId = 'new-session'
  const recent = new RecentRegistry()
  const call = createOmtRpcHandler(service, { recent, agents: {
    get: id => id === sessionId ? { session: { header: { cwd } } } : undefined,
  } })
  const scope = 'workspace'
  const id = 'EPIC-0001'
  const expectedHomeId = fixture.globalHome.homeId
  const originalTree = await call('tree', { sessionId })
  expect(originalTree).toMatchObject({ ok: true, value: [{ id, homeId: expectedHomeId }] })
  expect(await call('search', { sessionId })).toMatchObject({ ok: true, value: expect.arrayContaining([
    expect.objectContaining({ id, homeId: expectedHomeId }),
  ]) })
  expect((await call('create', { sessionId, scope: 'global', type: 'epic', title: 'Global' })).ok).toBe(true)
  expect((await call('create', { sessionId: 'unavailable', scope, type: 'epic', title: 'Stale' })).ok).toBe(false)
  expect((await call('get', { sessionId, scope, id })).ok).toBe(false)
  expect((await call('update', { sessionId, scope, id, title: 'Wrong' })).ok).toBe(false)
  expect(existsSync(path)).toBe(false)
  const created = await call('create', { type: 'epic', title: 'Local', scope, sessionId })
  expect(created).toMatchObject({ ok: true, value: { id } })
  recent.touch(sessionId, 'OTHER')
  expect((await call('get', { id, sessionId, expectedHomeId })).ok).toBe(false)
  expect((await call('update', { id, sessionId, expectedHomeId, title: 'Wrong' })).ok).toBe(false)
  expect(recent.list(sessionId)[0]).toBe('OTHER')
  const workspaceHomeId = (await service.homeFor(cwd)).homeId
  const child = { sessionId, parentId: id, type: 'story', title: 'Only local' }
  expect((await call('create', { ...child, expectedHomeId })).ok).toBe(false)
  expect(await call('create', { ...child, expectedHomeId: workspaceHomeId })).toMatchObject({
    ok: true, value: { id: 'STORY-0001' },
  })
  expect(await call('search', { sessionId, query: id })).toMatchObject({
    ok: true, value: [{ id, homeId: workspaceHomeId, title: 'Local' }],
  })
  expect(await call('get', { id, sessionId })).toMatchObject({
    ok: true, value: { scope, home: path, homeId: workspaceHomeId, node: { title: 'Local' } },
  })
  expect(await call('get', { id, sessionId, scope: 'global', expectedHomeId })).toMatchObject({
    ok: true, value: { homeId: expectedHomeId, node: { title: '用户体系' } },
  })
})

it('rejects a missing working directory or an occupied .omt file without writing to global', async () => {
  const cwd = join(fixture.root, 'not-created')
  const call = createOmtRpcHandler(service, { agents: { get: () => ({ session: { header: { cwd } } }) } })
  const input = { sessionId: 'alive', type: 'epic', scope: 'workspace', title: 'Local' }
  expect((await call('create', input)).ok).toBe(false)
  expect(existsSync(cwd)).toBe(false)
  mkdirSync(cwd)
  const path = join(cwd, '.omt')
  writeFileSync(path, 'unrelated')
  expect((await call('create', input)).ok).toBe(false)
  expect(readFileSync(path, 'utf8')).toBe('unrelated')
  expect((await service.tree(fixture.globalHome)).map(node => node.title)).toEqual(['用户体系'])
})

it('tree returns the assembled forest', async () => {
  const result = await handler('tree', {})
  expect(result.ok).toBe(true)
  expect(result.value).toHaveLength(1)
  expect(result.value[0].children[0].children[0].id).toBe('TICKET-0001')
})

it('search returns summaries for keyword and empty queries', async () => {
  const hits = await handler('search', { query: '登录', limit: 20 })
  expect(hits.ok).toBe(true)
  expect(hits.value.map((n: any) => n.id)).toContain('STORY-0001')

  const all = await handler('search', { query: '', limit: 20 })
  expect(all.value).toHaveLength(3)
})

it('offers the exact @ ticket before text matches, without duplicates or another home', async () => {
  const id = 'TICKET-0001'
  await service.createNode(fixture.globalHome, { type: 'epic', title: 'See TICKET-0001' })
  const result = await handler('search', { query: ' ticket-0001 ', limit: 1 })
  expect(result.value).toMatchObject([{ id, title: '登录接口', homeId: fixture.globalHome.homeId }])
  await service.updateNode({ id, append: 'See TICKET-0001' })
  const all = await handler('search', { query: id })
  expect(all.value.map((row: { id: string }) => row.id)).toEqual([id, 'EPIC-0002'])
  expect((await handler('search', { query: 'TICKET-9999' })).value).toEqual([])
})

it('get returns node detail with parent and body', async () => {
  const result = await handler('get', { id: 'TICKET-0001' })
  expect(result.ok).toBe(true)
  expect(result.value.parent.id).toBe('STORY-0001')
  expect(result.value.body).toContain('OAuth')
})

it('get folds unknown ids into an error result', async () => {
  const result = await handler('get', { id: 'TICKET-9999' })
  expect(result.ok).toBe(false)
  expect(result.error.message).toContain('NOT_FOUND')
})

it('update accepts a full body replace', async () => {
  const result = await handler('update', { id: 'TICKET-0001', body: '全新正文' })
  expect(result.ok).toBe(true)
  const shown = await handler('get', { id: 'TICKET-0001' })
  expect(shown.value.body).toContain('全新正文')
  expect(shown.value.body).not.toContain('OAuth')
})

it('rejects a stale full-body replacement by node revision', async () => {
  const before = await handler('get', { id: 'TICKET-0001' })
  expect(typeof before.value.node.revision).toBe('number')
  await service.updateNode({ id: 'TICKET-0001', append: '\n并发进度' })
  const stale = await handler('update', {
    id: 'TICKET-0001',
    body: '过期正文',
    expectedRevision: before.value.node.revision,
  })
  expect(stale.ok).toBe(false)
  const after = await handler('get', { id: 'TICKET-0001' })
  expect(after.value.body).toContain('并发进度')
})

it('get returns ancestors from root to parent', async () => {
  const result = await handler('get', { id: 'TICKET-0001' })
  expect(result.value.ancestors.map((n: { id: string }) => n.id)).toEqual(['EPIC-0001', 'STORY-0001'])
  const root = await handler('get', { id: 'EPIC-0001' })
  expect(root.value.ancestors).toEqual([])
})

it('keeps ancestor traversal in the resolved home when ids collide', async () => {
  const workspace = fixture.workspaceHome!
  const workspaceEpic = await service.createNode(workspace, { type: 'epic', title: '工作区史诗' })
  const workspaceStory = await service.createNode(workspace, { type: 'story', title: '工作区故事', parentId: workspaceEpic.id })
  await service.createNode(workspace, { type: 'ticket', title: '工作区同号票', parentId: workspaceStory.id })

  const liveSession = 'workspace-session'
  const agents = {
    get: (id: string) => id === liveSession
      ? { session: { header: { cwd: join(fixture.root, 'workspace') } } }
      : undefined,
  }
  const workspaceHandler: Handler = createOmtRpcHandler(service, { agents })

  const result = await workspaceHandler('get', {
    id: 'TICKET-0001',
    sessionId: liveSession,
  })
  expect(result.ok).toBe(true)
  expect(result.value.ancestors.map((node: { title: string }) => node.title)).toEqual(['工作区史诗', '工作区故事'])

  const globalResult = await workspaceHandler('get', {
    id: 'TICKET-0001',
    sessionId: liveSession,
    scope: 'global',
  })
  expect(globalResult.ok).toBe(true)
  expect(globalResult.value.ancestors.map((node: { title: string }) => node.title)).toEqual(['用户体系', '登录'])

  const updatedGlobal = await workspaceHandler('update', {
    id: 'TICKET-0001',
    sessionId: liveSession,
    scope: 'global',
    title: '全局票已更新',
  })
  expect(updatedGlobal.ok).toBe(true)
  const globalAfter = await workspaceHandler('get', { id: 'TICKET-0001', sessionId: liveSession, scope: 'global' })
  const workspaceAfter = await workspaceHandler('get', { id: 'TICKET-0001', sessionId: liveSession })
  expect(globalAfter.value.node.title).toBe('全局票已更新')
  expect(workspaceAfter.value.node.title).toBe('工作区同号票')
})

it('create adds a legal child and a root epic', async () => {
  const child = await handler('create', { type: 'ticket', title: '新票', parentId: 'STORY-0001' })
  expect(child.ok).toBe(true)
  expect(child.value.type).toBe('ticket')
  const epic = await handler('create', { type: 'epic', title: '新史诗', scope: 'global' })
  expect(epic.ok).toBe(true)
  expect(epic.value.type).toBe('epic')
})

it('rejects root epic creation without an explicit scope', async () => {
  const result = await handler('create', { type: 'epic', title: '无归属史诗' })
  expect(result.ok).toBe(false)
  expect(result.error.code).toBe('bad-request')
  expect(result.error.message).toContain('scope')
})

it('rejects workspace Epic creation when no live session supplies a cwd', async () => {
  const result = await handler('create', { type: 'epic', title: '无工作区史诗', scope: 'workspace' })
  expect(result.ok).toBe(false)
  expect(result.error.code).toBe('bad-request')
  expect(result.error.message).toContain('live session')
})

it('update accepts title and priority', async () => {
  const result = await handler('update', { id: 'TICKET-0001', title: '登录接口 v2', priority: 2 })
  expect(result.ok).toBe(true)
  expect(result.value.title).toBe('登录接口 v2')
  expect(result.value.priority).toBe(2)
})

it('rejects invalid payloads and unknown endpoints', async () => {
  const badPayload = await handler('get', { id: 42 })
  expect(badPayload.ok).toBe(false)
  expect(badPayload.error.code).toBe('bad-request')

  const conflictingUpdate = await handler('update', { id: 'TICKET-0001', body: '正文', append: '进度' })
  expect(conflictingUpdate.ok).toBe(false)
  expect(conflictingUpdate.error.code).toBe('bad-request')

  const unknown = await handler('nope', {})
  expect(unknown.ok).toBe(false)
  expect(unknown.error.code).toBe('bad-request')
})

it('skills returns catalog rows plus missing binds', async () => {
  const prompt = {
    getSettings: () => ({ extraPrompt: '拆票标题用中文', boundSkillNames: ['ce-plan', 'gone'] }),
    listCatalog: async () => [{ name: 'ce-plan', description: 'plan' }, { name: 'omt', description: 'omt' }],
  }
  const skillsHandler: Handler = createOmtRpcHandler(service, { prompt })
  const withSession = await skillsHandler('skills', { sessionId: 's1' })
  expect(withSession.ok).toBe(true)
  const result = await skillsHandler('skills', {})
  expect(result.ok).toBe(true)
  expect(result.value.extraPrompt).toBe('拆票标题用中文')
  expect(result.value.skills).toEqual([
    { name: 'ce-plan', description: 'plan', bound: true, missing: false },
    { name: 'omt', description: 'omt', bound: false, missing: false },
    { name: 'gone', description: '', bound: true, missing: true },
  ])
})

// REWRITTEN for U7a: was persisted to <home>/ui-filters.json (disk read
// asserted); the bag now lives in daemon storage (ui/filters-get|set), so
// persistence is proven by a FRESH service over the same runtime seeing the
// saved values instead of a file read.
it('filters-get defaults and filters-set persists via the daemon (STORY-0023)', async () => {
  const fresh = await handler('filters-get', {})
  expect(fresh.ok).toBe(true)
  expect(fresh.value).toEqual({
    query: '', showArchived: false, types: [], statuses: [], priorities: [], showId: false, sortOrder: 'none',
  })

  const saved = await handler('filters-set', {
    filters: { query: '登录', statuses: ['open', 'in_progress'], sortOrder: 'priority-desc' },
  })
  expect(saved.ok).toBe(true)
  expect(saved.value).toEqual({
    query: '登录', showArchived: false, types: [], statuses: ['open', 'in_progress'], priorities: [], showId: false, sortOrder: 'priority-desc',
  })

  const reloaded = await handler('filters-get', {})
  expect(reloaded.value).toEqual(saved.value)

  // Persistence is server-side: a brand-new client on the same daemon
  // observes the saved bag (the old assertion read ui-filters.json). U4:
  // the DSH surface persists under its surface-prefixed key.
  const { OmtService, DSH_FILTERS_KEY } = await import('../src/host/service.ts')
  const freshService = new OmtService({ runtimeDir: fixture.runtimeDir, name: 'rpc-persist-probe', noSpawn: true })
  try {
    await freshService.ready()
    const probe = await freshService.filtersGet(fixture.globalHome, DSH_FILTERS_KEY)
    expect(probe.query).toBe('登录')
    expect(probe.sortOrder).toBe('priority-desc')
  } finally {
    await freshService.close()
  }
})

// REWRITTEN for U7a: the corrupt-file case has no direct equivalent — bags
// are validated BEFORE they reach daemon storage. Degradation is still
// exercised by storing an out-of-contract bag through the RAW service
// (which skips validation) and asserting the RPC read coerces it back to
// defaults; unknown/invalid patches keep their INVALID_INPUT refusal.
it('filters-set rejects invalid values; out-of-contract stored bags degrade to defaults', async () => {
  const junk = await handler('filters-set', { filters: { sortOrder: 'sideways' } })
  expect(junk.ok).toBe(false)
  expect(junk.error.message).toContain('INVALID_INPUT')

  await service.filtersSet(fixture.globalHome, 'ui', { garbage: true } as never)
  const degraded = await handler('filters-get', {})
  expect(degraded.ok).toBe(true)
  expect(degraded.value.query).toBe('')
  expect(degraded.value.sortOrder).toBe('none')
})

// TICKET-0123 identity translation: a payload sessionId must name a LIVE
// Cordis agent before any home/executor resolution happens.
// The default handler has no agents registry. Supply one to exercise the live gate.
describe('sessionId identity gate', () => {
  const LIVE = 'sess-live-1'
  let gatedHandler: Handler

  beforeEach(() => {
    const agentsStub = {
      get(id: string) {
        return id === LIVE
          ? { session: { header: { cwd: fixture.root } } }
          : undefined
      },
    }
    gatedHandler = createOmtRpcHandler(service, { agents: agentsStub })
  })

  it('rejects a forged sessionId with FORBIDDEN', async () => {
    const result = await gatedHandler(
      'update',
      { id: 'TICKET-0001', status: 'in_progress', sessionId: 'sess-forged' },
    )
    expect(result.ok).toBe(false)
    expect(result.error.message).toContain('FORBIDDEN')
  })

  it('accepts a live sessionId and still resolves the workspace home', async () => {
    const result = await gatedHandler(
      'get',
      { id: 'TICKET-0001', sessionId: LIVE },
    )
    expect(result.ok).toBe(true)
    expect(result.value.node.id).toBe('TICKET-0001')
  })

  it('keeps the global-home fallback for absent sessionIds', async () => {
    const result = await gatedHandler('tree', {})
    expect(result.ok).toBe(true)
    expect(result.value).toHaveLength(1)
  })
})
