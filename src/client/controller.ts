/**
 * OMT client controller: owns the snapshot stores and every async flow
 * (tree fetch, doc selection, mutations). Registered components subscribe
 * through the inject hooks compartment; the details-panel shadow is attached
 * by index.ts through attachDetailsShadow (dynamic register/dispose).
 */
import { createSnapshotStore, type SnapshotStore } from '@deepseek-ai/dsh-client-store'
import { HANDOFF_WINDOW_MS, type ExecutionReceipt } from '../execute-handoff.ts'
import { parseTicketRef, type RpcCaller } from './trigger/source.ts'
import type { FloatPos, FloatSize } from './float-geometry.ts'
import type { RunControlCommand } from './run-view.ts'
import { DEFAULT_SAVED_FILTERS, type SavedFilters } from './saved-filters.ts'
import type {
  ActiveInfo,
  CreateNodeInput,
  DocData,
  DocState,
  NodeSummary,
  Notice,
  OmtRunChangeHint,
  OmtTreeNode,
  PanelSection,
  RunDetailData,
  RunDetailState,
  RunItemView,
  RunListData,
  RunListState,
  RunPickerState,
  RunSummary,
  TreeState,
} from './store.ts'

/** Earlier DSH Web profiles supplied a native details column. */
export interface LayoutLike {
  openDetails(): void
  closeDetails(): void
}

/**
 * Overlay panel presentation (STORY-0006): the same TicketPanel renders as
 * the left drawer or as the floating window. The third presentation — the
 * conversation.view OMT tab — is always available and needs no mode state.
 */
export type PanelMode = 'drawer' | 'float'

type RpcValue = { ok: true; value: unknown } | { ok: false; error: { message: string } }

function errorMessage(result: RpcValue): string {
  return result.ok ? '' : result.error.message
}

function sameDocument(base: DocData, next: DocData): boolean {
  return base.node.id === next.node.id && base.scope === next.scope && base.home === next.home && base.homeId === next.homeId
}

export class OmtController {
  readonly drawerOpen: SnapshotStore<boolean> = createSnapshotStore(false)
  /** Drawer width in px (persisted; drag-clamped 240–480). */
  readonly drawerWidth: SnapshotStore<number> = createSnapshotStore(320, { persist: { name: 'omt-drawer-width' } })
  /** Overlay presentation while drawerOpen (persisted; STORY-0006). */
  readonly panelMode: SnapshotStore<PanelMode> = createSnapshotStore('drawer', { persist: { name: 'omt-panel-mode' } })
  /** Floating-window top-left in px (persisted; re-clamped per viewport at render). */
  readonly floatPos: SnapshotStore<FloatPos> = createSnapshotStore({ x: 96, y: 96 }, { persist: { name: 'omt-float-pos' } })
  /** Floating-window size in px (persisted; re-clamped per viewport at render). */
  readonly floatSize: SnapshotStore<FloatSize> = createSnapshotStore({ w: 380, h: 520 }, { persist: { name: 'omt-float-size' } })
  /** Collapsed node ids (persisted; absent = expanded). */
  readonly collapsed: SnapshotStore<Record<string, boolean>> = createSnapshotStore({}, { persist: { name: 'omt-collapsed' } })
  readonly tree: SnapshotStore<TreeState> = createSnapshotStore({ status: 'idle' })
  readonly doc: SnapshotStore<DocState> = createSnapshotStore({ status: 'idle' })
  readonly active: SnapshotStore<ActiveInfo | undefined> = createSnapshotStore(undefined)
  /** Per-session related tickets backing the turn-tail list. */
  readonly related: SnapshotStore<Record<string, readonly NodeSummary[]>> = createSnapshotStore({})
  /** Keep the full reference as key. Ticket numbers repeat across libraries. */
  readonly summaries: SnapshotStore<Record<string, NodeSummary>> = createSnapshotStore({})
  /** Run list snapshot backing the Runs 区块 (TICKET-0068). */
  readonly runs: SnapshotStore<RunListState> = createSnapshotStore({ status: 'idle' })
  /** Open run detail (run-show) snapshot. */
  readonly runDetail: SnapshotStore<RunDetailState> = createSnapshotStore({ status: 'idle' })
  /** Panel section: the ticket tree vs the peer Runs 区块. */
  readonly panelSection: SnapshotStore<PanelSection> = createSnapshotStore('tickets')
  /** Join-run picker (TICKET-0067): set while the user picks a target run. */
  readonly runPicker: SnapshotStore<RunPickerState | undefined> = createSnapshotStore(undefined)
  /** Transient result notice (join counts / host errors); auto-clears. */
  readonly notice: SnapshotStore<Notice | undefined> = createSnapshotStore(undefined)
  /** Session currently on stage (reported by session-scope components). */
  currentSessionId: string | undefined

  private noticeTimer: ReturnType<typeof setTimeout> | undefined

  private detailsOff: (() => void) | undefined
  private shadowFactory: (() => () => void) | undefined
  private yieldListener: (() => void) | undefined
  private disconnectEvents: (() => void) | undefined
  private refreshTimer: ReturnType<typeof setTimeout> | undefined
  private selectRevision = 0
  private documentRead?: { pending: boolean }
  private sessionObserved = false
  private sessionRevision = 0
  private treeRevision = 0
  private runsRevision = 0
  private runDetailRevision = 0
  /** A queued hint only applies to the selection that observed it. */
  private refreshRunHints = new Map<string, number>()

  constructor(
    private readonly rpc: RpcCaller,
    private readonly layout?: LayoutLike,
  ) {}

  /** index.ts wires the dynamic details-panel shadow registration. */
  attachDetailsShadow(factory: () => () => void): void {
    this.shadowFactory = factory
  }

  /**
   * index.ts wires the dynamic conversation.view tab registration
   * (TICKET-0040). The OMT tab hides while the floating window owns the
   * ticket list: disposing the entry drops it from the view ring, and the
   * shell's resolveActiveView falls back to Chat for any session staged on
   * it — no shell change, no explicit setView.
   */
  attachViewTab(factory: () => () => void): void {
    this.viewTabFactory = factory
    const sync = (): void => this.syncViewTab()
    const stopDrawer = this.drawerOpen.subscribe(sync)
    const stopMode = this.panelMode.subscribe(sync)
    this.stopViewSync = () => { stopDrawer(); stopMode() }
    this.syncViewTab()
  }

  dispose(): void {
    this.sessionRevision++
    this.treeRevision++
    this.runsRevision++
    this.runDetailRevision++
    this.disconnectEvents?.()
    this.stopViewSync?.()
    this.stopViewSync = undefined
    this.viewTabOff?.()
    this.viewTabOff = undefined
    this.viewTabFactory = undefined
    this.shadowFactory = undefined
    this.yieldDoc()
    clearTimeout(this.noticeTimer)
  }

  private stopViewSync: (() => void) | undefined
  private viewTabOff: (() => void) | undefined
  private viewTabFactory: (() => () => void) | undefined

  private syncViewTab(): void {
    const floatActive = this.drawerOpen.getSnapshot() && this.panelMode.getSnapshot() === 'float'
    if (floatActive && this.viewTabOff !== undefined) {
      this.viewTabOff()
      this.viewTabOff = undefined
    } else if (!floatActive && this.viewTabOff === undefined && this.viewTabFactory !== undefined) {
      this.viewTabOff = this.viewTabFactory()
    }
  }

  /**
   * Subscribe to host change pushes (SSE /api/omt/events). Any mutation —
   * model tool call or UI action — refreshes the tree, the related list,
   * the open doc, and the run views. Events caused by a run/item
   * transition carry a `run` hint (TICKET-0071, additive JSON): the open
   * run detail reloads only when the hint names it. Debounced: a burst of
   * creates lands one refresh.
   */
  connectEvents = (): (() => void) => {
    if (this.disconnectEvents !== undefined || typeof EventSource === 'undefined') return () => {}
    const events = new EventSource('api/omt/events')
    let connected = false
    events.onopen = () => {
      // EventSource reconnects after an interrupted or backpressured stream.
      // Frames have no resume id, so re-read the visible state once.
      if (connected) {
        const detail = this.runDetail.getSnapshot()
        this.scheduleRefresh(detail.status !== 'idle' ? { kind: 'run', id: detail.id } : undefined)
      }
      connected = true
    }
    events.onmessage = (message: MessageEvent<string>) => {
      let hint: OmtRunChangeHint | undefined
      try {
        const parsed = JSON.parse(message.data) as { run?: OmtRunChangeHint }
        hint = parsed.run
      } catch {
        hint = undefined
      }
      this.scheduleRefresh(hint)
    }
    const disconnect = () => {
      if (this.disconnectEvents !== disconnect) return
      this.disconnectEvents = undefined
      events.onopen = null
      events.onmessage = null
      events.close()
      clearTimeout(this.refreshTimer)
      this.refreshTimer = undefined
      this.refreshRunHints.clear()
    }
    this.disconnectEvents = disconnect
    return disconnect
  }

  private scheduleRefresh(runHint?: OmtRunChangeHint): void {
    // Accumulate hints across the whole debounce window: a later hint-less
    // message must not drop an earlier run hint (#4 latest-wins 丢 hint).
    if (runHint !== undefined) this.refreshRunHints.set(runHint.id, this.runDetailRevision)
    if (this.refreshTimer !== undefined) clearTimeout(this.refreshTimer)
    this.refreshTimer = setTimeout(() => {
      this.refreshTimer = undefined
      const runHints = this.refreshRunHints
      this.refreshRunHints = new Map()
      const sessionId = this.currentSessionId
      void this.refreshTree(sessionId).catch(() => {})
      void this.refreshDocument()
      // Run views (TICKET-0071): the list refreshes when the window saw a
      // hint or the Runs 区块 is on screen (showRuns fetches on entry, so a
      // tree-only bump with the tickets section staged skips the round
      // trip); the open detail reloads only when a hint names it.
      if (runHints.size > 0 || this.panelSection.getSnapshot() === 'runs') {
        void this.refreshRuns(sessionId).catch(() => {})
      }
      const detail = this.runDetail.getSnapshot()
      if (detail.status !== 'idle' && runHints.get(detail.id) === this.runDetailRevision) {
        void this.openRun(detail.id, sessionId).catch(() => {})
      }
    }, 300)
  }

  /** Fetch any uncached summaries (reference bar display data). */
  ensureSummaries = async (sessionId: string, refs: readonly string[]): Promise<void> => {
    if (!this.isStaged(sessionId)) return
    const session = this.sessionRevision
    for (const ref of refs) {
      if (this.summaries.getSnapshot()[ref] !== undefined) continue
      const { id, homeId } = parseTicketRef(ref)
      if (!id || homeId === '') continue
      const result = await this.readDocument(id, sessionId, undefined, homeId)
      if (session !== this.sessionRevision) return
      if (!result.ok || result.value.homeId !== homeId) continue
      const { type, title, status, archived, priority } = result.value.node
      this.summaries.update(draft => {
        draft[ref] = { id, type, title, status, archived, priority }
      })
    }
  }

  /** Shared tree and run stores belong to the shell's current session.
   * Ticket and run numbers are local to each home. */
  noteSession = (sessionId: string | undefined): void => {
    this.sessionObserved = true
    if (this.currentSessionId === sessionId) return
    this.currentSessionId = sessionId
    this.resetWorkspaceViews()
  }

  /** Creating a project library can change the active home without a session switch. */
  private resetWorkspaceViews(): void {
    this.sessionRevision++
    this.treeRevision++
    this.runsRevision++
    this.tree.set({ status: 'idle' })
    this.summaries.set({})
    this.refreshRunHints.clear()
    this.runs.set({ status: 'idle' })
    this.closeRunDetail()
    this.cancelRunPicker()
    this.showTickets()
    this.notice.set(undefined)
  }

  private isStaged(sessionId?: string): boolean {
    return !this.sessionObserved || sessionId === this.currentSessionId
  }

  /** Merge summaries into a session's related list (dedup, front = recent). */
  noteRelated = (sessionId: string, summaries: readonly NodeSummary[]): void => {
    if (summaries.length === 0) return
    this.related.update(draft => {
      const existing = draft[sessionId] ?? []
      const incomingIds = new Set(summaries.map(item => item.id))
      // Incoming order wins (re-referenced ids move to the front), then the
      // remaining previous entries keep their relative order.
      const rest = existing.filter(item => !incomingIds.has(item.id))
      draft[sessionId] = [...summaries, ...rest].slice(0, 10)
    })
  }

  relatedOf = (sessionId: string | undefined): readonly NodeSummary[] => {
    if (sessionId === undefined) return []
    return this.related.getSnapshot()[sessionId] ?? []
  }

  private readonly relatedFetchedAt = new Map<string, number>()

  /** Pull the host-side recent list (tool calls + codec reads) into the store. */
  refreshRelated = async (sessionId: string): Promise<void> => {
    // Every turn tail mounts a fetcher; collapse bursts per session.
    const last = this.relatedFetchedAt.get(sessionId) ?? 0
    if (Date.now() - last < 2000) return
    this.relatedFetchedAt.set(sessionId, Date.now())
    const result = await this.rpc.call('/omt', 'recent', { sessionId })
    if (result.ok) this.noteRelated(sessionId, result.value as readonly NodeSummary[])
  }

  setDrawerWidth = (px: number): void => {
    this.drawerWidth.set(Math.min(480, Math.max(240, Math.round(px))))
  }

  /**
   * Switch the overlay presentation. The open fact (drawerOpen) is
   * untouched: switching modes mid-session re-presents the SAME panel —
   * tree, filters, and scroll — in the other shell.
   */
  setPanelMode = (mode: PanelMode): void => {
    this.panelMode.set(mode)
  }

  /** Store a float drag result (already viewport-clamped by the shell). */
  setFloatPos = (pos: FloatPos): void => {
    this.floatPos.set({ x: Math.round(pos.x), y: Math.round(pos.y) })
  }

  /** Store a float resize result (already viewport-clamped by the shell). */
  setFloatSize = (size: FloatSize): void => {
    this.floatSize.set({ w: Math.round(size.w), h: Math.round(size.h) })
  }

  /** Open the overlay panel in the current mode (tab "pop out" seat). */
  openPanel = (sessionId?: string): void => {
    if (this.drawerOpen.getSnapshot()) return
    this.drawerOpen.set(true)
    void this.refreshTree(sessionId)
  }

  expandIds = (ids: readonly string[]): void => {
    this.collapsed.update(draft => {
      for (const id of ids) delete draft[id]
    })
  }

  toggleCollapsed = (id: string): void => {
    this.collapsed.update(draft => {
      draft[id] = draft[id] !== true
    })
  }

  toggleDrawer = (sessionId?: string): void => {
    const next = !this.drawerOpen.getSnapshot()
    this.drawerOpen.set(next)
    if (next) void this.refreshTree(sessionId ?? this.currentSessionId)
  }

  refreshTree = async (sessionId?: string): Promise<void> => {
    if (!this.isStaged(sessionId)) return
    const revision = ++this.treeRevision
    this.tree.set({ status: 'loading' })
    const result = await this.rpc.call('/omt', 'tree', sessionId === undefined ? {} : { sessionId })
      .catch(() => ({ ok: false as const, error: { message: 'OMT connection interrupted' } }))
    if (revision !== this.treeRevision) return
    if (result.ok) {
      this.tree.set({ status: 'ready', forest: result.value as readonly OmtTreeNode[] })
    } else {
      this.tree.set({ status: 'error', message: errorMessage(result) })
    }
    if (sessionId !== undefined) void this.refreshRelated(sessionId).catch(() => {})
  }

  reindex = async (sessionId?: string): Promise<void> => {
    await this.rpc.call('/omt', 'reindex', sessionId === undefined ? {} : { sessionId })
    await this.refreshTree(sessionId)
    const doc = this.doc.getSnapshot()
    if (doc.status === 'ready' && !this.bodyEditing && doc.sessionId === sessionId) {
      await this.select(doc.data.node.id, sessionId, doc.data.scope, doc.data.homeId)
    }
  }

  /**
   * Saved tree filters for the session's workspace home (STORY-0023).
   * Failures degrade to defaults — preference state never blocks the panel.
   */
  loadFilters = async (sessionId?: string): Promise<SavedFilters> => {
    const result = await this.rpc.call('/omt', 'filters-get', sessionId === undefined ? {} : { sessionId })
    if (!result.ok) return { ...DEFAULT_SAVED_FILTERS }
    return { ...DEFAULT_SAVED_FILTERS, ...(result.value as Partial<SavedFilters>) }
  }

  /** Persist a full filter bag; fire-and-forget callers may ignore errors. */
  saveFilters = async (sessionId: string | undefined, filters: SavedFilters): Promise<void> => {
    await this.rpc.call('/omt', 'filters-set', { sessionId, filters })
  }

  private async readDocument(id: string, sessionId?: string, scope?: DocData['scope'], expectedHomeId?: string) {
    const result = await this.rpc.call('/omt', 'get', { sessionId, id, scope, expectedHomeId })
      .catch(() => ({ ok: false as const, error: { message: 'OMT connection interrupted' } }))
    if (!result.ok) return result
    const data = result.value as DocData
    if (data.node?.id !== id || (expectedHomeId !== undefined && data.homeId !== expectedHomeId)) {
      return { ok: false as const, error: { message: 'Ticket home changed. Reopen the ticket before continuing.' } }
    }
    return { ok: true as const, value: data }
  }

  private pin(data: DocData, sessionId?: string): void {
    const { id, title, status, priority } = data.node
    this.active.set({ id, title, status, priority, sessionId, scope: data.scope, home: data.home, homeId: data.homeId })
  }

  private showDocument(data: DocData, sessionId?: string): void {
    this.doc.set({ status: 'ready', data, sessionId })
    this.pin(data, sessionId)
    if (sessionId !== undefined && data.scope !== 'global') {
      const { id, type, title, status, archived, priority } = data.node
      this.noteRelated(sessionId, [{ id, type, title, status, archived, priority }])
    }
  }

  private finishRead(read: { pending: boolean }): void {
    if (read !== this.documentRead) return
    this.documentRead = undefined
    if (read.pending) void this.refreshDocument()
  }

  // Refresh a visible document or a closed pin without taking over a slot.
  // Keep the last good snapshot during network loss. Each burst while reading
  // needs at most one trailing read, owned by that same selection.
  private async refreshDocument(): Promise<void> {
    if (this.documentRead) {
      this.documentRead.pending = true
      return
    }
    const doc = this.doc.getSnapshot()
    const pin = this.active.getSnapshot()
    if (!pin || (doc.status !== 'idle' && doc.status !== 'ready') || this.bodyEditing) return
    const read = { pending: false }
    this.documentRead = read
    try {
      const result = await this.readDocument(pin.id, pin.sessionId, pin.scope, pin.homeId)
      if (!result.ok || this.documentRead !== read || this.bodyEditing
        || this.doc.getSnapshot() !== doc || this.active.getSnapshot() !== pin) return
      const data = result.value
      if (data.homeId !== pin.homeId || data.scope !== pin.scope || data.home !== pin.home) return
      if (doc.status === 'ready') this.showDocument(data, pin.sessionId)
      else this.pin(data, pin.sessionId)
    } finally {
      this.finishRead(read)
    }
  }

  /** Select a node: load its doc, pin it active, shadow the details panel. */
  select = async (ref: string, sessionId?: string, scope?: DocData['scope'], expectedHomeId?: string): Promise<void> => {
    const { id, homeId } = parseTicketRef(ref)
    if (!id || homeId === '' || (homeId !== undefined && expectedHomeId !== undefined && homeId !== expectedHomeId)) return
    expectedHomeId ??= homeId
    ++this.selectRevision
    const read = { pending: false }
    this.documentRead = read
    const doc = this.doc.getSnapshot()
    const same = doc.status === 'ready' && doc.data.node.id === id && doc.sessionId === sessionId
      && (scope === undefined || doc.data.scope === scope)
      && (expectedHomeId === undefined || doc.data.homeId === expectedHomeId)
    if (same && this.bodyEditing) expectedHomeId ??= doc.data.homeId
    if (!same) {
      this.doc.set({ status: 'loading', id, sessionId, scope, homeId: expectedHomeId })
    }
    if (!this.layout) this.ensureDetailsShadow()
    try {
      const result = await this.readDocument(id, sessionId, scope, expectedHomeId)
      if (this.documentRead !== read || (same && this.doc.getSnapshot() !== doc)) return
      // An editor can be opened while the read is in flight. Keep its raw
      // base and revision mounted through failures or a concurrent body edit.
      if (same && this.bodyEditing && (!result.ok || !sameDocument(doc.data, result.value) || doc.data.body !== result.value.body)) return
      if (!result.ok) {
        this.doc.set({ status: 'error', id, sessionId, scope, homeId: expectedHomeId, message: errorMessage(result) })
        return
      }
      this.showDocument(result.value, sessionId)
      this.ensureDetailsShadow()
      this.layout?.openDetails()
    } finally {
      this.finishRead(read)
    }
  }

  /** Forget a node everywhere (NOT_FOUND cleanup): active pin, related list, open doc. */
  forget = (id: string, sessionId?: string): void => {
    const pin = this.active.getSnapshot()
    if (pin?.id === id && (pin.sessionId === sessionId || (pin.sessionId === undefined && pin.scope === undefined))) {
      this.active.set(undefined)
    }
    if (sessionId !== undefined) {
      this.related.update(draft => {
        const list = draft[sessionId]
        if (list !== undefined) draft[sessionId] = list.filter(item => item.id !== id)
      })
    }
    const doc = this.doc.getSnapshot()
    if (doc.status === 'idle' || (doc.sessionId !== undefined && doc.sessionId !== sessionId)) return
    if ((doc.status === 'ready' ? doc.data.node.id : doc.id) === id) this.closeDoc()
  }

  clearActive = (): void => {
    this.active.set(undefined)
    this.closeDoc()
  }

  closeDoc = (): void => {
    this.selectRevision += 1
    this.releaseShadow()
    this.doc.set({ status: 'idle' })
    // Closing the doc closes the details column too — the stock tool-details
    // panel must not linger in a column the user thinks they just closed.
    this.layout?.closeDetails()
  }

  /**
   * One-way yield (TICKET-0017, option 2): while our doc shadows the details
   * slot, a click on any tool-call row (data-chat-call-id) disposes the
   * shadow so the stock panel shows the selected call — the column STAYS
   * open. The active strip / tree re-open the doc in one click.
   */
  private yieldDoc(): void {
    this.selectRevision += 1
    this.releaseShadow()
    this.doc.set({ status: 'idle' })
  }

  private releaseShadow(): void {
    this.documentRead = undefined
    this.bodyEditing = false
    if (this.detailsOff !== undefined) {
      this.detailsOff()
      this.detailsOff = undefined
    }
    if (this.yieldListener !== undefined) {
      this.yieldListener()
      this.yieldListener = undefined
    }
  }

  // Keep the request id across a close or session switch. Once the synchronous
  // submit returned, retries can only confirm that attempt, never submit again.
  private readonly handoffs = new Map<string, { attemptId: string; revision: number; submitted?: number; busy: boolean; expiresAt: number }>()

  executeTicket = async (id: string, sessionId: string, expectedHomeId: string | undefined, submit: () => boolean): Promise<boolean> => {
    const doc = this.doc.getSnapshot()
    if (!sessionId || !this.isStaged(sessionId) || doc.status !== 'ready' || doc.sessionId !== sessionId
      || doc.data.node.id !== id || doc.data.scope !== 'workspace' || doc.data.executionRestricted
      || doc.data.node.archived || doc.data.running || !doc.data.home
      || !expectedHomeId || expectedHomeId !== doc.data.homeId || doc.data.node.revision === undefined) return false

    const session = this.sessionRevision
    const selection = this.selectRevision
    const key = JSON.stringify([sessionId, expectedHomeId, doc.data.home, id])
    const attempt = this.handoffs.get(key) ?? {
      attemptId: crypto.getRandomValues(new Uint32Array(4)).join('-'), revision: doc.data.node.revision,
      expiresAt: Date.now() + HANDOFF_WINDOW_MS, busy: false,
    }
    if (attempt.busy) return false
    if (Date.now() >= attempt.expiresAt || (attempt.submitted !== undefined && doc.data.node.revision > attempt.submitted)) {
      this.handoffs.delete(key)
      void this.refreshDocument()
      return false
    }
    attempt.busy = true
    this.handoffs.set(key, attempt)
    const payload = { id, sessionId, expectedHome: doc.data.home, expectedHomeId, attemptId: attempt.attemptId }
    const current = () => {
      const view = this.doc.getSnapshot()
      if (session === this.sessionRevision && selection === this.selectRevision
        && view.status === 'ready' && view.sessionId === sessionId && sameDocument(doc.data, view.data)
        && !view.data.executionRestricted && !view.data.node.archived) return view.data
    }
    const request = async (method: 'execute' | 'execute-confirm', expectedRevision: number) => {
      const result = await this.rpc.call('/omt', method, { ...payload, expectedRevision }, AbortSignal.timeout(HANDOFF_WINDOW_MS))
      if (!result.ok) {
        // SSE may already show our own claim when the network loses its reply.
        if (method === 'execute' && 'code' in result.error && result.error.code === 'execution-stale') this.handoffs.delete(key)
        if (current()) void this.refreshDocument()
        return
      }
      const receipt = result.value as ExecutionReceipt
      if (receipt?.id === id && receipt.sessionId === sessionId && receipt.homeId === expectedHomeId
        && receipt.attemptId === attempt.attemptId && Number.isSafeInteger(receipt.revision)) return receipt
    }
    try {
      if (attempt.submitted === undefined) {
        const claim = await request('execute', attempt.revision)
        const visible = current()
        if (!claim || !visible || visible.running || Date.now() >= attempt.expiresAt || claim.revision < attempt.revision
          || (visible.node.revision !== attempt.revision && visible.node.revision !== claim.revision)
          || !submit()) return false
        attempt.submitted = claim.revision
      }
      const result = await request('execute-confirm', attempt.submitted)
      if (result?.revision !== attempt.submitted || result.running?.sessionId !== sessionId) return false
      this.handoffs.delete(key)
      const visible = current()
      if (visible && (visible.node.revision ?? 0) <= result.revision) {
        // Latch the running mark before releasing the button. A read started
        // before confirmation cannot clear it while the next refresh is slow.
        this.documentRead = undefined
        this.showDocument({ ...visible, running: result.running, node: {
          ...visible.node, status: 'in_progress', revision: result.revision,
        } }, sessionId)
        void this.refreshTree(sessionId)
        void this.refreshDocument()
      }
      return true
    } catch {
      return false
    } finally {
      attempt.busy = false
    }
  }

  rename = async (id: string, title: string, sessionId?: string, scope?: DocData['scope'], expectedHomeId?: string): Promise<void> => {
    const trimmed = title.trim()
    if (trimmed === '') return
    await this.updateDocument(id, { title: trimmed }, sessionId, scope, expectedHomeId)
  }

  setPriority = async (id: string, priority: number, sessionId?: string, scope?: DocData['scope'], expectedHomeId?: string): Promise<void> => {
    await this.updateDocument(id, { priority }, sessionId, scope, expectedHomeId)
  }

  setArchived = async (id: string, archived: boolean, sessionId?: string, scope?: DocData['scope'], expectedHomeId?: string): Promise<void> => {
    await this.updateDocument(id, { archived }, sessionId, scope, expectedHomeId)
  }

  setStatus = async (id: string, status: ActiveInfo['status'], sessionId?: string, scope?: DocData['scope'], expectedHomeId?: string): Promise<void> => {
    await this.updateDocument(id, { status }, sessionId, scope, expectedHomeId)
  }

  private bodyEditing = false

  setBodyEditing = (editing: boolean): void => {
    this.bodyEditing = editing
  }

  saveBody = async (id: string, body: string, expectedRevision: number | undefined, sessionId?: string, scope?: DocData['scope'], expectedHomeId?: string): Promise<void> => {
    await this.updateDocument(id, { body, expectedRevision }, sessionId, scope, expectedHomeId)
  }

  createNode = async (input: CreateNodeInput, sessionId?: string): Promise<string | undefined> => {
    const result = await this.rpc.call('/omt', 'create', { sessionId, ...input })
    if (!result.ok) throw new Error(result.error.message)
    const created = result.value as { id: string }
    if (input.scope === 'workspace' && this.isStaged(sessionId)) this.resetWorkspaceViews()
    return created.id
  }

  appendNote = async (id: string, text: string, sessionId?: string, scope?: DocData['scope'], expectedHomeId?: string): Promise<void> => {
    const trimmed = text.trim()
    if (trimmed === '') return
    await this.updateDocument(id, { append: trimmed }, sessionId, scope, expectedHomeId)
  }

  private ensureDetailsShadow(): void {
    if (this.detailsOff === undefined && this.shadowFactory !== undefined) {
      this.detailsOff = this.shadowFactory()
      if (typeof document === 'undefined') return
      // Capture-phase: yield before the tool row's own click handler selects
      // the call, so the unshadowed stock panel renders it immediately.
      const onClick = (event: MouseEvent): void => {
        if ((event.target as HTMLElement | null)?.closest?.('[data-chat-call-id]') !== null
          && (event.target as HTMLElement | null)?.closest?.('[data-chat-call-id]') !== undefined) {
          this.yieldDoc()
        }
      }
      document.addEventListener('click', onClick, true)
      this.yieldListener = () => document.removeEventListener('click', onClick, true)
    }
  }

  private async updateDocument(
    id: string,
    changes: { title?: string; status?: ActiveInfo['status']; priority?: number; archived?: boolean; append?: string; body?: string; expectedRevision?: number },
    sessionId?: string, scope?: DocData['scope'], expectedHomeId?: string,
  ): Promise<void> {
    const selection = this.selectRevision
    const session = this.sessionRevision
    const selected = this.doc.getSnapshot()
    if (selected.status === 'ready' && selected.sessionId === sessionId && selected.data.node.id === id && selected.data.scope === scope) {
      expectedHomeId ??= selected.data.homeId
    }
    const updated = await this.rpc.call('/omt', 'update', { sessionId, id, scope, expectedHomeId, ...changes })
      .catch(error => {
        if (changes.body !== undefined) throw error
        return { ok: false as const, error: { message: 'OMT connection interrupted' } }
      })
    if (!updated.ok) {
      if (changes.body !== undefined) throw new Error(updated.error.message)
      if (session === this.sessionRevision && selection === this.selectRevision) this.setNotice({ kind: 'error', text: updated.error.message })
      return
    }
    await this.refreshTree(sessionId)
    if (selection !== this.selectRevision || session !== this.sessionRevision) return
    const base = this.doc.getSnapshot()
    if (base.status !== 'ready' || base.data.node.id !== id || base.sessionId !== sessionId
      || (scope !== undefined && base.data.scope !== scope)
      || (expectedHomeId !== undefined && base.data.homeId !== expectedHomeId)) return
    if (this.bodyEditing) {
      if (!this.isStaged(sessionId)) return
      // Stay ready so DocPanel retains its draft. A new revision is safe only
      // when the server's raw body still equals the editor's committed base.
      const unchanged = (): boolean => this.bodyEditing && this.doc.getSnapshot() === base
        && this.selectRevision === selection && this.sessionRevision === session
      if (!unchanged()) return
      const result = await this.readDocument(id, sessionId, base.data.scope, base.data.homeId)
      if (!result.ok || !unchanged()) return
      const data = result.value
      if (!sameDocument(base.data, data) || (changes.body === undefined && data.body !== base.data.body)) return
      this.doc.set({ status: 'ready', data, sessionId })
      this.pin(data, sessionId)
      return
    }
    await this.select(id, sessionId, base.data.scope, base.data.homeId)
  }

  // ── run flows (STORY-0013) ─────────────────────────────────────────────

  /** Show a transient notice; auto-clears after a few seconds. */
  private setNotice(notice: Notice): void {
    if (this.noticeTimer !== undefined) clearTimeout(this.noticeTimer)
    this.notice.set(notice)
    this.noticeTimer = setTimeout(() => {
      this.noticeTimer = undefined
      this.notice.set(undefined)
    }, 6000)
  }

  /** Switch the panel to the Runs 区块 and fetch the list. */
  showRuns = (sessionId?: string): void => {
    if (!this.isStaged(sessionId)) return
    this.panelSection.set('runs')
    void this.refreshRuns(sessionId).catch(() => {})
  }

  /** Switch the panel back to the ticket tree. */
  showTickets = (): void => {
    this.panelSection.set('tickets')
  }

  /** Fetch the run list. A ready list stays on screen while refetching. */
  refreshRuns = async (sessionId?: string): Promise<void> => {
    if (!this.isStaged(sessionId)) return
    const revision = ++this.runsRevision
    if (this.runs.getSnapshot().status !== 'ready') this.runs.set({ status: 'loading' })
    const result = await this.rpc.call('/omt', 'run-list', sessionId === undefined ? {} : { sessionId })
      .catch(() => ({ ok: false as const, error: { message: 'OMT connection interrupted' } }))
    if (revision !== this.runsRevision) return
    if (result.ok) {
      const { homeId, runs } = result.value as RunListData
      this.runs.set({ status: 'ready', homeId, runs })
    } else {
      this.runs.set({ status: 'error', message: errorMessage(result) })
    }
  }

  /** An open detail can belong to a different home than a freshly fetched list. */
  private displayedRunHome(id: string): string | undefined {
    const detail = this.runDetail.getSnapshot()
    if (detail.status !== 'idle' && detail.id === id) {
      return detail.status === 'ready' ? detail.data.run.homeId : detail.homeId
    }
    const list = this.runs.getSnapshot()
    return list.status === 'ready' ? list.runs.find(entry => entry.id === id)?.homeId : undefined
  }

  /** Open a Run detail, keeping the current snapshot only for the same Run. */
  openRun = async (id: string, sessionId?: string, expectedHomeId = this.displayedRunHome(id)): Promise<void> => {
    if (!this.isStaged(sessionId)) return
    const revision = ++this.runDetailRevision
    const current = this.runDetail.getSnapshot()
    if (current.status !== 'ready' || current.id !== id || current.data.run.homeId !== expectedHomeId) {
      this.runDetail.set({ status: 'loading', id, homeId: expectedHomeId })
    }
    const result = await this.rpc.call('/omt', 'run-show', { id, sessionId, expectedHomeId })
      .catch(() => ({ ok: false as const, error: { message: 'OMT connection interrupted' } }))
    if (revision !== this.runDetailRevision) return
    if (result.ok) {
      this.runDetail.set({ status: 'ready', id, data: result.value as RunDetailData })
    } else {
      this.runDetail.set({ status: 'error', id, homeId: expectedHomeId, message: errorMessage(result) })
    }
  }

  /** Back from the run detail to the run list. */
  closeRunDetail = (): void => {
    this.runDetailRevision++
    this.runDetail.set({ status: 'idle' })
  }

  /** Deep-link (doc panel run links, TICKET-0068): open the panel on the run. */
  showRunInPanel = async (id: string, sessionId?: string, expectedHomeId?: string): Promise<void> => {
    if (!this.isStaged(sessionId)) return
    this.drawerOpen.set(true)
    this.showRuns(sessionId)
    await this.openRun(id, sessionId, expectedHomeId)
  }

  /**
   * Apply a run-mutation response's fresh payload directly to the stores
   * (the host response carries the post-mutation run/item; the SSE hint
   * covers other clients). A loaded runs list is patched in place; an open
   * matching detail merges the summary (config preserved, run-control /
   * run-confirm responses carry none) and the single changed item when
   * present.
   */
  private applyRunMutation(id: string, value: { run?: RunSummary; item?: RunItemView }): void {
    const run = value.run
    if (run === undefined) return
    const list = this.runs.getSnapshot()
    if (list.status === 'ready' && list.homeId === run.homeId) {
      this.runs.set({
        status: 'ready',
        homeId: list.homeId,
        runs: list.runs.some(entry => entry.id === id)
          ? list.runs.map(entry => (entry.id === id ? run : entry))
          : [...list.runs, run],
      })
    }
    const detail = this.runDetail.getSnapshot()
    if (detail.status === 'ready' && detail.id === id && detail.data.run.homeId === run.homeId) {
      const item = value.item
      this.runDetail.set({
        status: 'ready',
        id,
        data: {
          run: { ...run, config: detail.data.run.config },
          items: item === undefined
            ? detail.data.items
            : detail.data.items.map(entry => (entry.node_id === item.node_id ? item : entry)),
        },
      })
    }
  }

  /** Run-level / row-level control (start/pause/resume/cancel/retry/remove). */
  runControl = async (id: string, action: RunControlCommand, nodeId?: string, sessionId?: string, expectedHomeId = this.displayedRunHome(id)): Promise<void> => {
    if (!this.isStaged(sessionId)) return
    const session = this.sessionRevision
    const result = await this.rpc.call('/omt', 'run-control', { id, action, ...(nodeId !== undefined ? { nodeId } : {}), sessionId, expectedHomeId })
    if (session !== this.sessionRevision) return
    if (!result.ok) {
      this.setNotice({ kind: 'error', text: errorMessage(result) })
      return
    }
    this.applyRunMutation(id, result.value as { run?: RunSummary; item?: RunItemView })
  }

  /** 确认完成 / 打回 (TICKET-0070): the awaiting_confirmation decision. */
  runConfirm = async (id: string, nodeId: string, decision: 'confirm' | 'reject', sessionId?: string, expectedHomeId = this.displayedRunHome(id)): Promise<void> => {
    if (!this.isStaged(sessionId)) return
    const session = this.sessionRevision
    const result = await this.rpc.call('/omt', 'run-confirm', { id, nodeId, decision, sessionId, expectedHomeId })
    if (session !== this.sessionRevision) return
    if (!result.ok) {
      this.setNotice({ kind: 'error', text: errorMessage(result) })
      return
    }
    this.applyRunMutation(id, result.value as { run?: RunSummary; item?: RunItemView })
    // confirm → ticket done; reject → the 待确认 badge clears. Reload the
    // ticket doc when it is the one on stage.
    const doc = this.doc.getSnapshot()
    if (doc.status === 'ready' && doc.data.node.id === nodeId && doc.sessionId === sessionId && !this.bodyEditing
      && (expectedHomeId === undefined || doc.data.homeId === expectedHomeId)) {
      await this.select(nodeId, sessionId, doc.data.scope, doc.data.homeId)
    }
  }

  /** 加入 run reentry guard (#7): set before the first await, cleared in finally. */
  private joining?: number

  /**
   * 加入 run (TICKET-0067): collect executable ticket/subticket nodes from
   * the selected node's subtree host-side; hierarchy containers stay context.
   * Zero active runs → 一键默认配置直建; exactly one → direct join;
   * several → the picker opens (non-terminal runs only — interrupted is
   * neither active nor history and accepts no new members). Host errors
   * (跨 home 拒绝) surface as an error notice.
   *
   * A fast double click must not create two duplicate runs: the first
   * joinRun sets `joining` before its first await and a concurrent call
   * returns immediately (guard-first, like pickRun).
   */
  joinRun = async (nodeId: string, sessionId?: string, expectedHomeId?: string): Promise<void> => {
    const session = this.sessionRevision
    if (this.joining === session) return
    this.joining = session
    try {
      await this.joinRunInner(nodeId, sessionId, expectedHomeId)
    } finally {
      if (this.joining === session) this.joining = undefined
    }
  }

  private async joinRunInner(nodeId: string, sessionId?: string, expectedHomeId?: string): Promise<void> {
    if (!this.isStaged(sessionId)) return
    const session = this.sessionRevision
    const result = await this.rpc.call('/omt', 'run-list', sessionId === undefined ? {} : { sessionId })
    if (session !== this.sessionRevision) return
    if (!result.ok) {
      this.setNotice({ kind: 'error', text: errorMessage(result) })
      return
    }
    const { homeId, runs } = result.value as RunListData
    if (expectedHomeId !== undefined && homeId !== expectedHomeId) {
      this.setNotice({ kind: 'error', text: 'Ticket home changed. Reopen the ticket before continuing.' })
      return
    }
    this.runs.set({ status: 'ready', homeId, runs })
    const active = runs.filter(entry => entry.active)
    if (active.length === 0) {
      const created = await this.rpc.call('/omt', 'run-create', { nodeIds: [nodeId], sessionId, expectedHomeId: homeId })
      if (session !== this.sessionRevision) return
      if (!created.ok) {
        this.setNotice({ kind: 'error', text: errorMessage(created) })
        return
      }
      const value = created.value as { run: RunSummary; added: readonly string[]; addedRunning: readonly string[]; skippedDone: number; skippedArchived: number }
      this.setNotice({
        kind: 'ok',
        key: 'run.noticeCreated',
        params: {
          run: value.run.title ?? value.run.id,
          added: value.added.length,
          running: value.addedRunning.length,
          skippedDone: value.skippedDone,
          skippedArchived: value.skippedArchived,
        },
      })
      this.applyRunMutation(value.run.id, value)
      return
    }
    if (active.length === 1 && active[0] !== undefined) {
      await this.runAddTo(active[0], nodeId, sessionId)
      return
    }
    this.runPicker.set({ nodeId, sessionId, options: active })
  }

  /** Picker choice: join the selected run. */
  pickRun = async (runId: string, sessionId?: string, expectedHomeId?: string): Promise<void> => {
    const picker = this.runPicker.getSnapshot()
    if (!this.isStaged(sessionId) || picker === undefined || picker.sessionId !== sessionId) return
    const run = picker.options.find(option => option.id === runId)
    if (!run || (expectedHomeId !== undefined && expectedHomeId !== run.homeId)) return
    this.runPicker.set(undefined)
    await this.runAddTo(run, picker.nodeId, sessionId)
  }

  cancelRunPicker = (): void => {
    this.runPicker.set(undefined)
  }

  /** run-add + result notice (加入数 / 跳过 done·archived / 重复数). */
  private async runAddTo(run: RunSummary, nodeId: string, sessionId?: string): Promise<void> {
    if (!this.isStaged(sessionId)) return
    const session = this.sessionRevision
    const result = await this.rpc.call('/omt', 'run-add', { id: run.id, nodeIds: [nodeId], sessionId, expectedHomeId: run.homeId })
    if (session !== this.sessionRevision) return
    if (!result.ok) {
      this.setNotice({ kind: 'error', text: errorMessage(result) })
      return
    }
    const value = result.value as {
      run: RunSummary
      added: readonly string[]
      addedRunning: readonly string[]
      duplicates: readonly string[]
      skippedDone: number
      skippedArchived: number
    }
    this.setNotice({
      kind: 'ok',
      key: 'run.noticeAdded',
      params: {
        run: value.run.title ?? value.run.id,
        added: value.added.length,
        running: value.addedRunning.length,
        duplicates: value.duplicates.length,
        skippedDone: value.skippedDone,
        skippedArchived: value.skippedArchived,
      },
    })
    this.applyRunMutation(run.id, value)
  }
}
