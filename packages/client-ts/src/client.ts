/**
 * OMT client library (plan U5a): discovery or detached spawn of omt-daemon,
 * handshake/enrollment, typed RPC calls, and auto-resuming event streams.
 *
 * Discovery order (F1):
 *   1. read `<runtime-dir>/descriptor.json` and probe liveness
 *      (pid alive AND the endpoint accepts a connection),
 *   2. otherwise spawn a fresh daemon detached from the resolved binary —
 *      `resolveDaemonBinary` (U13/KTD7): explicit `daemonPath` option or
 *      `OMT_DAEMON` env, then `omt-daemon` on PATH and known install
 *      prefixes, then the installed npm platform package as fallback,
 *   3. poll for the new generation's descriptor for up to 10 s.
 *
 * The runtime directory resolves as `OMT_RUNTIME_DIR` (tests/sandboxes)
 * then `~/.omt/run`, matching crates/omt-runtime/src/paths.rs. The full
 * resolution contract (precedence, multi-surface agreement, invariants)
 * lives in docs/runtime/config.md (U2/R2 backlink).
 */
import { spawn } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'
import {
  Transport,
  OmtProtocolError,
  type ProblemShape,
} from './transport.js'
import { resolveDaemonBinary } from './daemon-resolve.js'
import type { DeclareHomeResult } from './generated/commands.js'
import type { EventEnvelope } from './generated/events.js'

export { OmtProtocolError }
export type { ProblemShape }

/** Descriptor published atomically by the daemon (schemaVersion 1). */
export interface DaemonDescriptor {
  schemaVersion: number
  endpoint: string
  generation: number
  pid: number
  bootToken: string
  startedAt: string
}

/** Credential block issued by handshake/request (additive on capabilities). */
export interface CredentialInfo {
  token: string
  principalId: string
  actorNamespace: string
  homes: string[]
  operations: string[]
  expiresAt: string
}

export interface HandshakeOutcome {
  protocolVersion: string
  daemon: { name: string; version: string }
  homes: Array<{ homeId: string; name?: string; kind?: string; path?: string }>
  credential: CredentialInfo
  [k: string]: unknown
}

export type ClientKind = 'dsh' | 'cli' | 'desktop' | 'mcp' | 'external'

/**
 * U6/KTD3 predicate: does this error carry the server's home-scope
 * rehandshake hint? Only FORBIDDEN home-not-scoped and NOT_FOUND kind:home
 * problems are stamped with `details.requiresRehandshake: true` (server
 * side, server.rs) — operation-family FORBIDDEN intentionally is not, so
 * a hint here reliably means "your credential's home grant is stale".
 */
export function isHomeScopeRehandshakeHint(error: unknown): boolean {
  if (!(error instanceof OmtProtocolError)) return false
  const details = error.details as { requiresRehandshake?: unknown } | null
  if (details?.requiresRehandshake !== true) return false
  return error.problemCode === 'FORBIDDEN' || error.problemCode === 'NOT_FOUND'
}

export interface RequestedScopes {
  actorNamespace?: string
  homes?: string[]
  operations?: string[]
}

export interface ClientOptions {
  /** Explicit runtime dir; default `OMT_RUNTIME_DIR` then `~/.omt/run`. */
  runtimeDir?: string
  /** Daemon binary for spawning. Default: resolveDaemonBinary precedence
   *  (U13/KTD7): this option / OMT_DAEMON env, then PATH + known prefixes,
   *  then the installed npm platform package. */
  daemonPath?: string
  /** Extra args passed to a spawned daemon (e.g. ['--home', path]). */
  daemonArgs?: string[]
  /** Per-request timeout ms (default 30_000). */
  requestTimeoutMs?: number
  /** Skip spawn when no live descriptor exists (connect-only mode). */
  noSpawn?: boolean
  /**
   * Reconnect policy (U5c). Enabled by default: on an unexpected close the
   * client re-runs discover-or-spawn + handshake with CAPPED BACKOFF
   * (`initialDelayMs` doubling up to `maxDelayMs`), then replays every
   * active events() subscription from its last delivered cursor.
   */
  reconnect?: { initialDelayMs?: number; maxDelayMs?: number; enabled?: boolean }
  /**
   * Called after an AUTOMATIC reconnect completes its fresh handshake and
   * BEFORE subscription replay. A daemon generation change can mint new
   * home ids / credentials, so session-state owners (e.g. the DSH adapter's
   * home registry) rebuild their derived state here. Listener faults are
   * swallowed: they must not break reconnection (TICKET-0131).
   */
  onReconnected?: (handshake: HandshakeOutcome) => void | Promise<void>

  /**
   * U6/KTD3 defensive layer: when a home-SCOPE denial carries the server's
   * `requiresRehandshake: true` hint, re-handshake once and retry the
   * request once (covers homes declared by other clients, daemon
   * generation changes, etc.). DEFAULT FALSE: the DSH adapter owns a
   * curated stale-home heal (TICKET-0132: whitelist + cooldown + original
   * problem surfacing) and would double-heal if the client layer also
   * retried. Thin clients without their own heal logic (desktop, mcp)
   * should set this true.
   */
  rehandshakeOnHomeScopeHint?: boolean
}

export class OmtClient {
  private transport: Transport | null = null
  private handshakeResult: HandshakeOutcome | null = null
  private credentialRenewal: {
    transport: Transport
    token: string
    promise: Promise<void>
  } | null = null
  private readonly options: ClientOptions
  /** connect() arguments retained for automatic reconnection (U5c). */
  private connectArgs: {
    kind: ClientKind
    scopes: RequestedScopes
    name?: string
    sessionId?: string
  } | null = null
  private connecting: Promise<HandshakeOutcome> | null = null
  private closedByCaller = false
  /** close() retires outstanding work even if connect() reopens the client. */
  private lifecycle = 0
  private reconnecting: number | null = null
  /** Each events() call owns its cursor, including listeners on the same home. */
  private readonly subscriptions = new Set<{
    homeId: string
    notify: (event: EventEnvelope) => void
    resume: () => void
    dispose: () => void
  }>()

  constructor(options: ClientOptions = {}) {
    this.options = options
  }

  // ── discovery ────────────────────────────────────────────────────────

  /** Resolve the per-user runtime directory (mirrors paths.rs precedence). */
  static resolveRuntimeDir(explicit?: string): string {
    if (explicit && explicit.trim() !== '') return explicit
    const env = process.env.OMT_RUNTIME_DIR
    if (env && env.trim() !== '') return env
    return join(homedir(), '.omt', 'run')
  }

  /** Read + parse the published descriptor, if present and well-formed. */
  static readDescriptor(runtimeDir?: string): DaemonDescriptor | null {
    const dir = OmtClient.resolveRuntimeDir(runtimeDir)
    try {
      const raw = readFileSync(join(dir, 'descriptor.json'), 'utf8')
      const value = JSON.parse(raw) as DaemonDescriptor
      if (
        value &&
        typeof value.endpoint === 'string' &&
        typeof value.pid === 'number' &&
        typeof value.generation === 'number' &&
        value.schemaVersion === 1
      ) {
        return value
      }
    } catch {
      /* absent or unreadable: treated as no descriptor */
    }
    return null
  }

  /**
   * Find a live daemon: descriptor whose pid is alive AND whose endpoint
   * answers. Never spawns. Returns the live descriptor or null.
   */
  static async discover(runtimeDir?: string, timeoutMs = 2_000): Promise<DaemonDescriptor | null> {
    const candidate = OmtClient.readDescriptor(runtimeDir)
    if (!candidate) return null
    if (!(await probeAlive(candidate))) return null
    void timeoutMs
    return candidate
  }

  /**
   * discoverOrSpawn (F1): return a live daemon's descriptor, or launch one
   * detached and poll up to 10 s for its readiness. Spawn binary follows the
   * shared resolver (U13/KTD7): `options.daemonPath` > `OMT_DAEMON` env >
   * `omt-daemon` on PATH + known prefixes > installed npm platform package;
   * exhaustion throws DaemonNotFoundError with install guidance BEFORE any
   * spawn attempt.
   */
  static async discoverOrSpawn(options: ClientOptions = {}): Promise<DaemonDescriptor> {
    const runtimeDir = OmtClient.resolveRuntimeDir(options.runtimeDir)

    const existing = await OmtClient.discover(runtimeDir)
    if (existing) return existing

    const before = OmtClient.readDescriptor(runtimeDir)
    // Resolve the spawn binary lazily: when a descriptor already exists but
    // failed the one-shot liveness probe (daemon still inside its boot
    // window), a missing binary must NOT be terminal — the pre-U13 flow
    // self-healed by polling the descriptor below even when the spawn
    // attempt errored. Only with NO descriptor at all is the resolution
    // failure terminal (there is nothing to wait for).
    let binary: string | undefined
    if (options.noSpawn === true) {
      // Connect-only: never spawn a competitor — fall through to the same
      // descriptor poll and wait for someone else's daemon (test fixtures
      // own the lifecycle; a racing spawn would carry no --home and could
      // win the bootstrap election with an empty home registry).
      binary = undefined
    } else {
      try {
        binary = resolveDaemonBinary({ explicit: options.daemonPath }).path
      } catch (error) {
        if (before === undefined) throw error
        binary = undefined
      }
    }
    if (binary !== undefined) {
      const child = spawn(binary, [...(options.daemonArgs ?? []), '--runtime-dir', runtimeDir], {
        detached: true,
        stdio: 'ignore',
        env: { ...process.env, OMT_RUNTIME_DIR: runtimeDir },
      })
      child.unref()
      child.on('error', () => {
        /* spawn failure surfaces as the discovery timeout below */
      })
    }

    const deadline = Date.now() + 10_000
    while (Date.now() < deadline) {
      const candidate = OmtClient.readDescriptor(runtimeDir)
      if (candidate) {
        const replaced =
          !before ||
          candidate.generation > before.generation ||
          candidate.bootToken !== before.bootToken
        if (replaced && (await probeAlive(candidate))) return candidate
        // Boot-window recovery: the descriptor was already on disk when the
        // one-shot discover probe raced it — accept a now-live descriptor
        // without demanding a generation bump (only when we could not spawn
        // a competitor, i.e. binary resolution failed above).
        if (!replaced && binary === undefined && (await probeAlive(candidate))) return candidate
      }
      await sleep(100)
    }
    throw new Error(
      options.noSpawn === true
        ? `noSpawn: no live omt-daemon descriptor within 10s (runtime dir: ${runtimeDir})`
        : `spawned omt-daemon (${binary ?? 'unresolved — polled existing descriptor'}) produced no live descriptor within 10s (runtime dir: ${runtimeDir})`,
    )
  }

  // ── lifecycle ────────────────────────────────────────────────────────

  /**
   * A readiness probe and an automatic reconnect can overlap. Reuse the
   * active handshake or share a single pending one per client instance.
   */
  async connect(
    kind: ClientKind,
    scopes: RequestedScopes = {},
    name?: string,
    sessionId?: string,
  ): Promise<HandshakeOutcome> {
    if (this.transport?.isConnected && this.handshakeResult) return this.handshakeResult
    if (this.connecting) return this.connecting
    this.connectArgs = { kind, scopes, name, sessionId }
    this.closedByCaller = false
    const pending = this.openConnection(this.connectArgs)
    this.connecting = pending
    try {
      return await pending
    } finally {
      if (this.connecting === pending) this.connecting = null
    }
  }

  private async openConnection({ kind, scopes, name, sessionId }: NonNullable<OmtClient['connectArgs']>): Promise<HandshakeOutcome> {
    const lifecycle = this.lifecycle
    const descriptor = await OmtClient.discoverOrSpawn(this.options)
    if (lifecycle !== this.lifecycle) throw new Error('client closed during discovery')
    const transport = await Transport.connect(descriptor.endpoint, {
      requestTimeoutMs: this.options.requestTimeoutMs,
      onNotification: (method, params) => {
        if (lifecycle !== this.lifecycle || method !== 'omt/event') return
        const event = params as EventEnvelope
        // A listener may subscribe or dispose while handling this frame.
        for (const sub of [...this.subscriptions]) {
          if (event?.homeId === sub.homeId) sub.notify(event)
        }
      },
      onClose: () => {
        if (lifecycle !== this.lifecycle) return
        this.handshakeResult = null
        this.transport = null
        this.scheduleReconnect()
      },
    })
    if (lifecycle !== this.lifecycle) {
      transport.end()
      throw new Error('client closed during connect')
    }
    this.transport = transport
    const handshake = (await transport.call('handshake/request', {
      protocolVersion: '1.0',
      // sessionId (TICKET-0130 item 3): the daemon derives a per-session
      // actor namespace '<base>/<sessionId>' from this identity, keeping
      // concurrent model sessions of one process separately attributable.
      client: { kind, name: name ?? `client-ts-${process.pid}`, ...(sessionId ? { sessionId } : {}) },
      requestedScopes: scopes,
    })) as HandshakeOutcome
    if (lifecycle !== this.lifecycle || this.transport !== transport || !transport.isConnected) {
      transport.end()
      throw new Error('connection changed during handshake')
    }
    this.handshakeResult = handshake
    return handshake
  }

  /**
   * U5c resilience: unexpected socket loss re-establishes the session with
   * capped backoff (default 100ms → ×2 → 5s ceiling), then replays every
   * active subscription from its LAST DELIVERED CURSOR — no gap, no dupes
   * beyond the documented page/live boundary dedupe.
   */
  private scheduleReconnect(): void {
    const lifecycle = this.lifecycle
    if (this.closedByCaller || this.reconnecting === lifecycle) return
    if (this.options.reconnect?.enabled === false) return
    if (!this.connectArgs) return
    this.reconnecting = lifecycle
    void (async () => {
      const initial = this.options.reconnect?.initialDelayMs ?? 100
      const max = this.options.reconnect?.maxDelayMs ?? 5_000
      let attempt = 0
      try {
        while (lifecycle === this.lifecycle && !this.connected && this.connectArgs) {
          const delay = Math.min(max, initial * 2 ** attempt++)
          await sleep(delay)
          // A ready() probe may already have restored the socket during
          // backoff. The reconnect callback and cursor replay still belong here.
          if (lifecycle !== this.lifecycle) return
          try {
            const handshake = await this.connect(this.connectArgs.kind, this.connectArgs.scopes, this.connectArgs.name, this.connectArgs.sessionId)
            if (lifecycle !== this.lifecycle) return
            attempt = 0
            // TICKET-0131: hand the FRESH handshake to session-state owners
            // BEFORE replaying subscriptions, so they can dispose state bound
            // to dead home ids and register replacements without double
            // delivery; surviving ids keep their cursor-based replay.
            if (this.options.onReconnected !== undefined) {
              try {
                await this.options.onReconnected(handshake)
              } catch {
                /* a broken listener must not break reconnection */
              }
            }
            if (lifecycle !== this.lifecycle) return
            if (!this.connected) continue
            for (const sub of [...this.subscriptions]) {
              try {
                sub.resume()
              } catch {
                /* a broken listener must not block the others */
              }
            }
            break
          } catch {
            /* keep backing off */
          }
        }
      } finally {
        if (this.reconnecting === lifecycle) this.reconnecting = null
      }
    })()
  }

  /**
   * Cancel one in-flight call (U5c): sends `$/cancelRequest` for the given
   * wire id. The original promise settles with either a CANCELED problem or
   * the completed result — cancellation lands only at linearization-safe
   * points server-side.
   */
  cancel(callId: number): void {
    this.transport?.sendCancel(callId)
  }

  /** Active credential after a successful {@link connect}. */
  get credential(): CredentialInfo | null {
    return this.handshakeResult?.credential ?? null
  }

  /** Homes visible to the enrolled principal (handshake projection). */
  get homes(): Array<{ homeId: string; name?: string; kind?: string; path?: string }> {
    return this.handshakeResult?.homes ?? []
  }

  get connected(): boolean {
    return this.transport?.isConnected === true && this.handshakeResult !== null
  }

  // ── calls ────────────────────────────────────────────────────────────

  /** Renew only the rejected credential, without closing a socket carrying
   * unrelated writes or event subscriptions. The server rejects these tokens
   * before routing the method, so one replay is safe (unlike network errors). */
  private async renewCredential(transport: Transport, token: string): Promise<void> {
    if (this.closedByCaller || this.transport !== transport || !this.connected || !this.connectArgs) {
      throw new Error('connection changed during credential renewal')
    }
    // A delayed failure for the old token can reuse the completed renewal.
    if (this.credential?.token !== token) return
    const active = this.credentialRenewal
    if (active?.transport === transport && active.token === token) return active.promise

    const { kind, scopes, name, sessionId } = this.connectArgs
    const promise = (async () => {
      const handshake = await transport.call('handshake/request', {
        protocolVersion: '1.0',
        client: { kind, name: name ?? `client-ts-${process.pid}`, ...(sessionId ? { sessionId } : {}) },
        requestedScopes: scopes,
      }) as HandshakeOutcome
      if (this.closedByCaller || this.transport !== transport || !transport.isConnected) {
        throw new Error('connection changed during credential renewal')
      }
      this.handshakeResult = handshake
    })()
    const renewal = { transport, token, promise }
    this.credentialRenewal = renewal
    try {
      await promise
    } finally {
      // Failed handshakes must not poison later calls, and an old socket's
      // completion must not clear a replacement socket's renewal.
      if (this.credentialRenewal === renewal) this.credentialRenewal = null
    }
  }

  /**
   * Typed JSON-RPC call: attaches `params.credential.token` automatically,
   * casts the result to T. Rejects with {@link OmtProtocolError} carrying
   * problem code/details on failure (R5).
   *
   * U6/KTD3 defensive layer: a home-SCOPE denial carrying the
   * `requiresRehandshake: true` hint (FORBIDDEN home-not-scoped or
   * NOT_FOUND kind:home) means the credential's home grant is stale — the
   * home was declared by another client, another daemon generation, or a
   * fresh server-side enrollment. The client re-handshakes ONCE and retries
   * the request ONCE; a second failure propagates (no retry loop).
   * Operation-family FORBIDDEN deliberately carries no hint (KTD3) and
   * never reaches this path.
   */
  async call<T = unknown>(
    method: string,
    params: Record<string, unknown> = {},
    hooks?: { onIssued?: (id: number) => void },
  ): Promise<T> {
    if (!this.connected || !this.credential || !this.transport) {
      throw new Error('client not connected; call connect() first')
    }
    const transport = this.transport
    const token = this.credential.token
    try {
      return (await transport.call(method, { ...params, credential: { token } }, hooks)) as T
    } catch (error) {
      if (method === 'handshake/request') throw error
      const reason = error instanceof OmtProtocolError
        ? (error.details as { reason?: unknown } | null)?.reason
        : undefined
      if (
        error instanceof OmtProtocolError && error.problemCode === 'UNAUTHORIZED' &&
        (reason === 'unknown-credential' || reason === 'expired-credential')
      ) {
        await this.renewCredential(transport, token)
        if (this.transport !== transport) throw new Error('connection changed during credential renewal')
      } else if (this.options.rehandshakeOnHomeScopeHint === true && isHomeScopeRehandshakeHint(error)) {
        await this.forceReconnect()
      } else {
        throw error
      }
      if (!this.connected || !this.transport || !this.credential) {
        throw new Error('client disconnected during credential recovery')
      }
      // Rebuild after either recovery path; never replay the rejected token.
      // This call deliberately sits outside the catch: at most one retry.
      return (await this.transport.call(method, {
        ...params, credential: { token: this.credential.token },
      }, hooks)) as T
    }
  }

  /**
   * home/declare (U6 consumer of U5/R6): register an existing on-disk home
   * into the running daemon. Returns the (possibly pre-existing) homeId;
   * `requiresRehandshake: true` means the caller must forceReconnect before
   * the new home enters its scoped credential — OmtService does exactly
   * that in its declare-then-retry resolution path.
   */
  async declareHome(path: string): Promise<DeclareHomeResult> {
    return this.call<DeclareHomeResult>('home/declare', { path })
  }

  /**
   * Handshake features map (additive open map — absent flag means
   * unsupported; F4 version-drift fallback reads features.homeDeclare to
   * decide between declare-then-retry and the legacy hard error).
   */
  get features(): Record<string, boolean> {
    const features = (this.handshakeResult as { features?: Record<string, boolean> } | null)?.features
    return features ?? {}
  }

  // ── events ───────────────────────────────────────────────────────────

  /**
   * Subscribe to one home's event stream with auto-resume (F4/R11).
   * Replays the backlog since `since` (default cursor 0), invokes
   * `onEnvelope` for each replayed AND live envelope, then keeps the live
   * subscription attached. Envelopes dedupe by cursor across the
   * page/live boundary. Returns a disposer.
   */
  events(
    homeId: string,
    onEnvelope: (envelope: EventEnvelope) => void,
    options: { since?: number; onError?: (error: Error) => void } = {},
  ): () => void {
    if (!this.transport) {
      throw new Error('client not connected; call connect() first')
    }
    let lastCursor = options.since ?? 0
    let disposed = false
    let resuming = false
    let pendingTail = false
    const pageSize = 500
    const live = new Map<number, EventEnvelope>()
    let needsReplay = false

    const deliver = (envelope: EventEnvelope): void => {
      if (disposed) return
      // Backlog and queued live frames can contain the same cursor.
      if ((envelope.cursor ?? 0) <= lastCursor) return
      lastCursor = envelope.cursor
      try {
        onEnvelope(envelope)
      } catch {
        /* listener faults must not kill the stream */
      }
    }

    const resume = async (): Promise<void> => {
      if (disposed) return
      if (resuming) {
        pendingTail = true
        return
      }
      resuming = true
      needsReplay = false
      try {
        for (;;) {
          const page = await this.call<{ cursor: number; events: EventEnvelope[] }>(
            'events/resume',
            { homeId, cursor: lastCursor, limit: pageSize },
          )
          if (disposed) return
          for (const envelope of page.events ?? []) deliver(envelope)
          if (disposed) return
          const nextCursor = typeof page.cursor === 'number' ? Math.max(page.cursor, lastCursor) : lastCursor
          if ((page.events?.length ?? 0) === 0 && nextCursor === lastCursor) break
          lastCursor = nextCursor
          if ((page.events?.length ?? 0) < pageSize) break
        }
        // The daemon registers live delivery before replying to each page.
        // Only advance beyond the backlog once every page is accounted for.
        if (!needsReplay) {
          for (const event of [...live.values()].sort((a, b) => a.cursor - b.cursor)) deliver(event)
        }
      } catch (error) {
        needsReplay = true
        if (!disposed) options.onError?.(error instanceof Error ? error : new Error(String(error)))
      } finally {
        live.clear()
        resuming = false
        if (pendingTail && !disposed) {
          pendingTail = false
          void resume()
        }
      }
    }

    const subscription = {
      homeId,
      notify: (event: EventEnvelope) => {
        if (disposed || event.cursor <= lastCursor) return
        if (resuming || needsReplay) {
          // On overflow, discard the incomplete buffer and let the pending
          // tail read from the last replayed cursor instead.
          if (live.size >= pageSize && !live.has(event.cursor)) needsReplay = true
          else live.set(event.cursor, event)
        } else {
          deliver(event)
        }
        void resume()
      },
      resume: () => { void resume() },
      dispose: () => {
        disposed = true
        live.clear()
        this.subscriptions.delete(subscription)
      },
    }
    this.subscriptions.add(subscription)
    void resume()
    return subscription.dispose
  }

  /**
   * Drop the live connection so the reconnect loop performs a FRESH
   * discover-or-spawn + handshake, and resolve with the new handshake
   * outcome. This is the state-healing path (TICKET-0132): unlike close()
   * the client stays open for business — onReconnected fires and event
   * subscriptions replay as after any unexpected close.
   */
  async forceReconnect(timeoutMs = 10_000): Promise<HandshakeOutcome> {
    if (this.closedByCaller) throw new Error('client closed; call connect() first')
    const lifecycle = this.lifecycle
    const transport = this.transport
    if (transport !== null) {
      // Clear fields BEFORE end(): onClose also resets them and schedules
      // the reconnect; pre-clearing keeps the sequence unambiguous.
      this.transport = null
      this.handshakeResult = null
      transport.end()
    }
    const deadline = Date.now() + timeoutMs
    while (Date.now() < deadline) {
      if (lifecycle !== this.lifecycle) throw new Error('client closed during reconnect')
      if (this.handshakeResult !== null && this.transport?.isConnected) return this.handshakeResult
      await sleep(25)
    }
    throw new Error(`omt client rehandshake timed out after ${timeoutMs}ms`)
  }

  /** Tear down the connection (credentials die server-side with expiry).
   *  Stops the automatic reconnect loop. */
  close(): void {
    this.lifecycle++
    this.closedByCaller = true
    this.connecting = null
    for (const sub of this.subscriptions) sub.dispose()
    this.handshakeResult = null
    this.transport?.end()
    this.transport = null
  }
}

// ── helpers ────────────────────────────────────────────────────────────

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

/**
 * Liveness = pid alive AND the endpoint accepts a local connection. On
 * platforms without process probing (`process.kill(pid, 0)` restrictions),
 * the connect probe alone decides.
 */
async function probeAlive(descriptor: DaemonDescriptor): Promise<boolean> {
  if (descriptor.pid > 0) {
    try {
      process.kill(descriptor.pid, 0)
    } catch (error) {
      const code = (error as NodeJS.ErrnoException)?.code
      if (code === 'ESRCH') return false
      // EPERM means "alive but not ours": keep the connect probe as judge.
    }
  }
  try {
    const transport = await Transport.connect(descriptor.endpoint, { requestTimeoutMs: 1_000 })
    transport.end()
    return true
  } catch {
    return false
  }
}
