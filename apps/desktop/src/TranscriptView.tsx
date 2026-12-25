/**
 * U5 (R-E): TranscriptView —— 选中 agent 当前查看的 exec 的尾窗渲染。
 *
 * 虚拟化为手写实现（repo 无滚动依赖，不新增 npm 包）：固定行高 + 视口
 * 窗口切片（visibleRange 纯函数），滚动/事件到达时重算。行高固定换取
 * 简单可靠的切片语义，raw 行不做 Markdown 渲染（可变高度会破坏窗口
 * 坐标）；stdout/stderr 用样式区分，session_start/exit 结构化呈现。
 *
 * 行高 22px 不变量（验收 F-ACC-5 回归：行内多行文本曾互相叠印）：虚拟化
 * 切片单位是**渲染行**而非事件——flattenEvents 把每个事件展开为单条文本
 * 行（多行 prompt 拆行、`\r` 按换行处理、ANSI 转义/控制符剥除），CSS 的
 * `white-space: pre` 不再有产生高于 22px 的行的输入。
 *
 * 自动跟随（原 §九-13）：视口近底（FOLLOW_THRESHOLD_PX）才跟随新事件；
 * 上滚解除跟随并显示「回到最新 (N)」pill，点击回贴底恢复。live 且长时间
 * 无输出（IDLE_THRESHOLD_MS）显示「长时间无输出」提示（§3.2）。
 */
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import type { TranscriptEvent } from './bridge'
import type { AgentRecord, ExecRecord } from './types'
import { agentDisplayName, ConfirmStopButton } from './agentUi'
import { MarkdownText } from './MarkdownText'
import {
  IconBolt,
  IconChat,
  IconDoc,
  IconPlay,
  IconStopSquare,
  IconThink,
  IconTool,
  IconWarn,
} from './icons'

import {
  ROW_HEIGHT_PX, IDLE_RECHECK_MS, shouldFollow, visibleRange, isIdle,
  flattenEvents, groupTurns, usageLabel, prettyJson, firstLine, type TranscriptLine, type MessageGroup,
} from '../../desktop-shared/transcript'
export * from '../../desktop-shared/transcript'

interface Props {
  agent: AgentRecord | null
  /** 默认显示最新执行；切换历史时不能沿用 agent 的实时状态。 */
  viewedExec?: ExecRecord
  events: TranscriptEvent[]
  /** 本 exec 已认领项数（两段式确认文案的 N；未知为 null） */
  claimed?: number | null
  onStopAgent?: () => void
  /** U10：空闲 agent 一键续跑（Agents 面板入口；live 时不渲染） */
  onResumeAgent?: () => void
  /** U14：该 agent 的 run 中待人工确认（信任门）的 item 数——流尾提示指路 */
  awaitingCount?: number | null
  /** F-DEL：删除 agent（继续执行右侧红色按钮；确认弹窗由 AgentsPanel 呈现） */
  onDeleteAgent?: () => void
  /** 当前显示的 exec 的发起方标注（AgentsPanel 决定是否有内容） */
  origin?: ReactNode
  /** 多 exec 的切换条（F-TERM-155；放在头部工具行） */
  execSwitch?: ReactNode
}

export function TranscriptView({
  agent,
  viewedExec,
  events,
  claimed = null,
  onStopAgent,
  onResumeAgent,
  awaitingCount = null,
  onDeleteAgent,
  origin,
  execSwitch,
}: Props) {
  const scrollRef = useRef<HTMLDivElement | null>(null)
  const [follow, setFollow] = useState(true)
  const [unseen, setUnseen] = useState(0)
  const [range, setRange] = useState({ start: 0, end: 0 })
  /** U-VIEW：普通（消息分组）/ Raw（行式）双视图；默认普通 */
  const [viewMode, setViewMode] = useState<'normal' | 'raw'>('normal')
  const followRef = useRef(true)
  const lastSeenRef = useRef(0)
  // idle 求值用的时钟 tick：事件静默时不发生重渲染，Date.now() 只在渲染期
  // 求值会让「长时间无输出」在 60s 静默场景永不出现——live 期间用 interval
  // 定期 bump（cleanup 与 live 翻转时清理）。
  const [nowTick, setNowTick] = useState(() => Date.now())
  const latest = agent?.execs.find(e => e.execId === agent.lastExecId) ?? agent?.execs.at(-1)
  const exec = viewedExec ?? latest
  const historical = exec?.execId !== latest?.execId
  const live = !historical && agent?.attachment === 'live' && (agent.status === 'running' || agent.status === 'starting')
  useEffect(() => {
    if (!live) return
    const timer = setInterval(() => setNowTick(Date.now()), IDLE_RECHECK_MS)
    return () => clearInterval(timer)
  }, [live])

  // events 是 store 尾窗的稳定数组引用（原地追加）——用 length 感知新事件；
  // 身份变化（切换 exec）由父组件按 execId 换 key（整体重挂载）解决。
  // lines 随 length 变化重展开（数组引用不变，dep 必须含 length）。
  const lines = useMemo(() => flattenEvents(events), [events, events.length])
  useEffect(() => {
    const el = scrollRef.current
    if (followRef.current) {
      lastSeenRef.current = lines.length
      setUnseen(0)
      // 直接赋值 scrollTop（不用 scrollTo：jsdom 无实现，测试以实例属性覆写验证）
      if (el) el.scrollTop = el.scrollHeight
    } else {
      setUnseen(lines.length - lastSeenRef.current)
    }
    if (el) setRange(visibleRange(el.scrollTop, el.clientHeight, lines.length))
    // viewMode 参与：切回 Raw 时 range 需重算（否则初始 {0,0} 切片为空）
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [events, events.length, viewMode])

  const handleScroll = () => {
    const el = scrollRef.current
    if (!el) return
    const nowFollow = shouldFollow(el.scrollTop, el.scrollHeight, el.clientHeight)
    followRef.current = nowFollow
    setFollow(nowFollow)
    if (nowFollow) {
      lastSeenRef.current = lines.length
      setUnseen(0)
    }
    setRange(visibleRange(el.scrollTop, el.clientHeight, lines.length))
  }

  const jumpToLatest = () => {
    const el = scrollRef.current
    followRef.current = true
    setFollow(true)
    lastSeenRef.current = lines.length
    setUnseen(0)
    if (el) {
      el.scrollTop = el.scrollHeight
      setRange(visibleRange(el.scrollTop, el.clientHeight, lines.length))
    }
  }

  if (!agent) {
    return <p className="empty-hint transcript-hint">从左侧选择一个 Agent 查看消息流</p>
  }

  const lastTsMs = events.length > 0 ? Number(events[events.length - 1].ts) : undefined
  const idle = live && isIdle(lastTsMs, nowTick)
  const slice = lines.slice(range.start, range.end)
  // F-TERM-169：失败详情——行内单行截断后关键内容看不到（model_not_found、
  // 「重新派发」的操作提示都被截掉），详情面板要给完整 failureDetail
  //（行内 title 悬停保留）。只取当前查看的 exec 的记录值，换行原样呈现。
  const failureDetail = historical || agent.status === 'failed' ? exec?.failureDetail ?? null : null

  return (
    <div className="transcript-view">
      {/* §117：头部结构固定——身份与操作一行、exec 切换与视图一行。发起方
          只属于部分 exec，放在身份行的文字槽里，切换时不改变头部高度 */}
      <div className="t-header">
        <div className="t-header-main">
          <span className="agent-name">{agentDisplayName(agent)}</span>
          {historical
            ? <span className="chip agent-status">历史记录</span>
            : <span className={`chip agent-status st-${agent.status}`}>{agent.status}</span>}
          {origin}
          <span className="row-spacer" />
          {/* F-EXEC-5：orphan（不受控、pid 存活）不可续跑——append 会把
              attachment 覆盖回 Live 丢失追踪；指路「请先强制终止」（入口在
              左侧列表行的「强制终止」按钮）。 */}
          {!historical && !live && agent.attachment === 'orphan' && (
            <span
              className="orphan-badge"
              title="执行进程已丢失、harness 仍在运行：请先在列表中强制终止该 agent，再重新派发"
            >
              续跑不可用·请先强制终止
            </span>
          )}
          {!live && onResumeAgent && agent.attachment !== 'orphan' && (
            <button
              className="chip"
              onClick={onResumeAgent}
              title={
                agent.lastSessionId
                  ? `续跑上次会话（${agent.lastSessionId.slice(0, 8)}…）——保留该 agent 的模型上下文`
                  : '该 Agent 无历史会话——将新开会话执行其关联 ticket'
              }
            >
              继续执行
            </button>
          )}
          {!live && onDeleteAgent && (
            <button
              className="chip danger-chip"
              title="删除该 agent（不可恢复）"
              onClick={onDeleteAgent}
            >
              删除
            </button>
          )}
          {live && onStopAgent && <ConfirmStopButton claimed={claimed} onConfirm={onStopAgent} />}
        </div>
        <div className="t-header-tools">
          {execSwitch}
          <span className="row-spacer" />
          <button
            className={`chip${viewMode === 'normal' ? ' active' : ''}`}
            title="按消息类型分组呈现（思考/工具块折叠，对齐 dsh 交互）"
            onClick={() => setViewMode('normal')}
          >
            普通
          </button>
          <button
            className={`chip${viewMode === 'raw' ? ' active' : ''}`}
            title="原始行式视图（逐行，含未解析输出）"
            onClick={() => setViewMode('raw')}
          >
            Raw
          </button>
        </div>
      </div>
      {failureDetail !== null && (
        <div className="t-failure-detail" role="alert" title={failureDetail}>
          {failureDetail}
        </div>
      )}
      {events.length === 0 ? (
        <p className="empty-hint transcript-hint">
          {live
            ? '尚无输出——等待 agent 产生事件…'
            : '该执行已结束，无输出记录（历史尾部已尝试回载）'}
        </p>
      ) : viewMode === 'normal' ? (
        <NormalTranscriptView events={events} live={live} harness={agent.harness} />
      ) : (
        <div className="t-scroll-wrap">
          <div className="t-scroll" ref={scrollRef} onScroll={handleScroll}>
            <div className="t-canvas" style={{ height: lines.length * ROW_HEIGHT_PX }}>
              {slice.map((line, index) => (
                <TranscriptRow
                  key={line.key}
                  line={line}
                  top={(range.start + index) * ROW_HEIGHT_PX}
                />
              ))}
            </div>
          </div>
          {!follow && (
            <button className="follow-pill" onClick={jumpToLatest}>
              回到最新 ({unseen})
            </button>
          )}
        </div>
      )}
      {idle && <p className="idle-hint">长时间无输出——agent 可能仍在等待外部操作</p>}
      {(awaitingCount ?? 0) > 0 && (
        // U14：信任门提示——agent 的完成主张待人工裁决（Runs 面板处理）
        <p className="idle-hint trust-gate-hint">
          ⚠ {awaitingCount} 项完成待人工确认（agent 绕过了 run 纪律的完成上报）——在下方弹窗中「确认 / 打回」
        </p>
      )}
    </div>
  )
}

/** 普通视图（U-VIEW）：消息分组呈现。不做行级虚拟化——尾窗事件有界
 *（2000 条），分组后 DOM 规模可控；折叠交互对齐 dsh（thinking 与工具
 * 执行默认折叠、点击展开）。 */
function NormalTranscriptView({ events, live, harness }: { events: TranscriptEvent[]; live: boolean; harness: string }) {
  // events 是 store 尾窗的稳定数组引用（原地追加）——memo 依赖必须含
  // length 才能感知实时事件（raw 视图 effect 同款；首版漏了 → 运行中
  // 永不更新、结束后也不显示，实测抓到）
  const turns = useMemo(() => groupTurns(events), [events, events.length])
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})
  const scrollRef = useRef<HTMLDivElement | null>(null)
  const stickRef = useRef(true)
  useEffect(() => {
    const el = scrollRef.current
    if (el && stickRef.current) el.scrollTop = el.scrollHeight
  }, [turns])
  return (
    <div className="t-scroll-wrap">
      <div
        className="t-scroll normal-scroll"
        ref={scrollRef}
        onScroll={() => {
          const el = scrollRef.current
          if (!el) return
          stickRef.current = shouldFollow(el.scrollTop, el.scrollHeight, el.clientHeight)
        }}
      >
        <div className="msg-list">
          {turns.map((turn, i) => {
            const first = turn.entries[0]
            const isSeparator =
              turn.entries.length === 1 && (first.kind === 'start' || first.kind === 'exit')
            if (isSeparator) {
              const entry = first as Extract<MessageGroup, { kind: 'start' | 'exit' }>
              const startOpen = expanded[String(i)] === true
              return entry.kind === 'start' ? (
                <div key={i} className="msg-row msg-start">
                  <span className="msg-icon"><IconPlay /></span>
                  {entry.fullText !== entry.text ? (
                    // F-TERM-210：有 prompt 时默认缩略，点击切换全文
                    <button
                      className="msg-fold msg-start-fold"
                      onClick={() => setExpanded(s => ({ ...s, [String(i)]: !startOpen }))}
                      aria-expanded={startOpen}
                    >
                      <span className="msg-text-body">
                        {startOpen ? entry.fullText : entry.text} {startOpen ? '▾' : '▸'}
                      </span>
                    </button>
                  ) : (
                    <span className="msg-text-body">{entry.text}</span>
                  )}
                </div>
              ) : (
                <div key={i} className={`msg-row msg-exit${entry.failed ? ' msg-failed' : ''}`}>
                  <span className="msg-icon">{entry.failed ? <IconWarn /> : <IconStopSquare />}</span>
                  <span className="msg-text-body">{entry.text}</span>
                </div>
              )
            }
            const textEntries = turn.entries.filter(e => e.kind === 'text')
            const open = expanded[String(i)] === true
            const running = live && !turn.answered && i === turns.length - 1
            return (
              <div key={i} className="msg-turn">
                {/* 轮头摘要：icon 前置 + 颜色（无竖线） */}
                {turn.answered ? (
                  <button className="msg-fold turn-head" onClick={() => setExpanded(s => ({ ...s, [String(i)]: !open }))} aria-expanded={open}>
                    <span className="msg-icon"><IconDoc /></span>
                    <span className="msg-text-body">
                      {turn.thinkingCount > 0 ? `思考 · ` : ''}
                      {turn.toolCount > 0 ? `${turn.toolCount} 次工具调用` : ''}
                      {turn.thinkingCount === 0 && turn.toolCount === 0 ? '处理' : ''}
                      {turn.durationMs != null ? ` · ${(turn.durationMs / 1000).toFixed(1)}s` : ''}
                      {open ? ' ▾' : ' ▸'}
                    </span>
                  </button>
                ) : null}
                {/* 展开后的过程明细：icon + 左侧细竖线包裹（嵌套层级） */}
                {(open || running || !turn.answered) && turn.entries.some(e => e.kind !== 'text') ? (
                  <div className="turn-detail">
                    {turn.entries.map((group, j) => {
                      const entryOpen = expanded[`${i}-${j}`] === true
                      const toggle = () => setExpanded(s => ({ ...s, [`${i}-${j}`]: !entryOpen }))
                      switch (group.kind) {
                        case 'thinking':
                          return (
                            <div key={j} className="msg-block msg-thinking">
                              <button className="msg-fold" onClick={toggle} aria-expanded={entryOpen}>
                                <span className="msg-icon"><IconThink /></span>
                                <span className="msg-text-body">思考 {entryOpen ? '▾' : '▸'}</span>
                              </button>
                              {entryOpen ? (
                                <pre className="msg-body">{group.text}</pre>
                              ) : (
                                <div className="msg-summary">{firstLine(group.text)}</div>
                              )}
                            </div>
                          )
                        case 'tool':
                          return (
                            <div key={j} className={`msg-block msg-tool${group.isError ? ' msg-tool-error' : ''}`}>
                              <button className="msg-fold" onClick={toggle} aria-expanded={entryOpen}>
                                <span className="msg-icon"><IconTool /></span>
                                <span className="msg-text-body">
                                  {group.name}
                                  {group.summary ? ` · ${firstLine(group.summary)}` : group.pendingResult ? ' · …' : ''} {entryOpen ? '▾' : '▸'}
                                </span>
                              </button>
                              {entryOpen ? (
                                <>
                                  <pre className="msg-body">{prettyJson(group.input)}</pre>
                                  {group.summary ? (
                                    <pre className={`msg-body${group.isError ? ' msg-body-error' : ''}`}>
                                      {group.summary.length > 600 ? `${group.summary.slice(0, 600)}\n…（截断，完整内容见 Raw 视图 / raw.log）` : group.summary}
                                    </pre>
                                  ) : null}
                                </>
                              ) : null}
                            </div>
                          )
                        case 'error':
                          return (
                            <div key={j} className="msg-row msg-error">
                              <span className="msg-icon"><IconWarn /></span>
                              <span className="msg-text-body">{group.text}</span>
                            </div>
                          )
                        case 'raw':
                          return (
                            <div key={j} className={`msg-row${group.stream === 'stderr' ? ' msg-stderr' : ''}`}>
                              <span className="msg-icon"><IconDoc /></span>
                              <span className="msg-text-body">{group.text}</span>
                            </div>
                          )
                        default:
                          return null
                      }
                    })}
                  </div>
                ) : null}
                {/* 轮末回答：markdown 正文（icon 前置 💬） */}
                {textEntries.map((group, j) =>
                  group.kind === 'text' ? (
                    <div key={`t${j}`} className="msg-row msg-text">
                      <span className="msg-icon"><IconChat /></span>
                      <div className="msg-text-body md-prose">
                        <MarkdownText text={group.text} />
                      </div>
                    </div>
                  ) : null,
                )}
                {/* Codex 的 cumulative 事件是会话累计，执行增量已另行归档。 */}
                {turn.usage ? (
                  <div className="msg-row msg-usage">
                    <span className="msg-icon"><IconBolt /></span>
                    <span className="msg-text-body">
                      {usageLabel(turn.usage, harness)}
                    </span>
                  </div>
                ) : null}
              </div>
            )
          })}
          {live && <div className="msg-row msg-running">● 运行中…</div>}
        </div>
      </div>
    </div>
  )
}

function TranscriptRow({ line, top }: { line: TranscriptLine; top: number }) {
  const style = { top, left: 0, right: 0 } as const
  if (line.kind === 'exit') {
    return (
      <div className={`t-row t-exit${line.failed ? ' t-failed' : ''}`} style={style}>
        {line.text}
      </div>
    )
  }
  const cls =
    line.kind === 'start'
      ? 't-row t-start'
      : line.kind === 'err'
        ? 't-row t-stderr'
        : line.kind === 'think'
          ? 't-row t-think'
          : line.kind === 'tool'
            ? 't-row t-tool'
            : line.kind === 'toolres'
              ? `t-row t-toolres${line.toolError ? ' t-toolres-error' : ''}`
              : line.kind === 'usage'
                ? 't-row t-usage'
                : 't-row'
  return (
    <div className={cls} style={style}>
      {line.text}
    </div>
  )
}
