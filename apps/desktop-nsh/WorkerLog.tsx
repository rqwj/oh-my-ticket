import {
  cleanup,
  computed,
  effect,
  List,
  Scroll,
  signal,
  Text,
  View,
  type ListRef,
  type ScrollEvent,
  type ScrollRef,
} from 'nsh'
import { TextView } from 'nsh/base'
import { theme } from './theme'
import {
  firstLine,
  flattenEvents,
  groupTurns,
  usageLabel,
  IDLE_RECHECK_MS,
  isIdle,
  prettyJson,
  ROW_HEIGHT_PX,
  shouldFollow,
  type MessageGroup,
  type TranscriptEvent,
  type TranscriptLine,
  type Turn,
} from '../desktop-shared/transcript'
import { Icon, type IconName } from './Icon'
import type { Store } from './store'
import { Button, caption, mono, row } from './ui'

const bg = '#0d1117'
const border = '#30363d'
const text = '#e6edf3'
const muted = '#9ba7b5'
const blue = '#79c0ff'
const danger = '#ff7b72'
const green = '#56d364'
const body = { color: text, fontSize: 13, lineHeight: 21, userSelect: 'text' } as const
const code = { ...mono, color: '#c9d1d9', lineHeight: 19, userSelect: 'text' } as const
const indent = { marginLeft: 25, borderLeftWidth: 1, borderColor: border, paddingLeft: 12, gap: 6 } as const
const surface = { flex: 1, backgroundColor: bg, borderRadius: 9, overflow: 'hidden' } as const

function rawColor(line: TranscriptLine) {
  if (line.failed || line.toolError) return danger
  return {
    start: theme().bright,
    exit: muted,
    err: '#ffa198',
    think: muted,
    tool: blue,
    toolres: muted,
    usage: green,
    out: text,
  }[line.kind]
}

function turnLabel(turn: Turn) {
  return [
    turn.thinkingCount > 0 && '思考',
    turn.toolCount > 0 && turn.toolCount + ' 次工具调用',
    !turn.thinkingCount && !turn.toolCount && '处理',
    turn.durationMs != null && (turn.durationMs / 1000).toFixed(1) + 's',
  ]
    .filter(Boolean)
    .join(' · ')
}

interface Folds {
  open: (id: string) => boolean
  toggle: (id: string) => void
}

function Fold(p: { folds: Folds; id: string; label: string; color: string; icon: IconName }) {
  return (
    <View
      role="button"
      testID={p.id}
      onPress={() => p.folds.toggle(p.id)}
      style={{ ...row, cursor: 'pointer', paddingVertical: 3, borderRadius: 4 }}
      hoverStyle={{ backgroundColor: '#1c2632' }}
    >
      <Icon name={p.icon} color={p.color} />
      <Text style={{ flex: 1, color: p.color, fontSize: 13, lineHeight: 20, numberOfLines: 2 }}>
        {p.label}
      </Text>
      <Icon name={p.folds.open(p.id) ? 'down' : 'right'} size={14} color={p.color} />
    </View>
  )
}

function LogLine(p: { icon: IconName; color: string; text: string; small?: boolean }) {
  return (
    <View style={{ ...row, alignItems: 'flex-start' }}>
      <View style={{ marginTop: 2 }}>
        <Icon name={p.icon} color={p.color} />
      </View>
      <Text style={{ ...body, ...(p.small ? caption : {}), color: p.color, flex: 1 }}>{p.text}</Text>
    </View>
  )
}

function Entry(p: { entry: MessageGroup; id: string; folds: Folds }) {
  const e = p.entry
  const open = () => p.folds.open(p.id)
  switch (e.kind) {
    case 'start':
      return (
        <View>
          <Fold
            folds={p.folds}
            id={p.id}
            label={e.text.replace(/^▶ /, '')}
            icon="start"
            color={theme().bright}
          />
          {open() && <Text style={{ ...code, marginLeft: 25 }}>{e.fullText.replace(/^▶ /, '')}</Text>}
        </View>
      )
    case 'exit':
      return (
        <LogLine
          icon={e.failed ? 'alert' : 'stop'}
          color={e.failed ? danger : muted}
          text={e.text.replace(/^■ /, '')}
        />
      )
    case 'thinking':
      return (
        <View>
          <Fold folds={p.folds} id={p.id} label="思考" icon="thought" color={muted} />
          <Text style={{ ...code, color: muted, marginLeft: 25 }}>{open() ? e.text : firstLine(e.text)}</Text>
        </View>
      )
    case 'tool': {
      const summary = e.summary ? ' · ' + firstLine(e.summary) : e.pendingResult ? ' · …' : ''
      return (
        <View>
          <Fold
            folds={p.folds}
            id={p.id}
            label={e.name + summary}
            icon="tool"
            color={e.isError ? danger : blue}
          />
          {open() && (
            <View style={{ ...indent, paddingVertical: 6 }}>
              <Text style={code}>{prettyJson(e.input)}</Text>
              {!!e.summary && (
                <Text style={{ ...code, color: e.isError ? danger : code.color }}>
                  {e.summary.length > 600
                    ? e.summary.slice(0, 600) + '\n…（截断，完整内容见 Raw 视图）'
                    : e.summary}
                </Text>
              )}
            </View>
          )}
        </View>
      )
    }
    case 'text':
      return (
        <View style={{ flexDirection: 'row', gap: 8, paddingVertical: 5 }}>
          <View style={{ marginTop: 3 }}>
            <Icon name="message" color={theme().bright} />
          </View>
          <View style={{ flex: 1 }}>
            <TextView
              markdown={e.text}
              selectable
              styles={{
                root: { color: text, fontSize: 14, lineHeight: 22 },
                heading: { color: text },
                code: { color: text, backgroundColor: '#273340' },
                codeBlock: { backgroundColor: '#161b22' },
                codeBlockCode: { color: text },
                link: { color: theme().bright },
                listMarker: { color: muted },
              }}
            />
          </View>
        </View>
      )
    case 'error':
      return <LogLine icon="alert" color={danger} text={e.text.replace(/^⚠ /, '')} />
    case 'raw':
      return <LogLine icon="output" color={e.stream === 'stderr' ? '#ffa198' : text} text={e.text} />
  }
}

function Round(p: { turn: Turn; id: string; folds: Folds; harness: string }) {
  const turn = p.turn
  const first = turn.entries[0]
  if (first.kind === 'start' || first.kind === 'exit') {
    return <Entry entry={first} id={p.id} folds={p.folds} />
  }
  return (
    <View style={{ gap: 5, paddingVertical: 8, borderBottomWidth: 1, borderColor: border }}>
      {turn.answered && <Fold folds={p.folds} id={p.id} label={turnLabel(turn)} color={text} icon="steps" />}
      {(!turn.answered || p.folds.open(p.id)) && (
        <View style={turn.answered ? indent : { gap: 4 }}>
          {turn.entries.map(
            (e, i) => e.kind !== 'text' && <Entry entry={e} id={p.id + '-' + i} folds={p.folds} />,
          )}
        </View>
      )}
      {turn.entries.map(
        (e, i) => e.kind === 'text' && <Entry entry={e} id={p.id + '-' + i} folds={p.folds} />,
      )}
      {turn.usage && <LogLine icon="usage" color={green} small text={usageLabel(turn.usage, p.harness)} />}
    </View>
  )
}

export function WorkerLog(props: {
  s: Store
  execId: string
  harness: string
  live: boolean
  failure?: string
}) {
  const latest = () => props.s.transcript(props.execId)
  const awaiting = () => props.s.awaitingCount(props.execId)
  const raw = signal(false)
  const follow = signal(true)
  const now = signal(Date.now())
  const idle = computed(() => props.live && isIdle(Number(latest().at(-1)?.ts), now()))
  const timer = setInterval(() => now.set(Date.now()), IDLE_RECHECK_MS)
  cleanup(() => clearInterval(timer))
  // While reading, keep the old view even if the first event falls off the tail
  // or the in-progress turn receives its final answer and collapses.
  const visible = computed((previous: TranscriptEvent[] | undefined) =>
    follow() || !previous?.length ? latest() : previous,
  )
  const turns = computed(() => groupTurns(visible()))
  const lines = computed(() => flattenEvents(visible()))
  const unseen = computed(() => latest().filter((e) => e.seq > (visible().at(-1)?.seq ?? -1)).length)
  const expanded = signal<string[]>([])
  const folds: Folds = {
    open: (id) => expanded().includes(id),
    toggle: (id) => {
      follow.set(false)
      expanded.update((ids) => (ids.includes(id) ? ids.filter((k) => k !== id) : [...ids, id]))
    },
  }
  let scroll: ScrollRef | ListRef
  const track = ({ offset, size, contentSize }: ScrollEvent) => {
    if (contentSize.height > size.height) follow.set(shouldFollow(offset.y, contentSize.height, size.height))
  }
  function switchMode(value: boolean) {
    if (value === raw()) return
    raw.set(value)
    follow.set(true)
  }
  effect(() => {
    raw()
    visible()
    if (follow()) scroll?.scrollToEnd({ animated: false })
  })
  return (
    <View style={{ flex: 1, gap: 10 }}>
      <View style={row}>
        <Text style={{ ...caption, flex: 1 }}>执行日志</Text>
        {!follow() && (
          <Button
            label={unseen() ? '回到最新 (' + unseen() + ')' : '回到最新'}
            id="log-latest"
            on={() => follow.set(true)}
          />
        )}
        <Button label="普通" active={!raw()} on={() => switchMode(false)} />
        <Button label="Raw" active={raw()} on={() => switchMode(true)} />
      </View>
      {!!props.failure && (
        <Scroll
          style={{ maxHeight: 90, backgroundColor: '#fff0ea', borderRadius: 6 }}
          contentStyle={{ padding: 10 }}
        >
          <Text role="alert" style={{ ...body, color: '#a63226' }}>
            {props.failure}
          </Text>
        </Scroll>
      )}
      {!visible().length ? (
        <Text style={caption}>
          {props.live ? '尚无输出——等待 agent 产生事件…' : '该执行已结束，无输出记录'}
        </Text>
      ) : raw() ? (
        <List
          testID="exec-raw"
          style={surface}
          contentStyle={{ padding: 14 }}
          each={lines()}
          ref={(node) => {
            scroll = node
          }}
          onScroll={track}
          estimatedItemSize={ROW_HEIGHT_PX}
          initialScrollAtEnd
        >
          {(line) => (
            <Text
              style={{
                ...code,
                color: rawColor(line()),
                lineHeight: ROW_HEIGHT_PX,
                minHeight: ROW_HEIGHT_PX,
              }}
            >
              {line().text}
            </Text>
          )}
        </List>
      ) : (
        <Scroll
          testID="exec-log"
          ref={(node) => {
            scroll = node
          }}
          style={surface}
          contentStyle={{ padding: 16, gap: 6 }}
          onScroll={track}
        >
          <View testID="exec-log-text" style={{ gap: 5 }}>
            {turns().map((turn, i) => (
              <Round
                turn={turn}
                id={'turn-' + visible()[0].seq + '-' + i}
                folds={folds}
                harness={props.harness}
              />
            ))}
            {props.live && <LogLine icon="active" color={green} small text="运行中…" />}
          </View>
        </Scroll>
      )}
      {idle() && <Text style={caption}>长时间无输出，Agent 可能仍在等待外部操作</Text>}
      {awaiting() > 0 && (
        <View style={row}>
          <Text style={{ ...caption, color: '#915408' }}>{awaiting() + ' 项完成待人工确认'}</Text>
          <Button label="查看批次" on={() => props.s.act(props.s.reviewRun)} />
        </View>
      )}
    </View>
  )
}
