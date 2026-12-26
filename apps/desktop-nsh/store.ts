import { computed, signal } from 'nsh'
import type { TranscriptEvent } from '../desktop-shared/transcript'
import type {
  HomeInfo,
  NodeType,
  NodeStatus,
  RunControlAction,
  RunItemView,
  RunView,
  TreeNode,
} from '../../packages/client-ts/src/generated/common'
import type {
  CreateNodeResult,
  GetNodeResult,
  ListKnownHomesResult,
  NodeChanges,
  RunCreateResult,
  RunGetResult,
  RunListResult,
  TreeResult,
} from '../../packages/client-ts/src/generated/commands'
import type { Call } from './bridge'

export type Page = '工单' | '运行批次' | 'Agents' | 'GitHub' | '设置'
interface Session {
  sample?: boolean
  homes: HomeInfo[]
  selected?: string
  daemon: { generation: number; endpoint: string; running: boolean }
  version: string
}
export interface Exec {
  name: string
  harness: string
  status: string
  execId: string
  nodeId?: string
  runId?: string
  mode: string
  role: string
  canResume?: boolean
  model?: string
  startedAt: string
  tokens?: number
  exitCode?: number
  killReason?: string
  failureDetail?: string
}
interface Harness {
  id: string
  label: string
  enabled: boolean
  installed: boolean
  unattendedFlag: string[]
  detectedVersion?: string
  workerUnsupported?: string
  masterUnsupported?: string
}
// Private NSH projections of the shared daemon results.
interface NodeDetail extends GetNodeResult {
  allowedChildTypes: NodeType[]
  canCreateRun: boolean
}
type RunControl = Exclude<RunControlAction, 'retry' | 'remove'>
interface RunDetail extends RunGetResult {
  allowedControls?: RunControl[]
  items: (RunItemView & { canReview?: boolean; canRetry?: boolean })[]
}

// The bridge distinguishes ordinary human review from GitHub verification.
function reviewableItems(detail: RunDetail, homeId: string, runId: string) {
  if (detail.executionRestricted || detail.run.runId !== runId
    || (detail.run.homeId !== undefined && detail.run.homeId !== homeId)) return []
  return detail.items.filter((item) =>
    item.canReview && item.runId === runId && (item.homeId === undefined || item.homeId === homeId),
  )
}

interface DispatchPreferences {
  defaultHarness?: string
  models?: Record<string, string>
}
export interface HarnessModel {
  id: string
  group: string | null
}
export interface Policy {
  allowFromCli: boolean
  allowFromMcp: boolean
  harnesses: string[]
  maxConcurrent: number
  maxDurationSec: number
}
interface Settings {
  desktopMaxDurationSec: number | null
  interactiveMaxDurationSec: number | null
  terminalMasterDispatch: boolean
}
interface Screen {
  ready: boolean
  alive: boolean
  data: string
  reset: boolean
  notice: string
}

export const statuses: Record<NodeStatus, string> = {
  open: '待处理',
  in_progress: '进行中',
  blocked: '阻塞',
  done: '已完成',
  skipped: '跳过',
}
export const statusKeys = Object.keys(statuses) as NodeStatus[]

export function treeRows(
  trees: TreeNode[],
  query: string,
  status: string,
  archived: boolean,
  folded: string[],
) {
  const term = query.trim().toLowerCase()
  const rows: { node: TreeNode; depth: number }[] = []
  function visit(node: TreeNode, depth: number) {
    const match =
      (!node.archived || archived) &&
      (!status || node.status === status) &&
      (!term || (node.nodeId + ' ' + node.title).toLowerCase().includes(term))
    const index = rows.length
    if (match) rows.push({ node, depth })
    if (term || status || !folded.includes(node.nodeId)) {
      node.children?.forEach((child) => visit(child, depth + 1))
    }
    if (!match && rows.length > index) rows.splice(index, 0, { node, depth })
  }
  trees.forEach((root) => visit(root, 0))
  return rows
}

export function homeName(home: Pick<HomeInfo, 'kind' | 'path' | 'name'>) {
  return home.kind === 'global'
    ? '全局工单'
    : home.path
        ?.replace(/\/?\.omt\/?$/, '')
        .split('/')
        .pop() || home.name
}

export function createStore(call: Call) {
  const session = signal<Session>()
  const known = signal<ListKnownHomesResult['homes']>([])
  const home = signal<HomeInfo>()
  const page = signal<Page>('工单')
  const githubEntry = signal<'links' | 'history'>()
  const busy = signal(false)
  const error = signal('')
  const note = signal('')
  const adding = signal(false)
  const trees = signal<TreeNode[]>([])
  const detail = signal<NodeDetail>()
  const filter = signal('')
  const query = signal('')
  const archived = signal(false)
  const folded = signal<string[]>([])
  const rows = computed(() => treeRows(trees(), query(), filter(), archived(), folded()))
  const editor = signal<{ type: NodeType; choices?: NodeType[]; parentId?: string; edit?: NodeDetail }>()
  const runs = signal<RunView[]>([])
  const run = signal<RunDetail>()
  const execs = signal<Exec[]>([])
  const picked = signal('')
  const selected = computed(() => execs().find((e) => e.execId === picked()))
  const tail = signal<{ execId: string; events: TranscriptEvent[] }>()
  const awaiting = signal<{ execId: string; count: number }>()
  const empty: TranscriptEvent[] = []
  const transcript = (id: string) => {
    const current = tail()
    return current?.execId === id ? current.events : empty
  }
  const terminal = signal('')
  const harnesses = signal<Harness[]>([])
  const dispatchPreferences = signal<DispatchPreferences>({})
  const launch = signal<'worker' | 'master'>()
  const settings = signal<Settings>()
  const masterDispatchReady = signal(false)
  const policy = signal<Policy>()
  const confirm = signal<{ label: string; action: () => Promise<void> }>()
  let revision = 0
  let polling = false

  const here = <T>(method: string, data: object = {}) => call<T>(method, { ...data, homeId: home()!.homeId })

  function confirmTarget(
    currentId: () => string | undefined,
    label: (id: string) => string,
    action: (id: string) => Promise<void>,
  ) {
    const homeId = home()?.homeId
    const id = currentId()
    if (busy() || !homeId || !id) return
    confirm.set({
      label: label(id),
      action: async () => {
        if (home()?.homeId !== homeId || currentId() !== id) {
          throw new Error('工作区或操作对象已更改，请重新确认。')
        }
        await action(id)
      },
    })
  }
  function confirmInHome(label: string, action: () => Promise<void>) {
    confirmTarget(
      () => home()?.homeId,
      () => label,
      action,
    )
  }

  // A user action owns navigation until its writes and follow-up reads finish.
  // Invalidate older background snapshots even when the action fails.
  async function act(action: () => Promise<void>) {
    if (busy()) return
    revision++
    busy.set(true)
    error.set('')
    note.set('')
    confirm.set(undefined)
    try {
      await action()
    } catch (e) {
      error.set(String(e))
    } finally {
      busy.set(false)
    }
  }

  async function refresh() {
    const token = revision
    switch (page()) {
      case '工单': {
        const tree = await here<TreeResult>('node/tree')
        const id = detail()?.node.nodeId
        if (revision !== token) return
        trees.set(tree.trees)
        if (!editor()) {
          const next = id ?? rows()[0]?.node.nodeId
          const result = next ? await here<NodeDetail>('node/get', { nodeId: next }) : undefined
          if (revision === token) detail.set(result)
        }
        break
      }
      case '运行批次': {
        const list = await here<RunListResult>('run/list')
        if (revision !== token) return
        runs.set(list.runs)
        const runId = run()?.run.runId ?? list.runs[0]?.runId
        const result = runId ? await here<RunDetail>('run/get', { runId }) : undefined
        if (revision === token) run.set(result)
        break
      }
      case 'Agents': {
        const list = await here<{ execs: Exec[]; corrupt: boolean }>('exec/list')
        if (revision !== token) return
        execs.set(list.execs)
        if (list.corrupt) error.set('部分 Agent 记录损坏或尚未迁移，列表可能不完整。')
        if (!selected()) picked.set(list.execs[0]?.execId ?? '')
        const execId = picked()
        const previous = transcript(execId)
        const runId = selected()?.mode === 'headless' && selected()?.runId
        const events =
          execId && selected()?.mode === 'headless'
            ? await here<TranscriptEvent[]>('exec/tail', { execId })
            : empty
        // Execution records are append-only. Preserve the view (and selection)
        // if polling returned the same tail.
        if (
          revision === token &&
          (tail()?.execId !== execId ||
            previous.length !== events.length ||
            previous.at(-1)?.seq !== events.at(-1)?.seq)
        ) {
          tail.set({ execId, events })
        }
        if (runId && revision === token) {
          const batch = await here<RunDetail>('run/get', { runId }).catch(() => undefined)
          if (revision === token)
            awaiting.set({ execId, count: batch ? reviewableItems(batch, home()!.homeId, runId).length : 0 })
        }
        break
      }
      case '设置': {
        const result = await here<{ settings: Settings; warning?: string; masterDispatchReady: boolean }>(
          'settings/get',
        )
        masterDispatchReady.set(result.masterDispatchReady === true)
        settings.set(result.settings)
        policy.set(undefined)
        if (result.warning) error.set(result.warning)
        await loadHarnesses()
        policy.set(await call<Policy>('policy/get'))
      }
    }
  }

  async function poll() {
    if (
      confirm() ||
      terminal() ||
      busy() ||
      polling ||
      !home() ||
      editor() ||
      launch() ||
      page() === '设置' ||
      page() === 'GitHub' ||
      error()
    )
      return
    const token = revision
    polling = true
    try {
      await refresh()
    } catch (e) {
      if (token === revision) error.set(String(e))
    } finally {
      polling = false
    }
  }

  async function detach() {
    if (terminal()) {
      terminal.set('')
      await call('terminal/detach')
    }
  }
  async function navigate(next: Page, entry?: 'links' | 'history') {
    await detach()
    editor.set(undefined)
    launch.set(undefined)
    adding.set(false)
    githubEntry.set(entry)
    page.set(next)
    await refresh()
  }
  async function selectHome(next: HomeInfo) {
    await detach()
    home.set(next)
    masterDispatchReady.set(false)
    settings.set(undefined)
    trees.set([])
    runs.set([])
    run.set(undefined)
    execs.set([])
    picked.set('')
    tail.set(undefined)
    awaiting.set(undefined)
    detail.set(undefined)
    filter.set('')
    folded.set([])
    query.set('')
    archived.set(false)
    await navigate('工单')
  }
  async function connect(path?: string) {
    const info = path ? await call<Session>('home/declare', { path }) : await call<Session>('session/open')
    session.set(info)
    const next =
      info.homes.find((h) => h.homeId === (info.selected || home()?.homeId)) ??
      info.homes.find((h) => h.kind === 'global') ??
      info.homes[0]
    if (!next) throw new Error('没有可用的工作区')
    await selectHome(next)
    known.set(
      (await call<ListKnownHomesResult>('home/list-known')).homes.filter((h) => !h.open && !h.missing),
    )
  }
  async function openNode(nodeId: string) {
    const result = await here<NodeDetail>('node/get', { nodeId })
    editor.set(undefined)
    detail.set(result)
    if (page() !== '工单') await navigate('工单')
  }
  async function save(title: string, body: string, type: NodeType) {
    const form = editor()!
    if (!title.trim()) throw new Error('请输入标题')
    if (form.edit) {
      const previous = form.edit.displayBody ?? form.edit.body
      await update({ title: title.trim(), ...(body !== previous ? { body } : {}) }, form.edit)
    } else {
      const created = await here<CreateNodeResult>('node/create', {
        title: title.trim(),
        body,
        type,
        parentId: form.parentId,
      })
      editor.set(undefined)
      query.set('')
      filter.set('')
      folded.set([])
      await openNode(created.node.nodeId)
      await refresh()
    }
  }
  async function update(changes: NodeChanges, current = detail()!) {
    await here('node/update', {
      nodeId: current.node.nodeId,
      changes,
      expectedRevision: current.node.revision,
    })
    editor.set(undefined)
    await refresh()
  }
  async function archive(nodeId: string) {
    await here('node/archive', { nodeId })
    detail.set(undefined)
    await refresh()
  }
  async function createRun() {
    const node = detail()!.node
    const result = await here<RunCreateResult>('run/create', { nodeIds: [node.nodeId], title: node.title })
    run.set(result)
    await navigate('运行批次')
  }
  async function control(
    runId: string,
    action: RunControl | 'approve' | 'reject' | 'retry',
    nodeId?: string,
  ) {
    if (action === 'approve') await here('run/report', { runId, nodeId, outcome: 'done', note: '人工确认' })
    else if (action === 'reject') {
      const homeId = home()!.homeId
      const current = await here<RunDetail>('run/get', { runId })
      if (home()?.homeId !== homeId || run()?.run.runId !== runId || current.run.runId !== runId
        || (current.run.homeId !== undefined && current.run.homeId !== homeId)) return
      run.set(current)
      if (!reviewableItems(current, homeId, runId).some((item) => item.nodeId === nodeId)) return
      await here('node/update', { nodeId, changes: { status: 'open' } })
    } else await here('run/control', { runId, action, nodeId })
    await refresh()
  }
  async function loadHarnesses() {
    harnesses.set((await call<{ harnesses: Harness[] }>('harness/list')).harnesses)
  }
  async function openWorker() {
    await loadHarnesses()
    dispatchPreferences.set(await here<DispatchPreferences>('harness/preferences').catch(() => ({})))
    launch.set('worker')
  }
  async function listModels(harness: string) {
    return (await call<{ models: HarnessModel[] }>('harness/models', { harness })).models
  }
  async function attach(execId: string) {
    await detach()
    await here('terminal/attach', { execId })
    terminal.set(execId)
  }
  async function start(harness: string, model: string, unattended: boolean, resume?: string) {
    const interactive = launch() === 'master' || !!resume
    const result = await here<{ execId: string; warnings: string[] }>(
      resume ? 'terminal/resume' : interactive ? 'terminal/open' : 'exec/start',
      { harness, model, unattended, nodeId: detail()?.node.nodeId, execId: resume },
    )
    picked.set(result.execId)
    note.set(result.warnings.join(' · '))
    await navigate('Agents')
    if (interactive) await attach(result.execId)
  }
  const readTerminal = () => call<Screen>('terminal/read', { execId: terminal() })
  async function send(method: string, data: object) {
    const execId = terminal()
    if (!execId) return
    try {
      await call(method, { execId, ...data })
    } catch (e) {
      if (terminal() === execId) error.set(String(e))
    }
  }
  const input = (text: string) => send('terminal/input', { text })
  const resize = (size: { cols: number; rows: number }) => send('terminal/resize', size)
  async function stop(execId: string) {
    await here('exec/stop', { execId })
    await detach()
    await refresh()
  }
  async function stopAll() {
    const result = await here<{ signaled: number; errors: string[] }>('exec/stop-all')
    note.set('已向 ' + result.signaled + ' 个会话发送停止信号')
    if (result.errors.length) error.set(result.errors.join(' · '))
    await refresh()
  }
  async function savePolicy(value: Policy) {
    policy.set(await call<Policy>('policy/set', value))
    note.set('派发策略已保存。')
  }
  async function pick(execId: string) {
    await detach()
    picked.set(execId)
    await refresh()
  }
  async function configure(patch: Partial<Settings>) {
    settings.set(await here<Settings>('settings/set', patch))
    note.set('设置已保存，对新会话生效。')
  }
  return {
    session,
    known,
    home,
    page,
    githubEntry,
    busy,
    error,
    note,
    adding,
    trees,
    detail,
    filter,
    query,
    archived,
    folded,
    rows,
    editor,
    runs,
    run,
    execs,
    selected,
    transcript,
    awaitingCount: (execId: string) => (awaiting()?.execId === execId ? awaiting()!.count : 0),
    reviewRun: async () => {
      const runId = selected()?.runId
      if (!runId) return
      run.set(await here<RunDetail>('run/get', { runId }))
      await navigate('运行批次')
    },
    terminal,
    readTerminal,
    resize,
    harnesses,
    launch,
    settings,
    masterDispatchReady,
    confirm,
    confirmInHome,
    confirmTarget,
    act,
    refresh,
    poll,
    navigate,
    selectHome,
    connect,
    openNode,
    save,
    update,
    archive,
    createRun,
    control,
    loadHarnesses,
    dispatchPreferences,
    openWorker,
    listModels,
    start,
    attach,
    input,
    detach,
    stop,
    stopAll,
    pick,
    configure,
    policy,
    savePolicy,
    enable: async (id: string, enabled: boolean) => {
      await call('harness/enable', { id, enabled })
      await loadHarnesses()
    },
    openRun: async (runId: string) => run.set(await here<RunDetail>('run/get', { runId })),
  }
}
export type Store = ReturnType<typeof createStore>
