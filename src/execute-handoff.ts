// The browser and host each start their own timer. A delayed browser receipt
// must expire no later than the host reservation, even with clock skew.
export const HANDOFF_WINDOW_MS = 5 * 60_000

export interface ExecutionReceipt {
  readonly id: string
  readonly sessionId: string
  readonly homeId: string
  readonly attemptId: string
  readonly revision: number
  readonly running?: { readonly sessionId: string; readonly sessionLabel: string; readonly since: string }
}
