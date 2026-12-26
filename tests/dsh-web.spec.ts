import { Context } from '@deepseek-ai/cordis'
import { HostConnectionService, serverResponseSchema } from '@deepseek-ai/dsh-client-connection'
import { expect, it, vi } from 'vitest'
import { omtWebRpc } from '../src/client/web-rpc.ts'
import { registerOmtRpc } from '../src/host/rpc.ts'
import { registerOmtEvents } from '../src/host/events.ts'
import { ChangeHub } from '../src/host/service.ts'
import type { OmtTreeNode } from '../src/host/types.ts'

type Send = (request: Request, peer?: HostConnectionService['browserPeer']) => Promise<Response>

const rootEpic: OmtTreeNode = {
  id: 'EPIC-0001', type: 'epic', title: 'Web', status: 'open', archived: false, priority: 0,
  path: 'tickets/EPIC-0001-web/epic.md', created_at: '2026-01-01', updated_at: '2026-01-01', children: [],
}

async function withWebProfile(run: (send: Send, tree: ReturnType<typeof vi.fn>, stop: () => Promise<void>) => Promise<void>) {
  const root = new Context()
  try {
    await root.plugin(ctx => {
      ctx.provide('webServer', { register: () => () => {} } as never)
      ctx.provide('agents', { get: () => undefined } as never)
    })
    // The profile provides webServer. The Connection plugin itself does not
    // inject it. A mock of rpc.handle would hide this Cordis receiver boundary.
    let connection!: HostConnectionService
    await root.plugin(ctx => { connection = new HostConnectionService(ctx, [], {} as never) })
    const tree = vi.fn().mockResolvedValue([rootEpic])
    const service = { homeFor: async () => ({ homeId: 'home' }), tree }
    const plugin = await root.plugin(Object.assign((ctx: Context) => {
      registerOmtRpc(ctx, service as never)
      registerOmtEvents(ctx, new ChangeHub())
    }, { inject: ['connection', 'webServer', 'agents'] }))
    const web = connection.createSharedFetchHandler('/api')
    const send: Send = (request, peer = connection.browserPeer) => web.fetch(request, peer)
    await run(send, tree, async () => { await plugin.dispose() })
  } finally {
    await root.fiber.dispose()
  }
}

const base = 'http://dsh.internal'
const events = () => new Request(base + '/api/omt/events')
const body = { type: 'client-request', rpcId: 'request-1', method: 'omt', payload: { endpoint: 'tree', payload: {} } }
function post(data: unknown = body, contentType = 'application/json') {
  return new Request(base + '/api/omt', {
    method: 'POST',
    headers: { 'content-type': contentType },
    body: typeof data === 'string' ? data : JSON.stringify(data),
  })
}

it('routes the browser RPC and event stream through the injected DSH connection and disposes both', async () => {
  await withWebProfile(async (send, tree, stop) => {
    const abort = new AbortController()
    const client = omtWebRpc({
      async call(channel, method, payload, signal) {
        expect([channel, method, signal]).toEqual(['/api', 'omt', abort.signal])
        const res = await send(post({ ...body, method, payload }, 'application/json; charset=utf-8'))
        const reply = serverResponseSchema.parse(await res.json())
        expect(reply.rpcId).toBe(body.rpcId)
        return reply.result
      },
    })
    expect(await client.call('/omt', 'tree', {}, abort.signal)).toEqual({
      ok: true, value: [{ ...rootEpic, homeId: 'home' }],
    })
    expect(tree).toHaveBeenCalledTimes(1)
    const stream = await send(events())
    expect(stream.headers.get('content-type')).toContain('text/event-stream')
    const reader = stream.body!.getReader()
    expect((await reader.read()).done).toBe(false)
    await stop()
    expect((await reader.read()).done).toBe(true)
    expect((await send(post())).status).toBe(404)
    expect((await send(events())).status).toBe(404)
  })
})

it('does not mount Web RPC without live session lookup', () => {
  const register = vi.fn()
  expect(() => registerOmtRpc({ connection: { fetch: { register } } } as never, {} as never)).toThrow('agent registry')
  expect(register).not.toHaveBeenCalled()
})

it('rejects non-owner peers and invalid requests before invoking the service', async () => {
  await withWebProfile(async (send, tree) => {
    const other = { principal: { kind: 'agent' } } as never
    for (const request of [post(), events()]) expect((await send(request, other)).status).toBe(403)
    expect((await send(post(body, 'text/plain'))).status).toBe(415)
    for (const data of ['{', { ...body, type: 'server-response' }, { ...body, rpcId: null },
      { ...body, method: 'other' }, { ...body, payload: { endpoint: 3 } }]) {
      expect((await send(post(data))).status).toBe(400)
    }
    const forged = await send(post({ ...body, payload: { endpoint: 'tree', payload: { sessionId: 'missing' } } }))
    expect((await forged.json()).result.ok).toBe(false)
    expect(tree).not.toHaveBeenCalled()
  })
})

it('does not expose unexpected service errors to the browser', async () => {
  await withWebProfile(async (send, tree) => {
    tree.mockRejectedValueOnce(new Error('PRIVATE-SENTINEL'))
    const result = await (await send(post())).text()
    expect(result).not.toContain('PRIVATE-SENTINEL')
    expect(serverResponseSchema.parse(JSON.parse(result)).result.ok).toBe(false)
  })
})
