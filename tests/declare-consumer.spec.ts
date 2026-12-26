/**
 * U6 (R8/KD2-KTD3): DSH consumer wiring for home/declare — a workspace home
 * that exists on disk but is unknown to the daemon is auto-declared on
 * first resolution (declare → forceReconnect → registry hit), with the F4
 * feature-gate fallback for pre-U5 daemons and the defensive
 * requiresRehandshake re-handshake layer for stale home grants.
 */
import { mkdirSync, mkdtempSync, renameSync, symlinkSync } from 'node:fs'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { OmtProtocolError } from '../packages/client-ts/src/transport.ts'
import type { OmtClient } from '../packages/client-ts/src/client.ts'
import { OmtService } from '../src/host/service.ts'
import { createRuntimeFixture, type RuntimeFixture } from './mocks/runtime-fixture.ts'

/* eslint-disable @typescript-eslint/no-explicit-any */

let fixture: RuntimeFixture

afterEach(async () => {
  await fixture?.stop()
})

/** Reach the service's private OmtClient (white-box stubbing seams). */
function clientOf(service: OmtService): OmtClient {
  return (service as any).client as OmtClient
}

describe('U6 declare consumer wiring', () => {
  beforeEach(async () => {
    // Daemon knows ONLY the global home — the workspace home is created
    // AFTER boot, so it is genuinely unregistered.
    fixture = await createRuntimeFixture({ label: 'u6' })
  })

  it('auto-declares an unknown workspace home on first resolution, then CRUD works', async () => {
    const wsRoot = mkdtempSync(join(tmpdir(), 'omt-u6-ws-'))
    mkdirSync(join(wsRoot, '.omt'), { recursive: true })

    const declareSpy = vi.spyOn(clientOf(fixture.service), 'declareHome')
    const home = await fixture.service.homeFor(wsRoot)
    expect(declareSpy).toHaveBeenCalledTimes(1)
    expect(home.kind).toBe('workspace')
    expect(home.path).toBe(join(wsRoot, '.omt'))

    // The declared home is fully usable (registry insertion preceded the
    // response; the re-handshake folded it into the scoped grant).
    const epic = await fixture.service.createNode(home, { type: 'epic', title: '自动声明的工作区' })
    expect(epic.id).toMatch(/^EPIC-/)
    const listed = await fixture.service.listNodes(home, {})
    expect(listed.some(n => n.id === epic.id)).toBe(true)
  })

  it('coalesces the initial panel, filter and search requests for a newly discovered home', async () => {
    const cwd = join(fixture.root, 'first-session')
    mkdirSync(join(cwd, '.omt'), { recursive: true })
    const declare = vi.spyOn(clientOf(fixture.service), 'declareHome')
    const refs = await Promise.all(Array.from({ length: 5 }, () => fixture.service.homeFor(cwd)))
    expect(new Set(refs.map(ref => ref.homeId)).size).toBe(1)
    expect(refs[0]?.kind).toBe('workspace')
    expect(declare).toHaveBeenCalledTimes(1)
  })

  it('resolves a same-number node in a newly registered project before the tree has loaded', async () => {
    const cwd = join(fixture.root, 'another-client')
    mkdirSync(join(cwd, '.omt'), { recursive: true })
    const other = new OmtService({ runtimeDir: fixture.runtimeDir, name: 'omit-tree', noSpawn: true })
    try {
      const global = await fixture.service.createNode(fixture.globalHome, { type: 'epic', title: 'Global' })
      const project = await other.homeFor(cwd)
      const local = await other.createNode(project, { type: 'epic', title: 'Local' })
      expect(local.id).toBe(global.id)
      expect(fixture.service.workspaceHome(cwd)).toBeUndefined()
      const resolved = await fixture.service.resolveNodeHome(local.id, cwd)
      expect(resolved.home.homeId).toBe(project.homeId)
      expect(resolved.node?.title).toBe('Local')
    } finally {
      await other.close()
    }
  })

  it('second resolution of the same cwd is a registry hit — no repeated declare', async () => {
    const wsRoot = mkdtempSync(join(tmpdir(), 'omt-u6-ws2-'))
    mkdirSync(join(wsRoot, '.omt'), { recursive: true })

    const declareSpy = vi.spyOn(clientOf(fixture.service), 'declareHome')
    const first = await fixture.service.homeFor(wsRoot)
    const second = await fixture.service.homeFor(wsRoot)
    expect(second.homeId).toBe(first.homeId)
    expect(declareSpy).toHaveBeenCalledTimes(1) // idempotent reentry
  })

  it('resolves an already opened project through a symlink and rechecks it after retargeting', async () => {
    const { root, service } = fixture
    const project = join(root, 'project')
    const alias = join(root, 'alias')
    mkdirSync(join(project, '.omt'), { recursive: true })
    symlinkSync(project, alias, 'junction')
    const home = await service.homeFor(project)
    const epic = await service.createNode(home, { type: 'epic', title: 'Project' })
    const declare = vi.spyOn(clientOf(service), 'declareHome')
    expect((await service.resolveNodeHome(epic.id, alias)).home).toEqual(home)
    expect(await service.homeForScope(alias, 'workspace')).toEqual(home)
    expect(declare).toHaveBeenCalledTimes(1)

    renameSync(alias, join(root, 'old-alias'))
    mkdirSync(join(alias, '.omt'), { recursive: true })
    expect((await service.homeFor(alias)).homeId).not.toBe(home.homeId)
  })

  it('rejects a declared home ID that belongs to another directory', async () => {
    const { root, service, globalHome } = fixture
    const cwd = join(root, 'project')
    mkdirSync(join(cwd, '.omt'), { recursive: true })
    vi.spyOn(clientOf(service), 'declareHome').mockResolvedValueOnce({
      homeId: globalHome.homeId,
      requiresRehandshake: false,
    })
    await expect(service.homeFor(cwd)).rejects.toMatchObject({
      code: 'INVALID_INPUT',
      details: { rule: 'home-path-mismatch' },
    })
    expect((await service.homeFor(cwd)).kind).toBe('workspace')
  })

  it('rejects explicit workspace access when the session .omt is the global home', async () => {
    const { root, service, globalHome } = fixture
    symlinkSync(globalHome.path, join(root, '.omt'), 'junction')
    for (const intent of ['create', 'existing'] as const) {
      await expect(service.homeForScope(root, 'workspace', intent)).rejects.toMatchObject({
        code: 'INVALID_INPUT',
        details: { rule: 'workspace-is-global' },
      })
    }
    expect((await service.homeFor(root)).homeId).toBe(globalHome.homeId)
    expect((await service.homeForScope(root, 'global')).homeId).toBe(globalHome.homeId)
  })

  it('rejects a known workspace path when its ID is the fallback global home', async () => {
    const { root, service } = fixture
    const home = await service.homeForScope(root, 'workspace', 'create')
    // Older handshakes can omit the global kind, so the first home becomes
    // the fallback global home even though it is labelled as a workspace.
    expect(home.kind).toBe('workspace')
    vi.spyOn(service, 'globalHome').mockReturnValue(home)
    await expect(service.homeForScope(root, 'workspace', 'create')).rejects.toMatchObject({
      code: 'INVALID_INPUT',
      details: { rule: 'workspace-is-global' },
    })
  })

  it('falls back to the legacy hard error when the daemon lacks features.homeDeclare (F4)', async () => {
    const client = clientOf(fixture.service)
    const featuresSpy = vi.spyOn(client, 'features', 'get').mockReturnValue({})
    const declareSpy = vi.spyOn(client, 'declareHome')

    const wsRoot = mkdtempSync(join(tmpdir(), 'omt-u6-ws3-'))
    mkdirSync(join(wsRoot, '.omt'), { recursive: true })

    await expect(fixture.service.homeFor(wsRoot)).rejects.toMatchObject({
      code: 'INVALID_INPUT',
      details: { rule: 'home-not-opened' },
    })
    // Updated copy: blames the daemon version, never mentions --home.
    await expect(fixture.service.homeFor(wsRoot)).rejects.toThrow(/home\/declare/)
    await expect(fixture.service.homeFor(wsRoot)).rejects.not.toThrow(/--home/)
    expect(declareSpy).not.toHaveBeenCalled()
    featuresSpy.mockRestore()
  })

  it('a declare that still fails the original resolution throws — no retry loop', async () => {
    const client = clientOf(fixture.service)
    // Stub declareHome to "succeed" but leave the registry untouched:
    // resolution must NOT loop declaring forever.
    const declareSpy = vi.spyOn(client, 'declareHome').mockResolvedValue({
      homeId: 'HOME-FAKE',
      requiresRehandshake: false,
    } as any)

    const wsRoot = mkdtempSync(join(tmpdir(), 'omt-u6-ws4-'))
    mkdirSync(join(wsRoot, '.omt'), { recursive: true })

    await expect(fixture.service.homeFor(wsRoot)).rejects.toMatchObject({
      details: { rule: 'home-not-opened' },
    })
    expect(declareSpy).toHaveBeenCalledTimes(1) // exactly one attempt
    declareSpy.mockRestore()
  })

  it('a home-scope denial carrying requiresRehandshake triggers one re-handshake + retry', async () => {
    const client = clientOf(fixture.service)
    // The defensive layer is opt-in (default off: OmtService owns the
    // curated TICKET-0132 heal); enable it as a thin client would.
    ;(client as any).options.rehandshakeOnHomeScopeHint = true
    const transport = (client as any).transport
    const originalCall = transport.call.bind(transport)
    let poisoned = true
    transport.call = async (method: string, params: unknown, hooks?: unknown) => {
      if (poisoned && method === 'node/list') {
        poisoned = false
        throw new OmtProtocolError({
          code: 'FORBIDDEN',
          message: 'home not in credential scope',
          details: { rule: 'home-not-scoped', requiresRehandshake: true },
        } as any)
      }
      return originalCall(method, params, hooks)
    }

    const reconnectSpy = vi.spyOn(client, 'forceReconnect')
    const home = fixture.globalHome
    const nodes = await fixture.service.listNodes(home, {})
    expect(Array.isArray(nodes)).toBe(true) // retry succeeded
    expect(reconnectSpy).toHaveBeenCalledTimes(1)
    reconnectSpy.mockRestore()
    transport.call = originalCall
  })

  it('an op-family FORBIDDEN (no hint) propagates untouched — KTD3 split', async () => {
    const client = clientOf(fixture.service)
    ;(client as any).options.rehandshakeOnHomeScopeHint = true
    const transport = (client as any).transport
    const originalCall = transport.call.bind(transport)
    transport.call = async (method: string, params: unknown, hooks?: unknown) => {
      if (method === 'node/list') {
        throw new OmtProtocolError({
          code: 'FORBIDDEN',
          message: 'operation family not granted',
          details: { rule: 'operation-family' },
        } as any)
      }
      return originalCall(method, params, hooks)
    }

    const reconnectSpy = vi.spyOn(client, 'forceReconnect')
    await expect(fixture.service.listNodes(fixture.globalHome, {})).rejects.toThrow(/operation family/)
    expect(reconnectSpy).not.toHaveBeenCalled()
    reconnectSpy.mockRestore()
    transport.call = originalCall
  })
})
