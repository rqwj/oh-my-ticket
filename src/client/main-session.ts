interface SessionsSnapshot {
  readonly byId?: Record<string, { readonly id: string; readonly retainedBy?: { readonly mainView?: number } }>
  readonly current?: string
}

/** Web 0.2 and 0.3 retain the staged session under mainView. Older profiles expose current. */
export function mainSession(snapshot: SessionsSnapshot): string | undefined {
  const staged = Object.values(snapshot.byId ?? {}).find(session => (session.retainedBy?.mainView ?? 0) > 0)
  return staged?.id ?? snapshot.current
}
