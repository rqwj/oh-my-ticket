import { spawn } from 'node:child_process'
import { EventEmitter } from 'node:events'
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { createRuntimeFixture, spawnDaemon } from './mocks/runtime-fixture.ts'

const service = vi.hoisted(() => ({ ready: vi.fn(), close: vi.fn(), homes: vi.fn() }))
vi.mock('node:child_process', () => ({ spawn: vi.fn(), execFileSync: vi.fn() }))
vi.mock('../src/host/service.ts', () => ({ OmtService: vi.fn(() => service) }))

let root: string
let runtimeDir: string
let child: EventEmitter & { pid: number; unref: ReturnType<typeof vi.fn>; kill: ReturnType<typeof vi.fn> }

beforeEach(() => {
  vi.useFakeTimers()
  root = mkdtempSync(join(tmpdir(), 'omt-fixture-unit-'))
  runtimeDir = join(root, 'runtime')
  child = Object.assign(new EventEmitter(), {
    pid: 2_147_000_000,
    unref: vi.fn(),
    kill: vi.fn((signal: NodeJS.Signals) => {
      queueMicrotask(() => {
        child.emit('exit', null, signal)
        child.emit('close', null, signal)
      })
      return true
    }),
  })
  vi.mocked(spawn).mockReturnValue(child as unknown as ReturnType<typeof spawn>)
  service.ready.mockReset().mockResolvedValue(undefined)
  service.close.mockReset().mockResolvedValue(undefined)
  service.homes.mockReset().mockReturnValue([])
})

afterEach(() => {
  vi.useRealTimers()
  rmSync(root, { recursive: true, force: true })
})

function publishDescriptor(path = runtimeDir, pid = child.pid): void {
  writeFileSync(join(path, 'descriptor.json'), JSON.stringify({ schemaVersion: 1, endpoint: 'unused', generation: 1, pid }))
}

it('accepts daemon startup beyond two seconds within the bounded startup window', async () => {
  const started = spawnDaemon(runtimeDir, [])
  const checked = expect(started).resolves.toMatchObject({ pid: child.pid })
  void checked.catch(() => {}) // Keep delayed assertion failures handled while advancing fake time.
  await vi.advanceTimersByTimeAsync(2_500)
  publishDescriptor()
  await vi.advanceTimersByTimeAsync(20)
  await checked
})

it('does not mistake a predecessor descriptor for the newly spawned daemon', async () => {
  const first = spawnDaemon(runtimeDir, [])
  await vi.advanceTimersByTimeAsync(0)
  publishDescriptor(runtimeDir, child.pid - 1)
  let ready = false
  void first.then(() => { ready = true })
  await vi.advanceTimersByTimeAsync(20)
  const acceptedPredecessor = ready
  publishDescriptor()
  await vi.advanceTimersByTimeAsync(20)
  await first
  expect(acceptedPredecessor).toBe(false)
})

it('reports an early child exit immediately instead of waiting for the startup deadline', async () => {
  const started = spawnDaemon(runtimeDir, [])
  const checked = expect(started).rejects.toThrow(/exited.*7/)
  await vi.advanceTimersByTimeAsync(0)
  child.emit('exit', 7, null)
  child.emit('close', 7, null)
  await vi.advanceTimersByTimeAsync(20)
  await checked
})

it('kills a daemon that misses the startup deadline', async () => {
  const started = spawnDaemon(runtimeDir, [])
  const checked = expect(started).rejects.toThrow(/failed to write/)
  await vi.advanceTimersByTimeAsync(10_020)
  await checked
  expect(child.kill).toHaveBeenCalledWith('SIGKILL')
})

it('removes the fixture root when child startup errors', async () => {
  const started = createRuntimeFixture({ label: 'startup-failure-unit' })
  const checked = expect(started).rejects.toThrow(/ENOENT/)
  await vi.advanceTimersByTimeAsync(0)
  const fixtureRuntime = (vi.mocked(spawn).mock.lastCall![2] as { cwd: string }).cwd
  child.emit('error', Object.assign(new Error('spawn failed'), { code: 'ENOENT' }))
  child.emit('close', -2, null)
  await vi.advanceTimersByTimeAsync(20)
  await checked
  expect(existsSync(dirname(fixtureRuntime))).toBe(false)
})

it('closes the service, kills the child, and removes the root when connection setup fails', async () => {
  service.ready.mockRejectedValue(new Error('handshake failed'))
  const started = createRuntimeFixture({ label: 'connect-failure-unit' })
  const checked = expect(started).rejects.toThrow('handshake failed')
  await vi.advanceTimersByTimeAsync(0)
  const fixtureRuntime = (vi.mocked(spawn).mock.lastCall![2] as { cwd: string }).cwd
  publishDescriptor(fixtureRuntime)
  await vi.advanceTimersByTimeAsync(20)
  await checked
  expect(service.close).toHaveBeenCalledOnce()
  expect(child.kill).toHaveBeenCalledWith('SIGKILL')
  expect(existsSync(dirname(fixtureRuntime))).toBe(false)
})
