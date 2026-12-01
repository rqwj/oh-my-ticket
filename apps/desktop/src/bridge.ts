/**
 * U9/U10 frontend bridge wrapper: the ONLY daemon path from the renderer
 * (KTD6 — the socket lives Rust-side). Calls forward through
 * `omt_call`; daemon event envelopes arrive over the `omt://event`
 * Tauri channel.
 */
import { Channel, invoke } from '@tauri-apps/api/core'
import { getVersion } from '@tauri-apps/api/app'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import type { AgentsListResult, BindingsGcResult, BindingsResult, DesktopSettings, DesktopSettingsView, ExecPolicy, ExecPolicyView } from './types'

export interface DaemonStatus {
  running: boolean
  pid: number | null
  generation: number | null
  endpoint: string | null
  spawned_by_us: boolean
}

/**
 * §57 F-SP2-11 / §59 P3-1：Rust 超时文案（daemon.rs `DAEMON_TIMEOUT_MESSAGE`）
 * 的机器前缀——跨语言锁定（vitest 直接读 daemon.rs 源码断言
 * DAEMON_TIMEOUT_MESSAGE 以本常量开头、Rust 侧 `DAEMON_TIMEOUT_MARKER`
 * 与之同值；Rust 改前缀会让测试红，而不是前端静默退回普通 error）。
 */
export const DAEMON_TIMEOUT_MARKER = '[daemon-timeout]'

/**
 * CF2（§59 P3 / §63 P3）：daemon **写**方法集合——只有这些方法的超时带
 * 「结果未知、可能已生效」语义（无 commandId 的非幂等写，重试有重复
 * 提交风险），才值得粘性提示；读方法（node/tree、node/get、run/list…）
 * 超时没有这层语义，照常进普通 error，不进提示。
 * F-TERM-14（§67）：`ui/filters-set` / `ui/recent-set` **移出**写集合——
 * 它们是幂等的后台写（整个 bag 替换、重发无重复提交风险），超时挂上
 * 「可能已生效、避免重复提交」的粘性提示只会误导（且可能绑到非活动
 * home、只能手动关）；超时照常进普通 error（可安全重试文案）。
 */
export const DAEMON_WRITE_METHODS: ReadonlySet<string> = new Set([
  'node/create',
  'node/update',
  'node/archive',
  'node/move',
  'run/create',
  'run/control',
  'run/report',
  'run/add-members',
  'run/interrupt',
  'run/nudge-record',
  'home/declare',
])

/**
 * §59 F-SP2-12：daemon 写路径超时的类型化错误——bridge 出口（omtCall /
 * execStart）把 Rust `DAEMON_TIMEOUT_MESSAGE`（`[daemon-timeout] ` 机器前缀）
 * 转成本类后上抛：
 * - `text` 为剥前缀后的展示文案（Rust 常量仍是文案唯一来源），
 *   `daemonTimeout = true` 供 store 按类型分流到粘性 timeoutNotice
 *   （不再靠字符串回判——此前前缀只在 presentErrorWithKind 的调用点剥掉，
 *   组件层 `String(err)` 的展示面全在覆盖之外）；
 * - `toString()` 返回剥前缀文案——TreePanel / ExecutionDialog / RunsPanel /
 *   DetailPanel / AgentsPanel 的就地错误态（`String(err)`）自动拿到干净
 *   文案，无需逐点替换。
 */
export class DaemonTimeoutError extends Error {
  readonly daemonTimeout = true

  constructor(
    /** 剥掉机器前缀后的展示文案 */
    readonly text: string,
    /** CF2：是否**写**方法的超时（决定调用方是否落粘性提示——读超时无「可能已生效」语义） */
    readonly write: boolean,
  ) {
    super(text)
    this.name = 'DaemonTimeoutError'
  }

  override toString(): string {
    return this.text
  }
}

/**
 * §59 F-SP2-12：类型化超时错误的读取缝——是 bridge 出口整形过的 daemon
 * 超时则返回剥前缀文案，否则 null（store 据此分流，不 import 类本体）。
 */
export function daemonTimeoutText(error: unknown): string | null {
  return error instanceof DaemonTimeoutError ? error.text : null
}

/** CF2：类型化超时是否来自**写**方法（读超时不进粘性提示）。 */
export function daemonTimeoutIsWrite(error: unknown): boolean {
  return error instanceof DaemonTimeoutError && error.write
}

/** bridge 出口派发的超时事件名（同步 DOM CustomEvent，§63 P3：不经 IPC 往返）。 */
export const DAEMON_TIMEOUT_EVENT = 'omt:daemon-timeout'

/**
 * §59 F-SP2-12：bridge 出口的统一错误整形——超时类（机器前缀命中）转
 * {@link DaemonTimeoutError}（剥前缀 + 类型分流），其余原样上抛（既有
 * 文案语义不变）。
 *
 * §61 P3 → CF2/CF4：**写**方法的超时同时派发 `omt:daemon-timeout` 事件
 * （携带去前缀文案与 homeId）——store 订阅后落粘性提示，一处覆盖全部
 * 经 omtCall / execStart 的写路径（组件本地直接 await 的 run/control、
 * node/update 等不必逐个接）。§63 P3 起改用同步 DOM CustomEvent：不经
 * IPC 往返、不产生被拒绝的 Promise，测试也不必 mock emit。读方法的超时
 * 不派发（CF2：读超时无「可能已生效」语义，不进粘性提示）。
 */
function presentInvokeError(write: boolean, homeId: string | null, error: unknown): never {
  const raw = String(error).replace(/^Error:\s*/, '')
  if (raw.startsWith(DAEMON_TIMEOUT_MARKER)) {
    const text = raw.slice(DAEMON_TIMEOUT_MARKER.length).trim()
    if (write) {
      window.dispatchEvent(
        new CustomEvent(DAEMON_TIMEOUT_EVENT, { detail: { text, homeId } }),
      )
    }
    throw new DaemonTimeoutError(text, write)
  }
  throw error
}

/** omtCall 的 params 里携带的 homeId（多数 RPC 以 homeId 限定作用域；无则 null）。 */
function homeIdOfParams(params: Record<string, unknown>): string | null {
  return typeof params.homeId === 'string' && params.homeId !== '' ? params.homeId : null
}

export async function omtCall<T = unknown>(method: string, params: Record<string, unknown> = {}): Promise<T> {
  try {
    return await invoke<T>('omt_call', { method, params })
  } catch (error) {
    presentInvokeError(DAEMON_WRITE_METHODS.has(method), homeIdOfParams(params), error)
  }
}

// ── U2：工作区命令（R4/R6/R9；KTD17/KTD19）──────────────────────────

/** U2：workspace_session_counts 的单条投影（Rust workspace.rs 的 camelCase 键）。 */
export interface WorkspaceSessionCount {
  homeId: string
  /** 交互式终端会话数（U4 落地前恒为 0） */
  terminals: number
  /** 其他运行中的 exec 数（桌面派发 / CLI / MCP） */
  others: number
  /** KTD19：是否有项目目录（workspace_scope_denial 判定）——「在此工作区打开终端」入口以此为准 */
  terminalCapable: boolean
}

/** R2/R9/R32：全部 home 的运行中会话计数（含未在 daemon 声明过的 home）。 */
export async function workspaceSessionCounts(): Promise<WorkspaceSessionCount[]> {
  const result = await invoke<{ homes?: WorkspaceSessionCount[] }>('workspace_session_counts')
  return result.homes ?? []
}

/** KTD17：「在 Finder 中显示」——服务端由 homeId 解析路径并 `open -R`，前端不传路径。 */
export async function workspaceReveal(homeId: string): Promise<void> {
  await invoke<void>('workspace_reveal', { homeId })
}

export async function daemonStatus(): Promise<DaemonStatus> {
  return invoke<DaemonStatus>('daemon_status')
}

export async function daemonEnsure(): Promise<DaemonStatus> {
  return invoke<DaemonStatus>('daemon_ensure')
}

// ── DSH 集成（设置页「安装 DSH 插件」流程）─────────────────────────────

export interface HarnessInfo {
  installed: boolean
  path?: string
  version?: string | null
}

/** PATH（含常见前缀）上的 harness 安装探测。 */
export async function harnessDetect(harness: 'dsh' | 'opencode'): Promise<HarnessInfo> {
  return invoke<HarnessInfo>('harness_detect', { harness })
}

/** 目录是否为 dsh 源码 checkout（pnpm-workspace.yaml + apps + packages）。 */
export async function checkoutValid(path: string): Promise<{ valid: boolean }> {
  return invoke<{ valid: boolean }>('harness_validate_checkout', { path })
}

export interface DshInstallResult {
  ok: boolean
  output: string
}

/**
 * 安装 oh-my-ticket DSH 插件（版本 lockstep：version = 当前 app 版本）。
 * - global：PATH 上的 dsh（`dsh plugin --profile <profile> add <pkg>@<ver>`）
 * - dev：dsh 源码 checkout（`pnpm --filter @deepseek-ai/dsh exec dsh plugin …`）
 */
export async function installDshPlugin(options: {
  mode: 'global' | 'dev'
  checkoutDir?: string
  profile?: string
  packageName: string
  version: string
}): Promise<DshInstallResult> {
  return invoke<DshInstallResult>('dsh_plugin_install', {
    mode: options.mode,
    checkoutDir: options.checkoutDir,
    profile: options.profile ?? 'web',
    packageName: options.packageName,
    version: options.version,
  })
}

/** 当前桌面 app 版本（tauri.conf.json，与插件版本 lockstep）。 */
export async function appVersion(): Promise<string> {
  return getVersion()
}

export interface EventEnvelope {
  homeId?: string
  cursor?: number
  kind?: string
  [k: string]: unknown
}

/** Subscribe to one home's event stream; returns an unlisten disposer. */
export async function subscribeEvents(
  homeId: string,
  onEnvelope: (envelope: EventEnvelope) => void,
): Promise<UnlistenFn> {
  await invoke('events_subscribe', { homeId, since: 0 })
  return listen<EventEnvelope>('omt://event', event => {
    const envelope = event.payload
    if (envelope?.homeId === homeId) onEnvelope(envelope)
  })
}

// ── U5 Agents / transcript（R-E）──────────────────────────────────────────
// TranscriptEvent 经 Tauri Channel 推送（随子进程生命周期，KD-D3：绝不进
// daemon 事件流）。三类事件统一 §5.3 envelope：{execId, seq, ts, kind, ...}。

interface SessionStartEvent {
  execId: string
  seq: number
  /** epoch 毫秒字符串（Rust 侧 agents::now_epoch_ms，字典序 = 时间序） */
  ts: string
  kind: 'session_start'
  harness: string
  program: string
  args: string[]
  cwd: string
  pid: number
}

interface RawTranscriptEvent {
  execId: string
  seq: number
  ts: string
  kind: 'raw'
  stream: 'stdout' | 'stderr'
  text: string
}

interface ExitTranscriptEvent {
  execId: string
  seq: number
  ts: string
  kind: 'exit'
  status: 'exited' | 'failed' | 'killed'
  code: number | null
  killReason: string | null
  durationMs: number
}

/** U12 结构化事件（§5.3 折叠为平铺字段；payload 由 adapters.rs 产出） */
interface AssistantTextEvent {
  execId: string
  seq: number
  ts: string
  kind: 'assistant_text'
  text: string
}

interface AssistantThinkingEvent {
  execId: string
  seq: number
  ts: string
  kind: 'assistant_thinking'
  text: string
}

interface ToolCallEvent {
  execId: string
  seq: number
  ts: string
  kind: 'tool_call'
  name: string
  input: unknown
  /** F-TERM-201：claude 的 tool_use.id——按 ID 与结果配对（缺省按顺序） */
  toolId?: string
}

interface ToolResultEvent {
  execId: string
  seq: number
  ts: string
  kind: 'tool_result'
  summary: string
  isError: boolean
  /** F-TERM-201：claude 的 tool_use_id——配对回对应的 tool_call */
  toolId?: string
}

interface UsageEvent {
  execId: string
  seq: number
  ts: string
  kind: 'usage'
  scope?: 'message' | 'cumulative'
  tokens?: number | null
  cost?: number | null
}

interface ErrorEvent {
  execId: string
  seq: number
  ts: string
  kind: 'error'
  message: string
}

export type TranscriptEvent =
  | SessionStartEvent
  | RawTranscriptEvent
  | ExitTranscriptEvent
  | AssistantTextEvent
  | AssistantThinkingEvent
  | ToolCallEvent
  | ToolResultEvent
  | UsageEvent
  | ErrorEvent

/** agents_list（F-U4a-8）：pull 契约 = tab 首开 / window focus / 派发后主动拉。 */
export async function agentsList(homeId: string): Promise<AgentsListResult> {
  return invoke<AgentsListResult>('agents_list', { homeId })
}

/** §41：「确认并归档」未能迁移的旧版 agents.json（移入 `<home>/.recovered/`，
 * 解除绑定清理冻结）。旧文件可解析时 Rust 侧拒绝（由启动迁移处理）。 */
export async function agentsArchiveLegacy(homeId: string): Promise<{ archived: string[] }> {
  return invoke<{ archived: string[] }>('agents_archive_legacy', { homeId })
}

// ── U9 绑定（R-C）─────────────────────────────────────────────────────────

/**
 * bindings_get（§3.4）：显式绑定表——前端做子树继承解析与 badge 渲染。
 * pull 契约对齐 agents：selectHome / window focus / 派发后主动拉（不进
 * daemon 事件流，§四）。parseFailed 粘性语义同 agents_list 且叠加
 * agents.json 降级态：为 true 时前端不得做悬空判定（数据降级）。
 */
export async function bindingsGet(homeId: string): Promise<BindingsResult> {
  return invoke<BindingsResult>('bindings_get', { homeId })
}

/**
 * bindings_gc（§3.4，用户触发的一键清理）：移除 agentId 不存在于
 * agents.json 的绑定项。Rust 侧在 agents.json 解析失败/粘性 corrupt 残留
 * 时拒绝执行（§3.6.6 硬规则：解析失败期间冻结 GC）。
 */
export async function bindingsGc(homeId: string): Promise<BindingsGcResult> {
  return invoke<BindingsGcResult>('bindings_gc', { homeId })
}

/** 终止一个 exec（幂等：已终态/不存在的 execId 返回成功）。 */
export async function execStop(execId: string): Promise<void> {
  return invoke<void>('exec_stop', { execId })
}

/** Orphan 强制 kill：Rust 侧从持久化 agent/exec 身份解析并验证 pid。 */
export async function execKillOrphan(homeId: string, agentId: string, execId: string): Promise<void> {
  return invoke<void>('exec_kill_orphan', { homeId, agentId, execId })
}

/** P-10 / F-EXEC-12：exec_stop_all 的返回形状——失败明细以**数据**携带
 * （此前只回 signaled 计数、失败仅进 stderr，UI 把部分失败当成功提示）。
 * - `signaled`：实际发出停止信号的 exec 数（ESRCH 竞态计入；shim 已死走
 *   对账收尾的不计）。
 * - `failed`：逐 agent/exec 收集的失败明细，空数组 = 全部成功。 */
export interface StopAllOutcome {
  signaled: number
  failed: string[]
}

/** P-10：停止当前 home 的全部运行中 exec（设计 §3.4：替代「桌面退出即终止」）。
 * 返回发出停止信号的数量与失败明细（F-EXEC-12）。 */
export async function execStopAll(homeId: string): Promise<StopAllOutcome> {
  return invoke<StopAllOutcome>('exec_stop_all', { homeId })
}

/** P-10：重新接上仍在运行的 exec 的实时 transcript（桌面重启后 shim 仍在跑）。
 * `afterSeq` = 已有的最后一个事件 seq（无则 null，从头推）。 */
export async function execAttach(options: {
  homeId: string
  execId: string
  afterSeq: number | null
  channel: Channel<TranscriptEvent>
}): Promise<void> {
  return invoke<void>('exec_attach', {
    homeId: options.homeId,
    execId: options.execId,
    afterSeq: options.afterSeq,
    channel: options.channel,
  })
}

// ── U6 执行派发（R-B）─────────────────────────────────────────────────────

/** exec_start 成功返回（Rust ExecStartOutcome 的 camelCase 投影）。 */
export interface ExecStartOutcome {
  execId: string
  agentId: string
  /** KTD4：Workspace 目标（内嵌终端）不创建 run → null */
  runId: string | null
  /** 非阻断警告（如绑定写失败）——成功后作为 Agents 面持久警告条 */
  warnings: string[]
}

/**
 * 派发执行（§3.3 链统一入口）。`channel` 归本函数所有：Rust 事件泵经它推送
 * transcript envelope（KD-D3：绝不进 daemon 事件流），随子进程生命周期。
 * `homePath` 是 `.omt` 目录（activeHome.path）；`unattended` 显式放行
 * （headless 无人应答，flag 由 provider descriptor 提供）。
 */
export async function execStart(options: {
  homeId: string
  homePath: string
  nodeId: string
  harness: string
  unattended: boolean
  /** 指定模型（Rust 侧校验字符集；null = 不指定，用 harness 默认） */
  model?: string | null
  /** U11：续跑的 harness session id（null = 新开会话） */
  resumeSession?: string | null
  /** U11：派发到既有 agent（null = 新 agent） */
  agentId?: string | null
  channel: Channel<TranscriptEvent>
}): Promise<ExecStartOutcome> {
  try {
    return await invoke<ExecStartOutcome>('exec_start', {
      homeId: options.homeId,
      homePath: options.homePath,
      nodeId: options.nodeId,
      harness: options.harness,
      unattended: options.unattended,
      model: options.model ?? null,
      resumeSession: options.resumeSession ?? null,
      agentId: options.agentId ?? null,
      channel: options.channel,
    })
  } catch (error) {
    // §59 F-SP2-12：exec_start 经 rpc_of → launch::start 同样上抛
    // DAEMON_TIMEOUT_MESSAGE（无 commandId 的写）——出口统一整形（恒为写）
    presentInvokeError(true, options.homeId, error)
  }
}

/**
 * 弹窗「详情」的只读启动预览。secrets 纪律（§3.1）：env 只回键名不回值；
 * args 是用户 extra_args，unattendedFlag 是勾选放行后将追加的 flag。
 */
export interface HarnessLaunchPreview {
  program: string
  args: string[]
  envKeys: string[]
  unattendedFlag: string[]
}

export async function harnessLaunchPreview(harness: string): Promise<HarnessLaunchPreview> {
  return invoke<HarnessLaunchPreview>('harness_launch_preview', { harness })
}

/** F-EXEC-16 ①（§45）：`agents_delete`（force=true）的响应——尽力释放的
 * 结果如实上报（`deleted` 为既有字段，保持兼容）。 */
export interface AgentsDeleteResult {
  deleted: string
  /** 成功释放并标记 reconciled 的租约数（force 分支先行尽力释放）。 */
  leasesReleased: number
  /** 释放失败的明细（逐 exec）——这些租约被真正放弃，对应 run item 可能
   * 一直显示运行中，需在 Runs 面板手动取消该 run。 */
  leaseReleaseFailures: string[]
}

/** F-DEL / F-EXEC-14(4)：删除 agent（终态守卫在服务端）。`force=true` =
 * 「放弃租约并删除」——只绕过待对账租约守卫；服务端会**先尽力释放一次**
 * 该 agent 待对账的租约（结果见 AgentsDeleteResult），释放失败的租约被
 * 真正放弃——daemon 不回收租约，run item 可能一直显示运行中，需到 Runs
 * 面板手动取消该 run。Starting/Running 与 Orphan 守卫不受 force 影响；
 * 缺省 false 走常规守卫（不做释放）。 */
export async function agentsDelete(
  homeId: string,
  agentId: string,
  force: boolean = false,
): Promise<AgentsDeleteResult> {
  return invoke<AgentsDeleteResult>('agents_delete', { homeId, agentId, force })
}

/** 历史 transcript 尾部（F-PI-3）：raw.log 尾部重建的展示事件——
 * app 重启后选中历史 agent 时惰性加载；无日志返回空数组。 */
export async function execTranscriptTail(
  execId: string,
  homeId: string,
  maxLines = 500,
): Promise<TranscriptEvent[]> {
  return invoke<TranscriptEvent[]>('exec_transcript_tail', { execId, homeId, maxLines })
}

/** 模型列表条目（`<binary> models` 解析产物；group 供下拉分组）。 */
export interface HarnessModelEntry {
  id: string
  group: string | null
}

/** 执行弹窗「模型」下拉数据面：失败/超时抛可读错误（调用方降级隐藏）。 */
export async function harnessListModels(harness: string): Promise<HarnessModelEntry[]> {
  const result = await invoke<{ models?: HarnessModelEntry[] }>('harness_list_models', { harness })
  return result.models ?? []
}

/** 终端登录（F-ACC-13）：在本机 Terminal 里启动 harness 的交互登录命令
 * （omp 裸跑 TUI /login；opencode 走 auth login）。凭据落在 harness 自己
 * 的全局存储，OMT 不经手。 */
export async function harnessOpenLogin(harness: string): Promise<void> {
  await invoke<void>('harness_open_login', { harness })
}

// ── A8 派发策略（设置页「派发策略」；只约束 CLI / MCP 发起的派发）─────────

/** 读当前策略视图：文件缺失 = 默认值（source: 'default'）；文件无效时
 * `policy` 缺席、`error` 携带 `POLICY_INVALID: <原因>`——界面据此提示
 * fail-closed 并预填文档默认值，不把错误伪装成文件内容。 */
export async function execPolicyGet(): Promise<ExecPolicyView> {
  return invoke<ExecPolicyView>('exec_policy_get')
}

/** 保存策略（Rust 侧校验 + 原子落盘），返回保存后的 exec_policy_get 结果。 */
export async function execPolicySet(policy: ExecPolicy): Promise<ExecPolicyView> {
  return invoke<ExecPolicyView>('exec_policy_set', { policy })
}

// ── U8 内嵌终端（KTD15；wire = terminal_* 命令）──────────────────────────

/** terminal_attach 的结构化结果（R13/R28 恢复流程的分支依据）。generation
 * 是连接代（F-TERM-31）：write/resize/detach/ack 携带它，旧面板迟到的
 * 操作不作用于新连接。 */
export type TerminalAttachResult =
  | { status: 'attached'; offset: number; generation: number }
  | { status: 'incompatible'; detail: string }
  | { status: 'stale' }

/** Channel<InvokeResponseBody> 的前端形态：Raw → ArrayBuffer，Json → 已解析对象。 */
export type TerminalChannelMessage = ArrayBuffer | { type: string; [key: string]: unknown }

/** 打开内嵌终端主 agent（terminal_open；交互式/Workspace/master）。 */
export async function terminalOpen(input: {
  homeId: string
  harness: string
  cols: number
  rows: number
}): Promise<ExecStartOutcome> {
  // home 路径由后端按 homeId 从握手 homes 解析（F-TERM-50），前端不传
  return invoke<ExecStartOutcome>('terminal_open', {
    homeId: input.homeId,
    harness: input.harness,
    cols: input.cols,
    rows: input.rows,
  })
}

/** 连接终端：字节经 channel（ArrayBuffer）送达；stale/incompatible 是合法
 * 结果（不抛错）。同一 exec 只保留一个 attach（宿主端踢旧）。 */
export async function terminalAttach(input: {
  execId: string
  cols: number
  rows: number
  lastOffset: number
  channel: Channel<TerminalChannelMessage>
}): Promise<TerminalAttachResult> {
  return invoke<TerminalAttachResult>('terminal_attach', {
    execId: input.execId,
    cols: input.cols,
    rows: input.rows,
    lastOffset: input.lastOffset,
    channel: input.channel,
  })
}

export async function terminalWrite(
  execId: string,
  generation: number,
  bytes: Uint8Array,
): Promise<void> {
  return invoke<void>('terminal_write', { execId, generation, bytes: Array.from(bytes) })
}

/** F-TERM-30 credit/ack：xterm write 回调落地后回报已消费字节数。 */
export async function terminalAck(
  execId: string,
  generation: number,
  bytes: number,
): Promise<void> {
  return invoke<void>('terminal_ack', { execId, generation, bytes })
}

export async function terminalResize(
  execId: string,
  generation: number,
  cols: number,
  rows: number,
): Promise<void> {
  return invoke<void>('terminal_resize', { execId, generation, cols, rows })
}

export async function terminalDetach(
  execId: string,
  generation: number,
): Promise<void> {
  return invoke<void>('terminal_detach', { execId, generation })
}

/** F-TERM-40(3)：读取 shim 收尾写出的最后一屏（`<execId>.screen`）。 */
export async function terminalScreen(execId: string): Promise<string> {
  return invoke<string>('terminal_screen', { execId })
}

/** U10/R13：恢复会话——旧 shim 仍存活时先停止（等待 finalize），再在同一
 * agent 上以 interactive/master 追加 exec（resume 用最新 harnessSessionRef）。 */
export async function terminalResume(input: {
  execId: string
  cols: number
  rows: number
}): Promise<ExecStartOutcome> {
  return invoke<ExecStartOutcome>('terminal_resume', {
    execId: input.execId,
    cols: input.cols,
    rows: input.rows,
  })
}

/** U13/R22：接管已停止的子 agent（terminal_takeover；interactive/takeover，
 * 续接 last_session_id，cwd 是子 agent 自己的工作区）。 */
export async function terminalTakeover(input: {
  homeId: string
  agentId: string
  cols: number
  rows: number
}): Promise<ExecStartOutcome> {
  return invoke<ExecStartOutcome>('terminal_takeover', {
    homeId: input.homeId,
    agentId: input.agentId,
    cols: input.cols,
    rows: input.rows,
  })
}

/** U13/KTD18：接管 exec 的状态裁决完成（或节点已删除）——清除待裁决标记。 */
export async function takeoverDecisionClear(execId: string): Promise<void> {
  return invoke<void>('takeover_decision_clear', { execId })
}

// ── U3 桌面端自有设置（exec/desktop.json，KTD5）──────────────────────────

/** 读桌面端设置视图：文件缺失/损坏回落默认值（损坏带 warning，不阻塞）。 */
export async function desktopSettingsGet(): Promise<DesktopSettingsView> {
  return invoke<DesktopSettingsView>('desktop_settings_get')
}

/** merge 语义保存（只覆盖 patch 里出现的键），返回保存后的视图。
 * 无效值返回 `INVALID_INPUT：…` 文本错误。 */
export async function desktopSettingsSet(patch: Partial<DesktopSettings>): Promise<DesktopSettingsView> {
  return invoke<DesktopSettingsView>('desktop_settings_set', { patch })
}
