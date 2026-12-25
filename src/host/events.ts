import type { Context } from '@deepseek-ai/cordis'
import type {} from '@deepseek-ai/dsh-client-connection'
import type { ChangeHub } from './service.ts'

/** Keep change notifications under the same DSH owner check as ticket RPC. */
export function registerOmtEvents(ctx: Context, hub: ChangeHub): void {
  const streams = new Set<() => void>()
  ctx.effect(() => () => {
    for (const close of streams) close()
  })
  ctx.connection.fetch.register({
    path: '/api/omt/events',
    methods: ['GET'],
    requestBody: 'buffered',
    async fetch({ signal }) {
      const encoder = new TextEncoder()
      let unsubscribe: (() => void) | undefined
      const body = new ReadableStream<Uint8Array>({
        start(controller) {
          if (signal.aborted) return controller.close()
          const close = () => {
            if (!unsubscribe) return
            unsubscribe()
            controller.close()
          }
          const off = hub.subscribe(event => {
            // A disconnected or stalled viewer must not build an unbounded queue.
            if ((controller.desiredSize ?? 0) <= 0) return close()
            controller.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`))
          })
          unsubscribe = () => {
            unsubscribe = undefined
            off()
            signal.removeEventListener('abort', close)
            streams.delete(close)
          }
          streams.add(close)
          signal.addEventListener('abort', close, { once: true })
          controller.enqueue(encoder.encode(': omt events\n\n'))
        },
        cancel() {
          unsubscribe?.()
        },
      }, { highWaterMark: 64 })
      return new Response(body, { headers: {
        'content-type': 'text/event-stream; charset=utf-8',
        'cache-control': 'no-cache',
      } })
    },
  })
}
