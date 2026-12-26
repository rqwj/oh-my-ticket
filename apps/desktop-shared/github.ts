// Presentation state shared by both native shells. The Rust operator owns
// permissions, eligibility, identity matching, and all wire mutations.
import type {
  GitHubAttempt as Attempt,
  GitHubBinding as Binding,
  GitHubConfirmResult as ConfirmResult,
  GitHubDiscardResult as DiscardResult,
  GitHubInbox as Inbox,
  GitHubIssueSource as Source,
  GitHubPreview as Plan,
  GitHubProject as Project,
  GitHubStateResult as State,
  GitHubTicketSpec as Spec,
} from '../../packages/client-ts/src/generated/commands'

export const sections = {
  import: '导入 Issue',
  inbox: '收件箱',
  links: '关联票',
  history: '派工记录',
  config: '项目',
} as const
export type Section = keyof typeof sections
export type GitHubCall = (params: Record<string, unknown>) => Promise<unknown>
export type GitHubButton = {
  label: string
  tone?: 'primary' | 'danger'
  run: () => Promise<void>
}
export type GitHubField = { key: string; label: string; hint: string; value: string; multi?: boolean }
export type GitHubRow = {
  title: string
  info?: string
  text?: string
  actions?: GitHubButton[]
  tone?: 'notice' | 'warning' | 'ok'
}
interface Content {
  title: string
  hint: string
  rows: GitHubRow[]
  fields?: GitHubField[]
  actions: GitHubButton[]
}
export interface GitHubPage extends Content {
  tab: Section
  busy: boolean
  error: string
  message: string
  formKey: number
}
type Home = { homeId: string; path?: string; kind?: string }
type Params = Record<string, unknown>
type Target = { nodeId: string } | { reference: string }
type Issue = { source: Source; title: string; body: string }
type Link = {
  action: 'create' | 'attach' | 'accept'
  nodeId?: string
  parentId?: string
  ticketTitle: string
  receipt: string
  changes?: string[]
  issue: Issue
  project: Project
}
type Status = { attempt: Attempt; patchPath?: string; patchUnavailable?: boolean }
const reviewActions = {
  configure: { label: '启用项目', next: 'import' },
  disable: { label: '停用项目', next: 'config' },
  unlink: { label: '解绑', next: 'links' },
  localize: { label: '覆盖并转为本地工单', next: 'links' },
} as const
type ReviewAction = keyof typeof reviewActions
type Mode =
  | { kind: 'list'; existingAttemptId?: string }
  | { kind: 'link'; link: Link; params: Params }
  | { kind: 'review'; action: ReviewAction; params: Params; receipt: string; warning: string; project?: Project }
  | { kind: 'draft'; target: Target; issue: Issue }
  | { kind: 'consent'; target: Target; issue: Issue; preview: Plan; project: Project; warning: string }
  | { kind: 'status'; result: Status; stopping?: boolean }
  | { kind: 'rewrite'; nodeId: string }
type Effect = () => void | Promise<void>
type Options = {
  home: Home
  call: GitHubCall
  openAt?: Section
  selectedId?: string
  onChanged: () => void
  openTicket: (nodeId: string) => void
}
const labels: Record<Attempt['state'], string> = {
  queued: '排队中',
  running: 'Pi 执行中',
  reported: '已提交候选，独立检查中',
  stopping: '停止中',
  unknown: '结果未知，请核对执行记录',
  stopped: '已停止',
  failed: '执行失败',
  verificationFailed: '验收失败',
  verified: '检查通过，等待人工复核',
}
const names: Record<string, string> = {
  titleOrBody: '标题或正文',
  repository: '仓库名称',
  open: '开关状态',
  ready: '就绪标签',
  private: '可见性',
}
const reasons: Record<string, string> = {
  authorizationChanged: '工单或授权已变化',
  sourceChanged: 'Issue 已变化',
  sourceUnavailable: '来源暂时不可用',
  launchFailed: '启动失败',
  validatorFailed: '无法运行验收脚本',
  workerFailed: '请检查 Pi 安装、登录和模型',
  proposalRejected: '候选不符合文件或格式限制',
  policyChanged: '本机策略已变化',
  baselineChanged: 'Git 基线已变化',
  deadline: '已超时',
  receiptLost: '回执丢失，请勿重复派工',
  projectChanged: '项目已变化',
  checkFailed: '检查未通过',
  workspaceUnavailable: '工作区不可用',
  stopped: '已请求停止',
  interrupted: '执行中断',
}
const ref = (s: Source) => s.repository + '#' + s.number
const sameIssue = (a: Source, b: Source) => a.repositoryId === b.repositoryId && a.issueId === b.issueId
const titleKey = (s: Source) => [s.repositoryId, s.issueId, s.contentHash].join(':')
function date(ms?: number) {
  if (ms == null || ms === 0) return '尚未读取'
  const time = new Date(ms)
  if (!Number.isFinite(time.getTime())) return '时间无效'
  return time.toISOString().slice(0, 19).replace('T', ' ') + ' UTC'
}
const lines = (...parts: (string | false | undefined)[]) => parts.filter(Boolean).join('\n')
const active = (a: Attempt) => ['queued', 'running', 'reported', 'stopping'].includes(a.state)
// Reconnecting the native bridge recreates the panel. Keep only unresolved
// IDs in this process, scoped to their home, until checked or dismissed.
const unresolved = new Map<string, Set<string>>()
export const plain = (text: string) =>
  text.replace(/[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/g, '�')
function sourceRows(issue: Issue, summary = false): GitHubRow[] {
  const s = issue.source
  const url = 'https://github.com/' + s.repository + '/issues/' + s.number
  return [
    {
      title: ref(s),
      info: lines(
        [
          s.private ? '私有仓库' : '公开仓库',
          s.open ? '开放' : '已关闭',
          s.ready ? 'omt:ready' : '无就绪标签',
        ].join('   ·   '),
        url,
      ),
    },
    {
      title: plain(issue.title),
      info: 'GitHub 原文，仅供核对',
      text: summary ? undefined : plain(issue.body) || '（正文为空）',
    },
  ]
}
function scopeRow(spec: Spec, base: string): GitHubRow {
  return {
    title: 'Pi  ·  ' + (spec.model || '本机默认模型') + '  ·  ' + spec.maxDurationSec + ' 秒',
    info: lines('允许修改  ' + spec.paths.join('、'), '独立验收  ' + spec.check, 'Git 基线  ' + base),
    text: spec.goal,
  }
}

export function createGitHubDesk({ home, call, selectedId, onChanged, openTicket, openAt }: Options) {
  const root = home.kind === 'workspace' ? (home.path ?? '').replace(/\/\.omt\/?$/, '') : ''
  const global = home.kind === 'global'
  const globalHint = '全局工单可导入和关联。派工请在仓库根目录下的 .omt 工作区配置项目。'
  const parent = selectedId?.match(/^(STORY|SUBSTORY)-/) ? selectedId : ''
  const initial = () => ({
    repository: '',
    codeDir: root,
    parentId: parent,
    reference: '',
    nodeId: '',
    goal: '',
    paths: '',
    check: '',
    duration: '600',
    model: '',
    title: '',
    body: '',
  })
  let draft: Record<string, string> = initial()
  let data: State | undefined
  const pending = () => unresolved.get(home.homeId)
  function clearReminder(id: string) {
    const ids = pending()
    if (ids?.delete(id) && !ids.size) unresolved.delete(home.homeId)
  }
  let tab: Section = pending()?.size ? 'history' : 'import'
  let mode: Mode = { kind: 'list' }
  let error = '',
    message = '',
    busy = false,
    formKey = 0,
    version = 0,
    offset = 0
  let update: ((p: GitHubPage) => void) | undefined
  let timer: ReturnType<typeof setTimeout> | undefined
  let stateRead = 0
  const titles = new Map<string, string>()
  const text = (key: string) => draft[key]?.trim() ?? ''
  const field = (key: string, label: string, hint: string, multi?: boolean): GitHubField => ({
    key,
    label,
    hint,
    multi,
    value: draft[key] ?? '',
  })
  const change = (next: Mode) => {
    mode = next
    formKey++
  }
  function list(section: Section) {
    tab = section
    offset = 0
    change({ kind: 'list' })
  }
  function publish() {
    const content = page()
    current = { ...content, tab, error, message, busy, formKey }
    update?.(current)
    clearTimeout(timer)
    if (
      update &&
      !busy &&
      !error &&
      mode.kind === 'status' &&
      !mode.stopping &&
      active(mode.result.attempt)
    ) {
      const at = version
      const id = mode.result.attempt.attemptId
      timer = setTimeout(() => void poll(at, id), 2200)
    }
  }
  // The visible controls stay live until a heartbeat has actually returned.
  async function poll(at: number, id: string) {
    if (version !== at || mode.kind !== 'status' || mode.stopping || mode.result.attempt.attemptId !== id)
      return
    try {
      await status(id)
    } catch (e) {
      if (version === at) error = e instanceof Error ? e.message : String(e)
    }
    if (version === at) {
      version++
      publish()
    }
  }
  function request<T>(action: string, params: Params = {}): Promise<T> {
    return call({ ...params, action, homeId: home.homeId }) as Promise<T>
  }
  // Each callback belongs to exactly one view generation. A double click or
  // a response arriving after a workspace change cannot submit a new request.
  async function ask<T>(action: string, params: Params = {}): Promise<T> {
    const at = version
    const reply = await request<T>(action, params)
    if (version !== at || !update) throw new Error('工作区已切换')
    return reply
  }
  async function perform(task: Effect) {
    if (!update || busy) return
    const at = ++version
    busy = true
    error = ''
    message = ''
    publish()
    try {
      await task()
    } catch (e) {
      if (version === at) error = e instanceof Error ? e.message : String(e)
    } finally {
      if (version === at) {
        busy = false
        publish()
      }
    }
  }
  function button(label: string, task: Effect, tone?: GitHubButton['tone']): GitHubButton {
    const at = version
    return {
      label,
      tone,
      run: async () => {
        if (at === version) await perform(task)
      },
    }
  }
  function discardAbandoned(preview: Plan) {
    // A disconnected view cannot report a cleanup failure. The daemon also
    // expires unconsumed previews. run() leaves consent before sending.
    void request('discard', { previewId: preview.previewId }).catch(() => {})
  }
  function select(section: Section) {
    if (!update) return
    if (mode.kind === 'consent') discardAbandoned(mode.preview)
    version++
    message = ''
    error = ''
    busy = false
    list(section)
    publish()
    if (!data) void perform(() => load(false))
  }
  function setState(next: State) {
    data = next
    for (const a of next.attempts ?? []) if (a.homeId === home.homeId) clearReminder(a.attemptId)
    if (!titles.size) return
    const visible = new Set(next.inboxes?.flatMap((box) => box.sources.map(titleKey)))
    for (const key of titles.keys()) if (!visible.has(key)) titles.delete(key)
  }
  async function load(first: boolean, writeVersion?: number) {
    const read = ++stateRead
    const next = await (writeVersion === undefined ? ask<State>('state') : request<State>('state'))
    if (!update || read !== stateRead) return
    if (next.homeId !== home.homeId) {
      data = undefined
      titles.clear()
      throw new Error('请重新选择工作区')
    }
    setState(next)
    if (first) {
      if (pending()?.size) list('history')
      else if (!next.projects.length) list('config')
      else if (openAt) list(openAt)
      else if (selectedId && next.bindings.some((b) => b.nodeId === selectedId)) list('links')
    }
    // Writes outlive tab navigation. Refresh lists without taking over a
    // newer draft, attempt or stop confirmation.
    if (writeVersion !== undefined && writeVersion !== version && mode.kind === 'list') publish()
  }
  async function reloadAfterWrite(at: number) {
    if (!update) return
    onChanged()
    await load(false, at)
  }
  async function confirmWrite<T>(
    action: ReviewAction | Link['action'],
    params: Params,
    next: Section,
    notice: (result: T) => string,
  ) {
    const at = version
    const result = await request<T>(action, params)
    if (at === version) {
      draft = initial()
      list(next)
      message = notice(result)
    }
    await reloadAfterWrite(at)
  }
  async function review(action: ReviewAction, params: Params) {
    const { warning, project, receipt } = await ask<{ warning: string; project?: Project; receipt: string }>(
      action,
      params,
    )
    if (!receipt) throw new Error('缺少核对回执，请检查桌面和命令行版本')
    change({ kind: 'review', action, params, warning, project, receipt })
  }
  async function preview(params: Params) {
    const link = await ask<Link>('preview', params)
    change({ kind: 'link', link, params })
  }
  function finishLink({ link, params }: Extract<Mode, { kind: 'link' }>) {
    const { reference, parentId } = params
    const payload = {
      create: { reference, ...(parentId ? { parentId } : {}) },
      attach: { reference, nodeId: link.nodeId },
      accept: { nodeId: link.nodeId },
    }[link.action]
    return confirmWrite<{ nodeId: string }>(
      link.action,
      { ...payload, confirm: link.receipt },
      'links',
      (r) => r.nodeId + ' 已关联。未启动 Agent。',
    )
  }
  async function refreshInbox(p: Project) {
    const at = version
    let r: { inbox: Inbox; issues: { source: Source; title: string }[] }
    try {
      r = await request('inbox', { repository: p.repository.fullName })
    } catch (e) {
      if (update) await load(false, at)
      throw e
    }
    if (!update) return
    for (const row of r.issues) titles.set(titleKey(row.source), plain(row.title))
    // A sync can revoke attempts as well as change the inbox.
    await load(false, at)
    if (at !== version) return
    offset = 0
    message = p.repository.fullName + ' 已读取，' + r.inbox.sources.length + ' 个候选'
  }
  function canPlan(b: Binding, source?: Source) {
    return (
      !global && b.canPlan && !b.missing && !b.detached && b.source && (!source || sameIssue(b.source, source))
    )
  }
  function canRedraft(a: Attempt) {
    return data?.bindings.some((b) => b.nodeId === a.nodeId && canPlan(b, a.preview.source))
  }
  async function compose(target: Target, attempt?: Attempt) {
    const { issue, nodeId } = await ask<Link>('preview', target)
    if (
      attempt &&
      (!canRedraft(attempt) || nodeId !== attempt.nodeId || !sameIssue(attempt.preview.source, issue.source))
    )
      throw new Error('工单或 Issue 关联已变化，请刷新关联票后重新拟定')
    const previous = attempt?.preview.spec
    Object.assign(draft, {
      goal: previous?.goal ?? '',
      paths: previous?.paths.join('\n') ?? '',
      check: previous?.check ?? '',
      model: previous?.model ?? '',
      duration: String(previous?.maxDurationSec ?? 600),
    })
    change({ kind: 'draft', target, issue })
  }
  async function plan({ target, issue }: Extract<Mode, { kind: 'draft' }>) {
    const spec = {
      goal: text('goal'),
      paths: text('paths')
        .split(/[,\n]/)
        .map((s) => s.trim())
        .filter(Boolean),
      check: text('check'),
      model: text('model') || undefined,
      maxDurationSec: Number(text('duration')),
    }
    const at = version
    const result = await request<{ issue: Issue; preview: Plan; project: Project; warning: string }>('plan', {
      ...target,
      spec,
    })
    if (result.preview.homeId !== home.homeId) throw new Error('派工预览与当前工作区不匹配')
    if (version !== at || !update) {
      discardAbandoned(result.preview)
      return
    }
    if (issue.source.contentHash !== result.issue.source.contentHash || !sameIssue(issue.source, result.issue.source)) {
      change({ kind: 'draft', target, issue: result.issue })
      await ask('discard', { previewId: result.preview.previewId })
      throw new Error('拟定期间 Issue 内容或身份已变化，请核对下方原文并重新预览')
    }
    change({
      kind: 'consent',
      target,
      issue: result.issue,
      preview: result.preview,
      project: result.project,
      warning: result.warning,
    })
  }
  async function lookup(previewId: string) {
    const result = await ask<Status | { preview: Plan }>('status', { previewId })
    if (!('preview' in result)) return result
    if (result.preview.previewId !== previewId || result.preview.homeId !== home.homeId)
      throw new Error('派工预览与当前工作区或编号不匹配')
    clearReminder(previewId)
    message = '预览 ' + previewId + ' 尚未确认，未查到对应派工。'
  }
  function showStatus(previewId: string, result: Status) {
    if (!result.attempt) throw new Error('尚无已确认的派工，请刷新记录核对')
    if (result.attempt.attemptId !== previewId || result.attempt.homeId !== home.homeId)
      throw new Error('派工记录与当前工作区或编号不匹配')
    clearReminder(previewId)
    if (data?.attempts) {
      data = { ...data, attempts: data.attempts.map((a) => (a.attemptId === previewId ? result.attempt : a)) }
    }
    // A heartbeat should not move the stop button out of reach on a small screen.
    if (mode.kind === 'status' && !mode.stopping && mode.result.attempt.attemptId === previewId)
      mode = { kind: 'status', result }
    else change({ kind: 'status', result })
  }
  async function status(previewId: string) {
    const at = version
    const result = await lookup(previewId)
    if (!result || at !== version) return
    const recovering = pending()?.has(previewId)
    showStatus(previewId, result)
    if (recovering) await reloadAfterWrite(at)
    else if (!active(result.attempt)) await load(false)
  }
  async function run(previewId: string) {
    // Once sent, only query status on an ambiguous response. Never resubmit.
    const at = version
    list('history')
    let r: ConfirmResult
    try {
      r = await request<ConfirmResult>('run', { previewId, confirm: true })
    } catch (e) {
      unresolved.set(home.homeId, (pending() ?? new Set<string>()).add(previewId))
      if (!update) return
      if (at === version) {
        publish()
        // Exact lookup works even if history is unreadable or truncated.
        try {
          const result = await lookup(previewId)
          if (!result) throw e
          if (at === version) showStatus(previewId, result)
        } catch {
          if (at === version) throw e
        }
      } else if (tab === 'history' && mode.kind === 'list') {
        publish()
      }
      await reloadAfterWrite(at)
      return
    }
    if (!update) return
    if (r.attempt.homeId !== home.homeId) throw new Error('派工回执与当前工作区不匹配')
    const sameAttempt = r.attempt.attemptId === previewId
    if (at === version) {
      if (sameAttempt) change({ kind: 'status', result: r })
      else {
        message = '此 Issue 已由另一份预览确认，本次任务未启动。已有派工编号  ' + r.attempt.attemptId
        change({ kind: 'list', existingAttemptId: r.attempt.attemptId })
      }
    }
    await reloadAfterWrite(at)
    if (at === version && sameAttempt && !active(r.attempt)) await status(previewId)
  }
  function projectPage(): Content {
    const rows = (data?.projects ?? []).map((p): GitHubRow => {
      const repo = p.repository.fullName
      return {
        title: repo,
        info: lines(
          [p.enabled ? '已启用' : '已停用', p.repository.private ? '私有' : '公开', p.parentId].join(
            '   ·   ',
          ),
          p.codeDir,
        ),
        actions: [
          button(p.enabled ? '编辑' : '重新配置', () => {
            Object.assign(draft, { repository: repo, codeDir: p.codeDir, parentId: p.parentId })
            formKey++
          }),
          ...(p.enabled ? [button('停用', () => review('disable', { repository: repo }), 'danger')] : []),
        ],
      }
    })
    return {
      title: '连接 GitHub.com',
      hint: '先用 gh 登录。选择已有 Story 或 Substory 作为新票的默认父项。派工时需使用代码根目录下的 .omt 工作区。',
      fields: [
        field('repository', '仓库', 'owner/repo'),
        field('parentId', '默认父项', 'STORY-0001'),
        field('codeDir', '代码根目录', '本地 Git 仓库的绝对路径'),
      ],
      actions: [
        button(
          '核对配置',
          () =>
            review('configure', {
              repository: text('repository'),
              parentId: text('parentId'),
              codeDir: text('codeDir'),
            }),
          'primary',
        ),
      ],
      rows,
    }
  }
  function importPage(): Content {
    return {
      title: '从 Issue 创建或关联',
      hint: '默认在项目父项下建票。也可指定另一个父项，或关联一张已有票。预览本身不会建票或派工。',
      fields: [
        field('reference', 'Issue 引用', 'owner/repo#42 或 GitHub Issue 链接'),
        field('nodeId', '关联已有 Ticket（可选）', 'TICKET-0001'),
        field('parentOverride', '改用其他父项（可选）', '与已有 Ticket 二选一'),
      ],
      actions: [
        button(
          '预览 Issue',
          () =>
            preview({
              reference: text('reference'),
              ...(text('nodeId') ? { nodeId: text('nodeId') } : {}),
              ...(text('parentOverride') ? { parentId: text('parentOverride') } : {}),
            }),
          'primary',
        ),
      ],
      rows: [],
    }
  }
  function inboxPage(): Content {
    const rows: GitHubRow[] = []
    const entries: { s: Source; enabled: boolean }[] = []
    for (const p of data?.projects ?? []) {
      if (!p.enabled) continue
      const box = data?.inboxes?.find((i) => i.repositoryId === p.repository.repositoryId)
      const stale = box && !box.available
      rows.push({
        title: p.repository.fullName,
        info: lines(
          '上次完整读取  ' + date(box?.lastSuccessMs),
          stale && '读取未完成，旧候选暂停派工',
          box?.retryAtMs ? '可重试时间  ' + date(box.retryAtMs) : '',
        ),
        actions: [button('读取收件箱', () => refreshInbox(p), 'primary')],
      })
      for (const s of box?.sources ?? []) entries.push({ s, enabled: !!box?.available })
    }
    return {
      title: '等待本机确认',
      hint: global
        ? globalHint
        : '手动读取开放且带 omt:ready 标签的 Issue。读取不启动 Agent，确认派工时才会建票或复用原票。',
      actions: [],
      rows: [
        ...rows,
        ...paginate(
          entries,
          ({ s, enabled }) => {
            const target = { reference: ref(s) }
            return {
              title: ref(s),
              info: titles.get(titleKey(s)),
              actions: [
                button('预览 Issue', () => preview(target)),
                ...(enabled && !global ? [button('拟定任务', () => compose(target), 'primary')] : []),
              ],
            }
          },
          rows.length ? '当前没有候选，请读取收件箱。' : '请先在项目中启用仓库。',
        ),
      ],
    }
  }
  function linksPage(): Content {
    const bindings = [...(data?.bindings ?? [])].sort(
      (a, b) => Number(b.nodeId === selectedId) - Number(a.nodeId === selectedId),
    )
    return {
      title: '已关联的工单',
      hint: global ? globalHint : '从已关联的叶子票派工无需就绪标签。核对来源和更新关联都不会改写工单笔记。',
      actions: [],
      rows: paginate(
        bindings,
        (b) => {
          const target = { nodeId: b.nodeId }
          const enabled = data?.projects.some(
            (p) => p.repository.repositoryId === b.source?.repositoryId && p.enabled,
          )
          const actions = b.missing ? [] : [button('查看工单', () => openTicket(b.nodeId))]
          if (!b.missing && !b.detached && b.source) {
            if (enabled) actions.push(button('核对来源', () => preview(target)))
            if (canPlan(b)) actions.push(button('拟定任务', () => compose(target), 'primary'))
            if (!b.active) actions.push(button('解绑', () => review('unlink', target), 'danger'))
          } else if (!b.missing) {
            actions.push(
              button('重新关联', () => {
                draft.nodeId = b.nodeId
                draft.reference = b.source ? ref(b.source) : ''
                draft.parentOverride = ''
                list('import')
              }),
            )
            if (b.detached)
              actions.push(
                button('改为本地工单', () => {
                  draft.title = ''
                  draft.body = ''
                  change({ kind: 'rewrite', nodeId: b.nodeId })
                }),
              )
          }
          return {
            title: b.nodeId + '    ' + (b.source ? ref(b.source) : '待核实来源'),
            info: [
              b.missing && '文件缺失或冲突',
              b.source && !enabled && '项目未启用',
              b.detached && '已解绑',
              b.archived && '已归档',
              b.active && '执行中',
              b.leaf === false && '包含子项',
              b.source?.private && '私有仓库',
            ]
              .filter(Boolean)
              .join('   ·   '),
            actions,
          }
        },
        '尚无关联票。可从导入 Issue 开始。',
      ),
    }
  }
  function historyPage(existingAttemptId?: string): Content {
    const warnings = Array.from(pending() ?? [], (id): GitHubRow => ({
      title: '启动结果未知，请勿重复派工',
      info: '派工编号  ' + id + '\n请在恢复连接后核对状态。隐藏提醒前请保存编号。',
      tone: 'warning',
      actions: [
        button('核对派工状态', () => status(id)),
        button('仅隐藏提醒，不停止派工', () => {
          clearReminder(id)
          message = '已隐藏提醒，未停止派工。派工编号  ' + id
        }),
      ],
    }))
    return {
      title: '最近派工',
      hint: '每次确认只启动一次。历史保留本地任务范围和独立检查结果。',
      actions: existingAttemptId ? [button('查看已有派工', () => status(existingAttemptId))] : [],
      rows: [
        ...warnings,
        ...paginate(
          data?.attempts ?? [],
          (a) => ({
            title: a.nodeId + '    ' + ref(a.preview.source),
            info: lines(labels[a.state] + '   ·   ' + a.runId, date(a.createdAtMs)),
            actions: [button('查看派工', () => status(a.attemptId))],
          }),
          warnings.length ? '' : '还没有已确认的派工。',
        ),
      ],
    }
  }
  function paginate<T>(items: T[], row: (item: T) => GitHubRow, empty: string): GitHubRow[] {
    if (!items.length) return empty ? [{ title: empty }] : []
    const size = 10
    const start = Math.min(offset, Math.floor((items.length - 1) / size) * size)
    const rows = items.slice(start, start + size).map(row)
    if (items.length > size)
      rows.push({
        title: start + 1 + '–' + Math.min(items.length, start + size) + ' / ' + items.length,
        actions: [
          ...(start
            ? [
                button('上一页', () => {
                  offset = start - size
                }),
              ]
            : []),
          ...(start + size < items.length
            ? [
                button('下一页', () => {
                  offset = start + size
                }),
              ]
            : []),
        ],
      })
    return rows
  }

  function attemptPage({ result, stopping }: Extract<Mode, { kind: 'status' }>): Content {
    const a = result.attempt
    const id = a.attemptId
    const p = a.preview
    const running = active(a)
    const rows: GitHubRow[] = [
      {
        title: a.nodeId + '    ' + ref(p.source),
        info: lines(
          a.runId + '  ·  ' + date(a.createdAtMs),
          '派工编号  ' + id,
          '批准者  ' + a.approvedBy,
          a.reason && '记录  ' + (reasons[a.reason] ?? a.reason),
        ),
      },
      scopeRow(p.spec, p.base),
    ]
    if (a.candidateHash)
      rows.push({
        title: a.evidence ? '验收退出码  ' + a.evidence.exitCode : '已收到候选',
        info: lines(
          'SHA-256  ' + a.candidateHash,
          result.patchUnavailable && '补丁已缺失或摘要不匹配，请核对文件。',
        ),
        tone: result.patchPath ? 'ok' : 'notice',
        text: result.patchPath,
      })
    if (stopping)
      return {
        title: '停止本次派工？',
        hint: '立即撤销结果接纳，随后核对并终止执行进程。',
        rows,
        actions: [
          button(
            '确认停止',
            async () => {
              const receipt = await ask<Status>('stop', { previewId: id, confirm: true })
              showStatus(id, receipt)
              publish()
              await status(id)
            },
            'danger',
          ),
          button(a.state === 'unknown' ? '返回状态' : '继续执行', () => status(id)),
        ],
      }
    return {
      title: labels[a.state],
      hint: running
        ? '关闭面板后仍在后台执行。'
        : a.state === 'unknown'
          ? '上次启动或停止尚未核实，不会自动补发。'
          : '原工作树未改动。请核对证据，检查通过不会把工单标为完成。',
      rows,
      actions: [
        button('刷新状态', () => status(id)),
        ...((running && a.state !== 'stopping') || a.state === 'unknown'
          ? [button('停止派工', () => change({ kind: 'status', result, stopping: true }), 'danger')]
          : []),
        ...(!running && a.state !== 'unknown' && canRedraft(a)
          ? [button('重新拟定', () => compose({ nodeId: a.nodeId }, a))]
          : []),
        button('查看工单', () => openTicket(a.nodeId)),
        button('返回记录', async () => {
          list('history')
          await load(false)
        }),
      ],
    }
  }
  function page(): Content {
    if (mode.kind === 'status') return attemptPage(mode)
    if (tab === 'history' && pending()?.size && mode.kind === 'list') return historyPage(mode.existingAttemptId)
    if (!data)
      return {
        title: '读取本地项目',
        hint: '连接当前工作区…',
        rows: [],
        actions: busy ? [] : [button('重新读取', () => load(true))],
      }
    const cancel = button('取消', () => list(tab))
    const stage = mode
    switch (stage.kind) {
      case 'list':
        return {
          import: importPage,
          config: projectPage,
          links: linksPage,
          inbox: inboxPage,
          history: () => historyPage(stage.existingAttemptId),
        }[tab]()
      case 'rewrite':
        return {
          title: '改为普通工单',
          hint: stage.nodeId + ' 将改用以下本地内容。确认前请备份原笔记。',
          fields: [field('title', '本地标题', '工单标题'), field('body', '本地正文', '重写后的说明', true)],
          rows: [],
          actions: [
            button('核对改写', () =>
              review('localize', { nodeId: stage.nodeId, title: text('title'), body: text('body') }),
            ),
            cancel,
          ],
        }
      case 'review': {
        const { action, params: args, project: p } = stage
        const { label, next } = reviewActions[action]
        return {
          title: '确认' + label + '？',
          hint: home.path ?? home.homeId,
          rows: [
            { title: stage.warning, tone: 'warning' },
            ...(p
              ? [
                  {
                    title: p.repository.fullName,
                    info: lines(
                      (p.repository.private ? '私有仓库' : '公开仓库') + '   ·   ' + p.parentId,
                      p.codeDir,
                    ),
                  },
                ]
              : [
                  {
                    title: String(args.nodeId),
                    info: String(args.title ?? ''),
                    text: String(args.body ?? ''),
                  },
                ]),
          ],
          actions: [
            button(
              '确认' + label,
              () => confirmWrite(action, { ...args, confirm: stage.receipt }, next, () => label + '成功'),
              action === 'configure' ? 'primary' : 'danger',
            ),
            cancel,
          ],
        }
      }
      case 'link': {
        const p = stage.link
        const label = { create: '创建并关联', attach: '关联已有票', accept: '更新来源记录' }[p.action]
        const changed = p.changes?.map((k) => names[k] ?? k).join('、')
        return {
          title: '核对来源与目标',
          hint: '本地数据库保存来源标识与版本。Markdown 仅写入关联标记，新票另存下方工单标题。远端原文不写入工单。',
          rows: [
            {
              title: label + '   ·   ' + (p.nodeId ?? p.parentId),
              info: lines(p.ticketTitle, changed ? '变化  ' + changed : '', home.path),
            },
            ...sourceRows(p.issue),
          ],
          actions: [button('确认' + label, () => finishLink(stage), 'primary'), cancel],
        }
      }
      case 'draft':
        return {
          title: '拟定本地任务',
          hint:
            ref(stage.issue.source) +
            '  ·  目标和文件会发给 Pi，请勿填写密钥。验收脚本必须来自当前 Git 基线。',
          fields: [
            field('goal', '任务目标', '用自己的话写明要改什么，以及完成条件', true),
            field('paths', '允许修改的文件', '已有文本文件的相对路径，用逗号或换行分隔', true),
            field('check', '独立验收脚本', 'tests/check.sh'),
            field('model', 'Pi 模型（可选）', '留空使用本机默认模型'),
            field('duration', '最长执行时间（秒）', '60–3600'),
          ],
          rows: sourceRows(stage.issue),
          actions: [button('预览派工', () => plan(stage), 'primary'), cancel],
        }
      case 'consent': {
        const p = stage.preview
        const previewId = p.previewId
        return {
          title: '确认派工范围',
          hint: stage.warning,
          rows: [
            {
              title:
                p.targetId === p.parentId ? '将在 ' + p.parentId + ' 下新建工单' : '只执行 ' + p.targetId,
              info: lines(
                '工单库  ' + (home.path ?? home.homeId),
                '代码目录  ' + stage.project.codeDir,
                '预览到期  ' + date(p.expiresAtMs),
                p.previousAttemptId ? '上次派工  ' + p.previousAttemptId : '',
              ),
              tone: 'warning',
            },
            scopeRow(p.spec, p.base),
            ...sourceRows(stage.issue, true),
          ],
          actions: [
            button('确认并运行', () => run(previewId), 'primary'),
            button('取消派工', async () => {
              const at = version
              change({ kind: 'draft', target: stage.target, issue: stage.issue })
              let result: DiscardResult
              try {
                result = await ask<DiscardResult>('discard', { previewId })
              } catch (e) {
                if (at === version) change(stage)
                throw e
              }
              if (result.discarded) message = '已撤销本次预览，可继续编辑。'
              else {
                message = '未找到待撤销的预览，请核对派工记录。派工编号  ' + previewId
                await status(previewId)
              }
            }),
          ],
        }
      }
    }
  }
  let current: GitHubPage
  publish()
  return {
    connect(listener: (page: GitHubPage) => void) {
      update = listener
      void perform(() => load(true))
      return () => {
        if (mode.kind === 'consent') {
          discardAbandoned(mode.preview)
          list(tab)
        }
        ++version
        update = undefined
        clearTimeout(timer)
        busy = false
      }
    },
    read: () => current,
    set: (key: string, value: string) => {
      draft[key] = value
    },
    select,
    reload: () => perform(() => load(false)),
  }
}
