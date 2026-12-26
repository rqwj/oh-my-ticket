import { createServer, type Socket } from 'node:net'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { OmtClient, type ClientOptions } from '../packages/client-ts/src/client.ts'
import { Transport } from '../packages/client-ts/src/transport.ts'

type Request = { id: number; method: string; params: Record<string, any> }
type Reply = (result: unknown) => void
type Reject = (code?: string, reason?: string, extra?: object) => void
const cleanups: Array<() => Promise<void>> = []
afterEach(async () => {
  vi.useRealTimers()
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup()
  vi.restoreAllMocks()
})

// Real Transport and Unix socket; only daemon discovery is replaced. The
// server deterministically expires tokens rather than sleeping for 12 hours.
async function fixture(options: ClientOptions = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'omt-renew-'))
  const endpoint = join(dir, 's')
  const sockets = new Set<Socket>()
  const handshakes: Request[] = []
  const calls: Request[] = []
  let connections = 0
  let accept: (request: Request, reply: Reply, reject: Reject, socket: Socket) => void = (_r, reply) => reply('ok')
  let enroll: ((request: Request, reply: Reply, reject: Reject) => void) | undefined
  const outcome = (token: string) => ({ protocolVersion: '1.0', homes: [], daemon: { name: 'test', version: '1' }, credential: { token, principalId: 'test', actorNamespace: 'actor/session', homes: ['h'], operations: ['node/*'], expiresAt: 'later' } })
  const server = createServer(socket => {
    connections++
    sockets.add(socket)
    socket.on('close', () => sockets.delete(socket))
    // Lifecycle tests intentionally send a late answer after client close.
    socket.on('error', error => {
      if ((error as NodeJS.ErrnoException).code !== 'EPIPE') throw error
    })
    let buffer = ''
    socket.setEncoding('utf8')
    socket.on('data', chunk => {
      buffer += chunk
      while (buffer.includes('\n')) {
        const end = buffer.indexOf('\n')
        const request: Request = JSON.parse(buffer.slice(0, end))
        buffer = buffer.slice(end + 1)
        const reply: Reply = result => socket.write(JSON.stringify({ jsonrpc: '2.0', id: request.id, result }) + '\n')
        const reject: Reject = (code = 'UNAUTHORIZED', reason = 'unknown-credential', extra = {}) => socket.write(JSON.stringify({ jsonrpc: '2.0', id: request.id, error: { code: -32000, message: code, data: { code, details: { reason, ...extra } } } }) + '\n')
        if (request.method === 'handshake/request') {
          handshakes.push(request)
          if (enroll) enroll(request, reply, reject)
          else reply(outcome(`token-${handshakes.length}`))
        } else {
          calls.push(request)
          accept(request, reply, reject, socket)
        }
      }
    })
  })
  await new Promise<void>(resolve => server.listen(endpoint, resolve))
  const descriptor = { schemaVersion: 1, endpoint, generation: 1, pid: process.pid, bootToken: 'test', startedAt: '' }
  vi.spyOn(OmtClient, 'discoverOrSpawn').mockResolvedValue(descriptor)
  const client = new OmtClient({ noSpawn: true, requestTimeoutMs: 1000, reconnect: { enabled: false }, ...options })
  cleanups.push(async () => {
    client.close()
    for (const socket of sockets) socket.destroy()
    await new Promise<void>(resolve => server.close(() => resolve()))
    rmSync(dir, { recursive: true, force: true })
  })
  await client.connect('dsh', { actorNamespace: 'actor', homes: ['h'], operations: ['node/*'] }, 'test-client', 'session')
  return { client, calls, handshakes, outcome, descriptor, get connections() { return connections }, set accept(value: typeof accept) { accept = value }, set enroll(value: typeof enroll) { enroll = value } }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>(r => { resolve = r })
  return { promise, resolve }
}

describe('credential renewal', () => {
  it.each(['unknown-credential', 'expired-credential'])('renews %s on the same socket with original enrollment and a fresh token', async reason => {
    const fx = await fixture()
    fx.accept = (request, reply, reject) => request.params.credential.token === 'token-1' ? reject('UNAUTHORIZED', reason) : reply(request.params.value)
    const issued: number[] = []
    await expect(fx.client.call('node/create', { value: 42 }, { onIssued: id => issued.push(id) })).resolves.toBe(42)
    expect(fx.handshakes).toHaveLength(2)
    expect(fx.handshakes[1].params).toEqual(fx.handshakes[0].params)
    expect(fx.calls.map(r => r.params.credential.token)).toEqual(['token-1', 'token-2'])
    expect(issued).toHaveLength(2)
    expect(fx.connections).toBe(1)
  })

  it('coalesces concurrent and late failures without interrupting another pending write', async () => {
    const fx = await fixture()
    const held = deferred<Reply>()
    const late = deferred<Reject>()
    fx.accept = (r, reply, reject) => {
      if (r.method === 'write/pending') held.resolve(reply)
      else if (r.method === 'late' && r.params.credential.token === 'token-1') late.resolve(reject)
      else if (r.params.credential.token === 'token-1') reject()
      else reply('ok')
    }
    const pending = fx.client.call('write/pending')
    const finish = await held.promise
    const delayed = fx.client.call('late')
    const rejectLate = await late.promise
    await expect(Promise.all([fx.client.call('a'), fx.client.call('b')])).resolves.toEqual(['ok', 'ok'])
    rejectLate()
    await expect(delayed).resolves.toBe('ok')
    finish('written-once')
    await expect(pending).resolves.toBe('written-once')
    expect(fx.handshakes).toHaveLength(2)
    expect(fx.connections).toBe(1)
    expect(fx.calls.filter(r => r.method === 'write/pending')).toHaveLength(1)
  })

  it.each([
    ['FORBIDDEN', 'unknown-credential'], ['UNAUTHORIZED', 'missing-credential'],
    ['UNAUTHORIZED', 'other'], ['UNKNOWN', 'unknown-credential'],
  ])('does not renew %s / %s', async (code, reason) => {
    const fx = await fixture()
    fx.accept = (_r, _reply, reject) => reject(code, reason)
    await expect(fx.client.call('node/create')).rejects.toMatchObject({ problemCode: code })
    expect(fx.handshakes).toHaveLength(1)
    expect(fx.calls).toHaveLength(1)
  })

  it('stops after one retry', async () => {
    const fx = await fixture()
    fx.accept = (_r, _reply, reject) => reject()
    await expect(fx.client.call('node/create')).rejects.toMatchObject({ problemCode: 'UNAUTHORIZED' })
    expect(fx.handshakes).toHaveLength(2)
    expect(fx.calls).toHaveLength(2)
  })

  it('does not cache a failed renewal promise', async () => {
    const fx = await fixture()
    fx.accept = (r, reply, reject) => r.params.credential.token === 'token-1' ? reject() : reply('ok')
    fx.enroll = (_r, _reply, reject) => reject('FORBIDDEN', 'enrollment-denied')
    await expect(fx.client.call('node/create')).rejects.toMatchObject({ problemCode: 'FORBIDDEN' })
    fx.enroll = undefined
    await expect(fx.client.call('node/create')).resolves.toBe('ok')
    expect(fx.handshakes).toHaveLength(3)
  })

  it('does not replay an uncertain network failure', async () => {
    const fx = await fixture()
    fx.accept = (_r, _reply, _reject, socket) => socket.destroy()
    await expect(fx.client.call('node/create')).rejects.toThrow('connection closed')
    expect(fx.calls).toHaveLength(1)
    expect(fx.handshakes).toHaveLength(1)
  })

  it('close while renewal is pending cannot revive the client', async () => {
    const fx = await fixture()
    const renewal = deferred<Reply>()
    fx.accept = (_r, _reply, reject) => reject()
    fx.enroll = (_r, reply) => renewal.resolve(reply)
    const result = fx.client.call('node/create').catch(error => error)
    const reply = await renewal.promise
    fx.client.close()
    reply(fx.outcome('stale'))
    expect(await result).toBeInstanceOf(Error)
    expect(fx.client.credential).toBeNull()
    expect(fx.client.connected).toBe(false)
    expect(fx.calls).toHaveLength(1)
  })

  it.each(['complete', 'pending'])('resumes surviving listeners when an explicit connect is %s at the end of backoff', async phase => {
    const onReconnected = vi.fn()
    const fx = await fixture({ reconnect: { initialDelayMs: 100 }, onReconnected })
    const received: number[] = []
    fx.accept = (r, reply, _reject, socket) => {
      if (r.method === 'disconnect') return socket.destroy()
      if (r.method !== 'events/resume') return reply('ok')
      const cursor = r.params.cursor + 1
      reply({ cursor, events: [{ homeId: 'A', cursor }] })
    }
    const off = fx.client.events('A', e => received.push(e.cursor))
    await fx.client.call('node/list')
    expect(received).toEqual([1])
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    await expect(fx.client.call('disconnect')).rejects.toThrow('connection closed')

    // The service's readiness probe can reconnect before the retry timer fires.
    const held = deferred<Reply>()
    if (phase === 'pending') fx.enroll = (_r, reply) => held.resolve(reply)
    const ready = fx.client.connect('dsh')
    const reply = phase === 'pending' ? await held.promise : undefined
    if (!reply) await ready
    await vi.advanceTimersByTimeAsync(100)
    reply?.(fx.outcome('token-2'))
    await ready
    await vi.advanceTimersByTimeAsync(0)
    await fx.client.call('node/list')
    expect(OmtClient.discoverOrSpawn).toHaveBeenCalledTimes(2)
    expect(onReconnected).toHaveBeenCalledTimes(1)
    expect(fx.connections).toBe(2)
    expect(received).toEqual([1, 2])
    off()
  })

  it.each(['backoff', 'discovery', 'handshake'])('close during reconnect %s stops the old connection', async phase => {
    const onReconnected = vi.fn()
    const fx = await fixture({ reconnect: { initialDelayMs: 100 }, onReconnected })
    const connect = vi.spyOn(Transport, 'connect')
    const discovery = deferred<typeof fx.descriptor>()
    const handshake = deferred<Reply>()
    if (phase === 'discovery') vi.mocked(OmtClient.discoverOrSpawn).mockReturnValueOnce(discovery.promise)
    if (phase === 'handshake') fx.enroll = (_r, reply) => handshake.resolve(reply)

    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    fx.accept = (_r, _reply, _reject, socket) => socket.destroy()
    await expect(fx.client.call('node/list')).rejects.toThrow('connection closed')
    if (phase !== 'backoff') await vi.advanceTimersByTimeAsync(100)
    const reply = phase === 'handshake' ? await handshake.promise : undefined
    expect(OmtClient.discoverOrSpawn).toHaveBeenCalledTimes(phase === 'backoff' ? 1 : 2)
    fx.client.close()
    discovery.resolve(fx.descriptor)
    reply?.(fx.outcome('stale'))
    await vi.advanceTimersByTimeAsync(500)

    expect(connect).toHaveBeenCalledTimes(phase === 'handshake' ? 1 : 0)
    expect(onReconnected).not.toHaveBeenCalled()
    expect(fx.client.connected).toBe(false)
    expect(fx.client.credential).toBeNull()
  })

  it('retires a late reconnect socket without clearing a deliberately reopened client', async () => {
    const onReconnected = vi.fn()
    const fx = await fixture({ reconnect: { initialDelayMs: 1 }, onReconnected })
    const connected = deferred<Transport>()
    const release = deferred<Transport>()
    const connect = Transport.connect
    vi.spyOn(Transport, 'connect').mockImplementationOnce(async (...args) => {
      connected.resolve(await connect(...args))
      return release.promise
    })
    fx.accept = (_r, _reply, _reject, socket) => socket.destroy()
    await expect(fx.client.call('node/list')).rejects.toThrow('connection closed')
    const stale = await connected.promise
    fx.client.close()
    const fresh = await fx.client.connect('dsh')
    fx.accept = (_r, reply) => reply('ok')
    release.resolve(stale)
    await fx.client.call('node/list')
    expect(stale.isConnected).toBe(false)
    expect(fx.client.credential).toEqual(fresh.credential)
    expect(fx.handshakes).toHaveLength(2)
    expect(onReconnected).not.toHaveBeenCalled()
  })

  it('home-scope recovery stays opt-in and retries with the reconnected token', async () => {
    const fx = await fixture({ rehandshakeOnHomeScopeHint: true, reconnect: { initialDelayMs: 1, maxDelayMs: 1 } })
    fx.accept = (r, reply, reject) => r.params.credential.token === 'token-1' ? reject('FORBIDDEN', 'home-not-scoped', { requiresRehandshake: true }) : reply('ok')
    await expect(fx.client.call('node/create')).resolves.toBe('ok')
    expect(fx.calls.map(r => r.params.credential.token)).toEqual(['token-1', 'token-2'])
    expect(fx.connections).toBe(2)
  })

  it('keeps each home and listener live across reconnect and out-of-order disposal', async () => {
    const fx = await fixture({ reconnect: { initialDelayMs: 1, maxDelayMs: 1 } })
    let cursor = 0
    fx.accept = (r, reply, _reject, socket) => {
      if (r.method === 'events/resume') return reply({ cursor: r.params.cursor, events: [] })
      // Send before the reply so awaiting the call is a deterministic barrier.
      cursor++
      for (const homeId of ['A', 'B', 'unknown']) {
        socket.write(JSON.stringify({ jsonrpc: '2.0', method: 'omt/event', params: { homeId, cursor } }) + '\n')
      }
      reply('ok')
    }
    const first: number[] = []
    const second: number[] = []
    const other: number[] = []
    const off = fx.client.events('A', e => first.push(e.cursor))
    const offB = fx.client.events('B', e => other.push(e.cursor))
    const offSecond = fx.client.events('A', e => second.push(e.cursor))
    await fx.client.call('node/list')
    expect([first, second, other]).toEqual([[1], [1], [1]])
    off()
    off()
    await fx.client.forceReconnect()
    await fx.client.call('node/list')
    offSecond()
    await fx.client.call('node/list')
    offB()
    await fx.client.call('node/list')
    expect([first, second, other]).toEqual([[1], [1, 2], [1, 2, 3]])
  })

  it('orders replay before a later live frame for each same-home listener', async () => {
    const fx = await fixture()
    const held = deferred<Reply>()
    const all: number[] = []
    const tail: number[] = []
    let page = false
    fx.accept = (r, reply, _reject, socket) => {
      if (r.method === 'events/resume') {
        if (r.params.cursor === 0 && !page) {
          page = true
          held.resolve(reply)
          return
        }
        return reply({ cursor: r.params.cursor, events: [] })
      }
      if (r.method === 'node/list') {
        for (const cursor of [3, 3]) {
          socket.write(JSON.stringify({ jsonrpc: '2.0', method: 'omt/event', params: { homeId: 'A', cursor } }) + '\n')
        }
      }
      reply('ok')
    }
    const off = fx.client.events('A', e => all.push(e.cursor))
    const offTail = fx.client.events('A', e => tail.push(e.cursor), { since: 2 })
    const reply = await held.promise
    await fx.client.call('node/list')
    reply({ cursor: 2, events: [1, 2].map(cursor => ({ homeId: 'A', cursor })) })
    await fx.client.call('node/get')
    expect(all).toEqual([1, 2, 3])
    expect(tail).toEqual([3])
    off()
    offTail()
  })

  it('finishes all replay pages before draining live cursors once in order', async () => {
    const fx = await fixture()
    const received: number[] = []
    const cursors: number[] = []
    const events = Array.from({ length: 504 }, (_, i) => ({ homeId: 'A', cursor: i + 1 }))
    fx.accept = (r, reply, _reject, socket) => {
      if (r.method !== 'events/resume') return reply('ok')
      const { cursor } = r.params
      cursors.push(cursor)
      if (cursor === 0 || cursor === 500) {
        for (const n of cursor === 0 ? [504, 500] : [502, 503, 504]) {
          socket.write(JSON.stringify({ jsonrpc: '2.0', method: 'omt/event', params: events[n - 1] }) + '\n')
        }
      }
      const page = events.slice(cursor, Math.min(cursor + 500, 502))
      reply({ cursor: page.at(-1)?.cursor ?? cursor, events: page })
    }
    const off = fx.client.events('A', e => received.push(e.cursor))
    // Each barrier follows one page request on the same socket.
    await fx.client.call('node/list')
    await fx.client.call('node/get')
    expect(cursors.slice(0, 2)).toEqual([0, 500])
    expect(received).toEqual(events.map(e => e.cursor))
    off()
  })

  it('reads a fresh tail from the replay cursor if live events overflow the buffer', async () => {
    const fx = await fixture()
    const received: number[] = []
    const cursors: number[] = []
    const events = Array.from({ length: 502 }, (_, i) => ({ homeId: 'A', cursor: i + 1 }))
    fx.accept = (r, reply, _reject, socket) => {
      if (r.method !== 'events/resume') return reply('ok')
      const { cursor, limit } = r.params
      cursors.push(cursor)
      if (cursor === 0) {
        socket.write(events.slice(1).map(params => JSON.stringify({ jsonrpc: '2.0', method: 'omt/event', params }) + '\n').join(''))
        return reply({ cursor: 1, events: events.slice(0, 1) })
      }
      const page = events.slice(cursor, cursor + limit)
      reply({ cursor: page.at(-1)?.cursor ?? cursor, events: page })
    }
    const off = fx.client.events('A', e => received.push(e.cursor))
    for (let i = 0; i < 3; i++) await fx.client.call('node/list')
    expect(cursors).toEqual([0, 1, 501])
    expect(received).toEqual(events.map(e => e.cursor))
    off()
  })

  it('does not deliver a page or request another after unsubscribing during replay', async () => {
    const fx = await fixture()
    const pending = deferred<Reply>()
    fx.accept = (r, reply) => {
      if (r.method === 'events/resume') pending.resolve(reply)
      else reply('ok')
    }
    const received: number[] = []
    const off = fx.client.events('A', event => received.push(event.cursor))
    const reply = await pending.promise
    off()
    reply({ cursor: 500, events: Array.from({ length: 500 }, (_, i) => ({ homeId: 'A', cursor: i + 1 })) })
    await fx.client.call('node/list')
    expect(received).toEqual([])
    expect(fx.calls.filter(r => r.method === 'events/resume')).toHaveLength(1)
  })

  it('keeps subscription notifications flowing across renewal', async () => {
    const fx = await fixture()
    const subscribed = deferred<Socket>()
    fx.accept = (r, reply, reject, socket) => {
      if (r.method === 'events/resume') {
        reply({ cursor: r.params.cursor, events: [] })
        subscribed.resolve(socket)
      } else if (r.params.credential.token === 'token-1') reject()
      else reply('ok')
    }
    const received: number[] = []
    const delivered = deferred<void>()
    const errors: Error[] = []
    const off = fx.client.events('h', event => {
      received.push(event.cursor)
      if (event.cursor === 2) delivered.resolve()
    }, { onError: error => errors.push(error) })
    const socket = await subscribed.promise
    const notify = (cursor: number) => socket.write(JSON.stringify({ jsonrpc: '2.0', method: 'omt/event', params: { homeId: 'h', cursor } }) + '\n')
    notify(1)
    await fx.client.call('node/create')
    notify(2)
    await delivered.promise
    off()
    expect(received).toEqual([1, 2])
    expect(errors).toEqual([])
    expect(fx.connections).toBe(1)
  })

  it('a real reconnect during renewal keeps the replacement credential', async () => {
    const fx = await fixture({ reconnect: { initialDelayMs: 1, maxDelayMs: 1 } })
    const renewal = deferred<Reply>()
    fx.accept = (_r, _reply, reject) => reject()
    fx.enroll = (_r, reply) => renewal.resolve(reply)
    const result = fx.client.call('node/create').catch(error => error)
    const lateReply = await renewal.promise
    fx.enroll = undefined
    await fx.client.forceReconnect()
    lateReply(fx.outcome('stale'))
    expect(await result).toBeInstanceOf(Error)
    expect(fx.client.credential?.token).toBe('token-3')
    expect(fx.calls).toHaveLength(1)
    expect(fx.connections).toBe(2)
  })

  it('does not enable home-scope recovery by default', async () => {
    const fx = await fixture()
    fx.accept = (_r, _reply, reject) => reject('FORBIDDEN', 'home-not-scoped', { requiresRehandshake: true })
    await expect(fx.client.call('node/create')).rejects.toMatchObject({ problemCode: 'FORBIDDEN' })
    expect(fx.handshakes).toHaveLength(1)
  })
})
