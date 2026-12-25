// Shared desktop transcript events and pure presentation helpers. Keep host APIs out of this module.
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

export const ROW_HEIGHT_PX = 22
export const OVERSCAN_ROWS = 10
export const FOLLOW_THRESHOLD_PX = 40
export const IDLE_THRESHOLD_MS = 60_000
/** live 期间 idle 提示的重估周期（无新事件不触发渲染，必须定时强制重估） */
export const IDLE_RECHECK_MS = 15_000

/** 视口近底判定（纯函数——jsdom 无布局也能测跟随语义）。 */
export function shouldFollow(
  scrollTop: number,
  scrollHeight: number,
  clientHeight: number,
  threshold: number = FOLLOW_THRESHOLD_PX,
): boolean {
  return scrollHeight - scrollTop - clientHeight <= threshold
}

/** 视口窗口切片（纯函数）：[start, end) 含 overscan，收拢到 [0, total]。 */
export function visibleRange(
  scrollTop: number,
  clientHeight: number,
  total: number,
  rowHeight: number = ROW_HEIGHT_PX,
  overscan: number = OVERSCAN_ROWS,
): { start: number; end: number } {
  if (total <= 0) return { start: 0, end: 0 }
  const start = Math.max(0, Math.floor(scrollTop / rowHeight) - overscan)
  const end = Math.min(total, start + Math.ceil(clientHeight / rowHeight) + overscan * 2)
  return { start, end }
}

/** 距最后一条事件超过阈值（且 live）→ 「长时间无输出」。 */
export function isIdle(
  lastEventTsMs: number | undefined,
  nowMs: number,
  threshold: number = IDLE_THRESHOLD_MS,
): boolean {
  if (lastEventTsMs === undefined) return false
  return nowMs - lastEventTsMs > threshold
}

/** 渲染行：虚拟化的原子单位，恰好一条单行文本（行高 22px 不变量）。 */
export interface TranscriptLine {
  key: string
  kind: 'start' | 'exit' | 'out' | 'err' | 'think' | 'tool' | 'toolres' | 'usage'
  /** 仅 exit 行：status === 'failed' 时加 t-failed 红显 */
  failed?: boolean
  /** 仅 toolres 行：isError 红显 */
  toolError?: boolean
  text: string
}

const ANSI_PATTERN = /\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))/g
// 裸 C0 控制符（含垂直制表等）一并剥除——pre 下不可见且扰动行高
const CONTROL_PATTERN = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g

/** 剥 ANSI 转义（CSI/OSC 序列）与残留控制符；\r\n/\n/\r 留给 splitLines。 */
export function stripAnsi(text: string): string {
  return text.replace(ANSI_PATTERN, '').replace(CONTROL_PATTERN, '')
}

/** 按 \r\n / \n / \r 切行。CSS pre 会把 \r 渲染成换行——在数据层先展开，
 *  终端式 \r 覆盖重写按行展开呈现（不追踪最终帧，v1 语义）。 */
export function splitLines(text: string): string[] {
  return text.split(/\r\n|\n|\r/)
}

/** 事件流 → 渲染行流（纯函数）。多行来源：session_start 携带的完整
 *  DISPATCH_PROMPT（argv 内嵌 \n）、子进程输出中的 \r 进度重写。 */
export function flattenEvents(events: TranscriptEvent[]): TranscriptLine[] {
  const lines: TranscriptLine[] = []
  for (const event of events) {
    let kind: TranscriptLine['kind']
    let failed = false
    let toolError = false
    let text: string
    if (event.kind === 'session_start') {
      kind = 'start'
      text = `▶ ${event.program} ${event.args.join(' ')} · pid ${event.pid} · ${event.cwd}`
    } else if (event.kind === 'exit') {
      kind = 'exit'
      failed = event.status === 'failed'
      text = exitLabel(event)
    } else if (event.kind === 'assistant_text') {
      kind = 'out'
      text = event.text
    } else if (event.kind === 'assistant_thinking') {
      kind = 'think'
      text = event.text
    } else if (event.kind === 'tool_call') {
      kind = 'tool'
      const input = JSON.stringify(event.input ?? {})
      text = `⚙ ${event.name} ${input.length > 200 ? `${input.slice(0, 200)}…` : input}`
    } else if (event.kind === 'tool_result') {
      kind = 'toolres'
      toolError = event.isError
      text = `↳ ${event.summary}`
    } else if (event.kind === 'usage') {
      kind = 'usage'
      const tokens = event.tokens != null ? ` · ${event.tokens.toLocaleString()} tok` : ''
      const cost = event.cost != null ? ` · $${event.cost.toFixed(4)}` : ''
      text = `⚡${tokens}${cost}`
    } else if (event.kind === 'error') {
      kind = 'err'
      text = `⚠ ${event.message}`
    } else {
      kind = event.stream === 'stderr' ? 'err' : 'out'
      text = event.text
    }
    for (const [i, line] of splitLines(stripAnsi(text)).entries()) {
      // toolError 仅 toolres 行携带（深比较断言面保持最小）
      lines.push({
        key: `${event.kind}-${event.seq}-${i}`,
        kind,
        failed,
        ...(kind === 'toolres' ? { toolError } : {}),
        text: line,
      })
    }
  }
  return lines
}

/** 普通视图的消息分组（U-VIEW）：统一事件 → 聊天式消息块。
 * tool_call 与其后的 tool_result 配对一个条目；thinking 块独立可折叠；
 * start/exit 保持单行。纯函数供测试。 */
export type MessageGroup =
  | { kind: 'start'; text: string; fullText: string }
  | { kind: 'exit'; text: string; failed: boolean }
  | { kind: 'thinking'; text: string }
  | { kind: 'text'; text: string }
  | { kind: 'tool'; name: string; input: string; summary: string; isError: boolean; pendingResult?: boolean; toolId?: string }
  | { kind: 'error'; text: string }
  | { kind: 'raw'; stream: string; text: string }

/**
 * F-TERM-212(3)：这些 flag 的**值**不是 prompt（model / resume 会话 /
 * output-format / mode / MCP 注入路径——与 harness.rs 描述符同源：pi 的
 * resume 是 --session、omp/claude 是 --resume/--session-id）。flag 值
 * 形如 --flag=value 时不占下一个参数位。
 */
const PROMPT_VALUE_FLAGS = new Set([
  '--model', '--mcp-config', '--settings', '--resume', '--session-id',
  '--session', '--output-format', '--mode', '--format', '--list-models',
])

/** F-TERM-212(3)：argv 里的位置参数（不以 `-` 开头、且不是带值 flag 的
 * 值）——headless 的 prompt 是唯一的位置参数。 */
const positionalArgs = (args: string[]): string[] => {
  const out: string[] = []
  let skipNext = false
  for (const a of args) {
    if (skipNext) {
      skipNext = false
      if (!a.startsWith('-')) continue // 带值 flag 的值：跳过
    }
    if (a.startsWith('-')) {
      if (!a.includes('=')) skipNext = PROMPT_VALUE_FLAGS.has(a)
      continue
    }
    out.push(a)
  }
  return out
}

/** F-TERM-210：普通视图启动行的缩略——程序名 + pid + prompt 开头（完整
 * argv 挂 fullText，可展开）。prompt 只在能确定时显示（位置参数，见
 * positionalArgs）——claude/pi 的 headless prompt 约 2300 字符，不缩略
 * 会占掉大半屏（§136）；无 prompt（交互式/续跑）时只显示程序名 + pid，
 * 不显示模型名、session ID 或路径。Raw 视图与 session_start 事件本身
 * 不受影响。 */
const startHead = (program: string, args: string[], pid: number): string => {
  const name = program.split('/').pop() ?? program
  const prompt = positionalArgs(args).sort((a, b) => b.length - a.length)[0] ?? ''
  if (prompt === '') return `▶ ${name} · pid ${pid}`
  const head = prompt.split('\n')[0].slice(0, 60)
  const clipped = head.length < prompt.length ? `${head}…` : head
  return `▶ ${name} · pid ${pid} · ${clipped}`
}


/** 普通视图的轮次结构（U-VIEW2，对齐 dsh Turn 语义）：一轮 = 一段过程
 *（思考/工具/原始输出）+ 轮末回答（assistant_text）+ 可选用量。完成的轮
 * 折叠为摘要头（已思考 · N 次工具调用 · 用时——数据有就显示）；运行中
 * 轮平铺。session_start/exit 是轮外的顶层分隔行。纯函数供测试。 */
export interface Turn {
  /** 轮内过程与回答条目（MessageGroup 同构，含 text 终答） */
  entries: MessageGroup[]
  /** 过程行计数（thinking + tool） */
  thinkingCount: number
  toolCount: number
  /** 首尾事件 ts 差（毫秒；事件缺 ts 时为 null——有就显示没有就空着） */
  durationMs: number | null
  /** 轮末用量（事件携带时） */
  usage: { tokens?: number | null; cost?: number | null; scope?: 'message' | 'cumulative' } | null
  /** 已收到 assistant_text（轮完成）——之后的事件开新轮 */
  answered: boolean
}

function exitLabel(event: ExitTranscriptEvent) {
  return `■ ${event.status}${event.code !== null ? ` · code ${event.code}` : ''}${event.killReason ? ` · ${event.killReason}` : ''} · ${(event.durationMs / 1000).toFixed(1)}s`
}

export function usageLabel(usage: NonNullable<Turn['usage']>, harness: string) {
  const label = harness === 'codex' && usage.scope === 'cumulative' ? '会话累计用量' : '本轮用量'
  return [
    label,
    usage.tokens != null && usage.tokens.toLocaleString() + ' tok',
    usage.cost != null && '$' + usage.cost.toFixed(4),
  ]
    .filter(Boolean)
    .join(' · ')
}

function sumReported(previous?: number | null, next?: number | null): number | null {
  if (previous == null && next == null) return null
  return (previous ?? 0) + (next ?? 0)
}

function pendingTool(entries: MessageGroup[], toolId?: string) {
  for (let i = entries.length - 1; i >= 0; i--) {
    const entry = entries[i]
    if (entry.kind === 'tool' && entry.pendingResult && entry.toolId === toolId) {
      return entry
    }
  }
}

export function groupTurns(events: TranscriptEvent[]): Turn[] {
  const turns: Turn[] = []
  let current: Turn = { entries: [], thinkingCount: 0, toolCount: 0, durationMs: null, usage: null, answered: false }
  let firstTs: number | null = null
  let lastTs: number | null = null
  const sealTurn = () => {
    if (current.entries.length === 0) {
      return // 空轮不产出
    }
    current.durationMs =
      firstTs !== null && lastTs !== null && lastTs >= firstTs ? lastTs - firstTs : null
    turns.push(current)
    current = { entries: [], thinkingCount: 0, toolCount: 0, durationMs: null, usage: null, answered: false }
    firstTs = null
    lastTs = null
  }
  for (const event of events) {
    // 已答轮的延后封口（dsh 时序：usage 在回答之后到达，须归入本轮）——
    // 新过程/新回答事件才真正开新轮。先于 ts 记账：新轮首事件的时间戳
    // 不得污染上一轮时长。
    if (
      current.answered &&
      (event.kind === 'assistant_thinking' ||
        event.kind === 'tool_call' ||
        (event.kind === 'assistant_text' && current.entries.some(e => e.kind === 'text')))
    ) {
      sealTurn()
    }
    const ts = Number(event.ts)
    if (Number.isFinite(ts) && ts > 0) {
      if (firstTs === null) firstTs = ts
      lastTs = ts
    }
    // start/exit 是顶层分隔：封当前轮后单独成块（不进 Turn）
    if (event.kind === 'session_start' || event.kind === 'exit') {
      sealTurn()
      current.entries.push(
        event.kind === 'session_start'
          ? {
              kind: 'start',
              // F-TERM-210：默认缩略行；fullText 是完整 argv（展开显示）
              text: startHead(event.program, event.args, event.pid),
              fullText: `▶ ${event.program} ${event.args.join(' ')} · pid ${event.pid}`,
            }
          : {
              kind: 'exit',
              text: exitLabel(event),
              failed: event.status === 'failed',
            },
      )
      current.answered = true // 分隔块独立成「轮」展示（不折叠）
      sealTurn()
      continue
    }
    switch (event.kind) {
      case 'assistant_text':
        current.entries.push({ kind: 'text', text: event.text })
        current.answered = true
        break
      case 'assistant_thinking':
        current.thinkingCount += 1
        current.entries.push({ kind: 'thinking', text: event.text })
        break
      case 'tool_call': {
        current.toolCount += 1
        const input = JSON.stringify(event.input ?? {})
        current.entries.push({
          kind: 'tool',
          name: event.name,
          input,
          summary: '',
          isError: false,
          pendingResult: true,
          // F-TERM-201：记下工具 ID，结果按 ID 配对（并行多工具不错位）
          toolId: event.toolId,
        })
        break
      }
      case 'tool_result': {
        // F-TERM-201：结果带 toolId 时按 ID 配对（一轮并行多个工具时结果
        // 可能乱序，按顺序猜会错位）；无 ID 时只配对到本轮最后一个同样
        // 无 ID 的待结果工具。F-TERM-207(2)：带 ID 但配不上（流截断/跨轮
        // 残留）时**不得回退**顺序配对——错配比不配更糟，独立 raw 呈现。
        // F-TERM-208：配不上时先查已封口的轮（结果晚到、轮已被文本封口；
        // 子 agent 场景实测：Agent 工具的结果在内联文本/子工具之后的轮里
        // 才回来），仍配不上才独立 raw
        let pending = pendingTool(current.entries, event.toolId)
        if (!pending && event.toolId !== undefined) {
          for (let i = turns.length - 1; i >= 0 && !pending; i--) {
            pending = pendingTool(turns[i].entries, event.toolId)
          }
        }
        if (pending) {
          pending.summary = event.summary
          pending.isError = event.isError
          pending.pendingResult = false
        } else {
          current.entries.push({ kind: 'raw', stream: 'stdout', text: `↳ ${event.summary}` })
        }
        break
      }
      case 'usage':
        // 与 executor 的 UsageTotals 一致：逐步用量求和，累计或旧版无 scope
        // 的快照取末值，优先于逐步用量。
        if (event.scope !== 'message' || !current.usage) {
          current.usage = { tokens: event.tokens ?? null, cost: event.cost ?? null, scope: event.scope }
        } else if (current.usage.scope === 'message') {
          current.usage.tokens = sumReported(current.usage.tokens, event.tokens)
          current.usage.cost = sumReported(current.usage.cost, event.cost)
        }
        break
      case 'error':
        current.entries.push({ kind: 'error', text: `⚠ ${event.message}` })
        break
      default: {
        // raw 行：JSON 形状（旧数据/未解析流）不进普通视图——Raw 视图
        // 才是它的归属地；纯文本（echo 输出等）正常显示
        const line = (event as { text: string }).text ?? ''
        if (!line.trimStart().startsWith('{')) {
          current.entries.push({
            kind: 'raw',
            stream: (event as { stream: string }).stream ?? 'stdout',
            text: line,
          })
        }
        break
      }
    }
  }
  sealTurn()
  return turns
}

export function prettyJson(input: string): string {
  try {
    return JSON.stringify(JSON.parse(input), null, 2)
  } catch {
    return input
  }
}

export function firstLine(text: string): string {
  const line = text.split('\n')[0] ?? ''
  return line.length > 80 ? `${line.slice(0, 80)}…` : line
}
