import type { RpcCaller } from './trigger/source.ts'

/** Carry OMT's logical channel on DSH's authenticated /api/omt route. */
export function omtWebRpc(rpc: RpcCaller): RpcCaller {
  return {
    call(channel, endpoint, payload, signal) {
      if (channel !== '/omt') throw new Error('Invalid OMT channel')
      return rpc.call('/api', 'omt', { endpoint, payload }, signal)
    },
  }
}
