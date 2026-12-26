import { spawn, type ChildProcess } from 'process'

export type Call = <T>(method: string, params?: object) => Promise<T>
export class BridgeTransportError extends Error {}

// One long-lived desktop enrollment. A dead bridge rejects outstanding calls,
// including writes with an unknown outcome. Only explicit reconnect starts another.
export function createBridge() {
  type Pending = { resolve: (value: unknown) => void; reject: (error: Error) => void }
  const pending = new Map<number, Pending>()
  let child: ChildProcess | undefined
  let sequence = 0
  let buffer = ''

  function disconnect() {
    const old = child
    child = undefined
    buffer = ''
    for (const request of pending.values()) {
      request.reject(new BridgeTransportError('桌面连接中断，写入结果未知。请重新连接后检查。'))
    }
    pending.clear()
    try {
      old?.end()
    } catch {
      /* exited */
    }
  }

  function connect() {
    const next = spawn('omt-nsh-bridge', [], { stdin: 'pipe' })
    child = next
    next.on('exit', () => {
      if (child === next) disconnect()
    })
    next.on('stdout', (chunk) => {
      if (child !== next) return
      buffer += chunk
      for (let end; (end = buffer.indexOf('\n')) >= 0;) {
        const line = buffer.slice(0, end)
        buffer = buffer.slice(end + 1)
        try {
          const { id, result, error } = JSON.parse(line)
          const request = pending.get(id)
          if (!request) throw new Error()
          pending.delete(id)
          if (error) request.reject(new Error(error))
          else request.resolve(result)
        } catch {
          disconnect()
          return
        }
      }
    })
  }

  const call: Call = <T>(method: string, params: object = {}) =>
    new Promise<T>((resolve, reject) => {
      if (!child && method === 'session/open') connect()
      if (!child) throw new BridgeTransportError('请重新连接桌面服务')
      const id = ++sequence
      pending.set(id, { resolve: (value) => resolve(value as T), reject })
      try {
        child.write(JSON.stringify({ id, method, params }) + '\n')
      } catch {
        pending.delete(id)
        reject(new BridgeTransportError('请求未送达，请检查连接和输入长度。'))
      }
    })
  return { call, disconnect }
}
