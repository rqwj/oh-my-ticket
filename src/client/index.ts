/**
 * OMT browser half. M5: assembles the client plugin — M4 '@' trigger source,
 * the ticket tree in its three presentations (left drawer and floating
 * window on shell.overlay, OMT tab on conversation.view; STORY-0006), toggle
 * buttons (header + sidebar footer), the details-panel document shadow
 * (dynamic register/dispose), the active ticket dock strip, and the omt_show
 * keyed toolview. Typing is structural (see trigger/source.ts header note);
 * reactive facts flow through the inject hooks compartment per the slot
 * discipline.
 */
import { createTicketSource, type InputTriggerSource, type RpcCaller } from './trigger/source.ts'
import { OmtController, type LayoutLike } from './controller.ts'
import { Drawer } from './components/Drawer.tsx'
import { FloatWindow } from './components/FloatWindow.tsx'
import { TicketTab } from './components/TicketTab.tsx'
import { DocOverlay, DocPanel } from './components/DocPanel.tsx'
import { ActiveDock } from './components/ActiveDock.tsx'
import { ReferencedBar } from './components/ReferencedBar.tsx'
import { ToggleButton } from './components/ToggleButton.tsx'
import { OmtShowRow } from './components/OmtShowRow.tsx'
import { TurnTickets } from './components/TurnTickets.tsx'
import { PromptSettings } from './components/PromptSettings.tsx'
import { createSnapshotStore } from '@deepseek-ai/dsh-client-store'
import { PromptSettingsModel, INITIAL_PROMPT_SETTINGS_VIEW } from './prompt-settings-model.ts'
import { OMT_PROMPT_SETTINGS_NS, type BoundSkillRow } from '../host/prompt-settings.ts'
import { en, NS, zh, type Translate } from './locales.ts'
import { omtWebRpc } from './web-rpc.ts'
// Shared tokens + badge/dot/type/status classes (single injected sheet).
import './omt-shared.css'

interface SlotsLike {
  inject(name: string, contribute: () => unknown): () => void
  register(definition: Record<string, unknown>, component: unknown): () => void
}

/** Locale dictionary service (dsh-client-locale; structural subset). */
interface LocaleLike {
  register(ns: string, dicts: Record<string, Record<string, string>>): () => void
  /** Bound translate for one namespace (stable identity, live lookups). */
  bind(ns: string): (key: string, params?: Record<string, unknown>) => string
}

interface ClientContextLike {
  slots: SlotsLike
  effect(body: () => () => void): void
  inject(services: string[], register: (ctx: PromptContext) => void): void
  connection: { rpc: RpcCaller }
  inputTriggers: { registerSource(source: InputTriggerSource): () => void }
  layout: Partial<LayoutLike>
  locale: LocaleLike
}

export const inject = ['slots', 'connection', 'inputTriggers', 'layout', 'locale']

export function apply(ctx: ClientContextLike): void {
  const rpc = omtWebRpc(ctx.connection.rpc)
  const layout = typeof ctx.layout.openDetails === 'function' && typeof ctx.layout.closeDetails === 'function'
    ? ctx.layout as LayoutLike
    : undefined
  const controller = new OmtController(rpc, layout)
  ctx.effect(() => {
    controller.connectEvents()
    return () => controller.dispose()
  })

  // zh/en dictionaries for every 'omt' slot entry (locale: NS below puts the
  // framework-synthesized `t` seat on each component's props).
  ctx.locale.register(NS, { zh, en })

  // M4: '@' ticket reference source; successful serializations feed the
  // turn-tail related list. The bound translate localizes the serialized
  // block's labels (they land in the submitted message).
  ctx.inputTriggers.registerSource(
    createTicketSource(rpc, (sessionId, summary) => {
      if (sessionId !== undefined) controller.noteRelated(sessionId, [summary])
    }, ctx.locale.bind(NS) as Translate, () => controller.currentSessionId),
  )

  // Run 区块 (STORY-0013): the five run hooks + eleven run callbacks every
  // run-capable slot registration shares. Spread into each inject closure.
  const runInject = () => ({
    hooks: {
      runs: controller.runs,
      runDetail: controller.runDetail,
      runPicker: controller.runPicker,
      notice: controller.notice,
      panelSection: controller.panelSection,
    },
    callbacks: {
      showRuns: controller.showRuns,
      showTickets: controller.showTickets,
      refreshRuns: controller.refreshRuns,
      openRun: controller.openRun,
      closeRunDetail: controller.closeRunDetail,
      showRunInPanel: controller.showRunInPanel,
      runControl: controller.runControl,
      runConfirm: controller.runConfirm,
      joinRun: controller.joinRun,
      pickRun: controller.pickRun,
      cancelRunPicker: controller.cancelRunPicker,
    },
  })

  // Tree overlay presentations (STORY-0006): the drawer and the floating
  // window share the panel-open fact (drawerOpen) and the panelMode gate —
  // exactly one renders at a time, so switching modes mid-session swaps the
  // shell while the tree/filter state carries over. The shared inject
  // compartment below feeds both shells.
  const overlayInject = () => {
    const run = runInject()
    return {
      hooks: {
        drawerOpen: controller.drawerOpen,
        panelMode: controller.panelMode,
        tree: controller.tree,
        active: controller.active,
        drawerWidth: controller.drawerWidth,
        collapsed: controller.collapsed,
        floatPos: controller.floatPos,
        floatSize: controller.floatSize,
        ...run.hooks,
      },
      setDrawerWidth: controller.setDrawerWidth,
      setFloatPos: controller.setFloatPos,
      setFloatSize: controller.setFloatSize,
      setPanelMode: controller.setPanelMode,
      toggleCollapsed: controller.toggleCollapsed,
      toggleDrawer: controller.toggleDrawer,
      noteSession: controller.noteSession,
      refreshTree: controller.refreshTree,
      reindex: controller.reindex,
      loadFilters: controller.loadFilters,
      saveFilters: controller.saveFilters,
      select: controller.select,
      archive: (id: string, sessionId?: string) => controller.setArchived(id, true, sessionId),
      createNode: controller.createNode,
      expandIds: controller.expandIds,
      ...run.callbacks,
    }
  }

  // Left side drawer (frame-wide overlay).
  ctx.slots.inject('shell.overlay', () =>
    ctx.slots.register({
      name: 'shell.overlay',
      id: 'omt-drawer',
      order: 50,
      locale: NS,
      inject: overlayInject,
    }, Drawer))

  // Floating window (frame-wide overlay, mode-gated against the drawer).
  ctx.slots.inject('shell.overlay', () =>
    ctx.slots.register({
      name: 'shell.overlay',
      id: 'omt-float',
      order: 51,
      locale: NS,
      inject: overlayInject,
    }, FloatWindow))

  // Third presentation: the OMT tab in the conversation view ring, beside
  // Chat | Trajectory (session scope — the framework hands over sessionId).
  // Registered dynamically (TICKET-0040): the controller disposes the entry
  // while the floating window owns the ticket list, dropping the tab from
  // the ring; the shell falls back to Chat for any session staged on it.
  controller.attachViewTab(() =>
    ctx.slots.inject('conversation.view', () =>
      ctx.slots.register({
        name: 'conversation.view',
        id: 'omt',
        order: 20,
        label: 'OMT',
        locale: NS,
        inject: () => {
          const run = runInject()
          return {
            hooks: {
              tree: controller.tree,
              active: controller.active,
              collapsed: controller.collapsed,
              ...run.hooks,
            },
            toggleCollapsed: controller.toggleCollapsed,
            refreshTree: controller.refreshTree,
            reindex: controller.reindex,
            loadFilters: controller.loadFilters,
            saveFilters: controller.saveFilters,
            select: controller.select,
            archive: (id: string, sessionId?: string) => controller.setArchived(id, true, sessionId),
            createNode: controller.createNode,
            expandIds: controller.expandIds,
            setPanelMode: controller.setPanelMode,
            openPanel: controller.openPanel,
            ...run.callbacks,
          }
        },
      }, TicketTab)))

  // Drawer toggle buttons: session header + sidebar footer.
  const toggleInject = () => ({
    hooks: { drawerOpen: controller.drawerOpen },
    toggleDrawer: controller.toggleDrawer,
  })
  ctx.slots.inject('conversation.session.header.actions', () =>
    ctx.slots.register(
      { name: 'conversation.session.header.actions', id: 'omt-toggle', order: 90, locale: NS, inject: toggleInject },
      ToggleButton,
    ))
  ctx.slots.inject('sidebar.footer.action', () =>
    ctx.slots.register(
      { name: 'sidebar.footer.action', id: 'omt-toggle', order: 90, locale: NS, inject: toggleInject },
      ToggleButton,
    ))

  // Referenced tickets strip (full titles, clickable → details panel).
  ctx.slots.inject('conversation.input.dock', () =>
    ctx.slots.register({
      name: 'conversation.input.dock',
      id: 'omt-refs',
      order: 40,
      locale: NS,
      inject: () => ({
        hooks: { summaries: controller.summaries },
        ensureSummaries: controller.ensureSummaries,
        select: controller.select,
      }),
    }, ReferencedBar))

  // Active ticket strip above the composer.
  ctx.slots.inject('conversation.input.dock', () =>
    ctx.slots.register({
      name: 'conversation.input.dock',
      id: 'omt-active',
      order: 50,
      locale: NS,
      inject: () => ({
        hooks: { active: controller.active },
        select: controller.select,
        clearActive: controller.clearActive,
      }),
    }, ActiveDock))

  // Modern Web shells have no details slot. A document overlay works even
  // without a staged session and does not take over the host's right sidebar.
  const docSlot = layout ? 'details' : 'shell.overlay'
  controller.attachDetailsShadow(() =>
    ctx.slots.inject(docSlot, () =>
      ctx.slots.register({
        name: docSlot,
        ...(layout ? { priority: -10 } : { id: 'omt-doc', order: 60 }),
        locale: NS,
        inject: () => {
          const run = runInject()
          return {
            hooks: {
              doc: controller.doc,
              ...run.hooks,
            },
            executeTicket: controller.executeTicket,
            closeDoc: controller.closeDoc,
            setStatus: controller.setStatus,
            setArchived: controller.setArchived,
            rename: controller.rename,
            setPriority: controller.setPriority,
            appendNote: controller.appendNote,
            saveBody: controller.saveBody,
            setBodyEditing: controller.setBodyEditing,
            select: controller.select,
            forget: controller.forget,
            ...run.callbacks,
          }
        },
      }, layout ? DocPanel : DocOverlay)))

  // omt_show tool result renders as a markdown document.
  ctx.slots.inject('tool.call.toolview', () =>
    ctx.slots.register({ name: 'tool.call.toolview', key: 'omt_show', locale: NS }, OmtShowRow))

  // The session-scoped turn tail is a list. TurnTickets renders nothing
  // when the framework's session has no related tickets.
  ctx.slots.inject('conversation.chat.turnTail', () =>
    ctx.slots.register({
      name: 'conversation.chat.turnTail',
      id: 'omt-related',
      order: 20,
      locale: NS,
      inject: () => ({
        hooks: { related: controller.related },
        select: controller.select,
        refreshRelated: controller.refreshRelated,
      }),
    }, TurnTickets))

  // Default Web profiles can omit settingsScope. Only the prompt editor
  // depends on that service, so its lifetime belongs to a child fiber.
  ctx.inject(['settingsScope', 'slots', 'locale'], scoped => registerPromptSettings(scoped, controller, rpc))
}

interface PromptContext {
  slots: SlotsLike
  locale: LocaleLike
  settingsScope: {
    bind(spec: { namespace: string }): {
      getSnapshot(): { value: { extraPrompt?: string; boundSkillNames?: string[] } | undefined }
      mutate(ops: readonly { op: 'set'; path: string[]; value: string | string[] }[]): Promise<void>
    }
  }
}

function registerPromptSettings(ctx: PromptContext, controller: OmtController, rpc: RpcCaller): void {
  const promptView = createSnapshotStore(INITIAL_PROMPT_SETTINGS_VIEW)
  const promptSettings = ctx.settingsScope.bind({ namespace: OMT_PROMPT_SETTINGS_NS })
  const promptModel = new PromptSettingsModel(
    async () => {
      const sessionId = controller.currentSessionId
      const result = await rpc.call('/omt', 'skills', sessionId === undefined ? {} : { sessionId })
      if (!result.ok) throw new Error(result.error.message)
      const value = result.value as { extraPrompt: string; skills: BoundSkillRow[] }
      return { extraPrompt: value.extraPrompt, skills: value.skills }
    },
    async next => {
      const ops: { op: 'set'; path: string[]; value: string | string[] }[] = []
      if (next.extraPrompt !== undefined) ops.push({ op: 'set', path: ['extraPrompt'], value: next.extraPrompt })
      if (next.boundSkillNames !== undefined) ops.push({ op: 'set', path: ['boundSkillNames'], value: next.boundSkillNames })
      await promptSettings.mutate(ops)
      const persisted = promptSettings.getSnapshot().value
      if (persisted === undefined
        || (next.extraPrompt !== undefined && persisted.extraPrompt !== next.extraPrompt)
        || (next.boundSkillNames !== undefined && JSON.stringify(persisted.boundSkillNames) !== JSON.stringify(next.boundSkillNames))) {
        throw new Error('settings write was not accepted by the Host')
      }
    },
    view => { promptView.set(view) },
  )
  ctx.slots.inject('settings.section', () =>
    ctx.slots.register({
      name: 'settings.section',
      id: 'omt-prompt',
      order: 80,
      label: () => ctx.locale.bind(NS)('settings.nav'),
      locale: NS,
      inject: () => ({
        hooks: { view: promptView },
        setDraftExtra: promptModel.setDraftExtra.bind(promptModel),
        setExtraPrompt: (value: string) => { void promptModel.setExtraPrompt(value) },
        toggle: (name: string) => { void promptModel.toggle(name) },
        retry: () => { void promptModel.load() },
      }),
    }, PromptSettings))
}
