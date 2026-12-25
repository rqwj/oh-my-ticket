import { Select, Terminal as Console, type SelectItem, type TerminalRef } from 'nsh/base'
import { cleanup, computed, Scroll, signal, Text, untracked, View, windowSize } from 'nsh'
import { theme } from './theme'
import { WorkerLog } from './WorkerLog'
import type { HarnessModel, Store } from './store'
import { Button, caption, Empty, ink, mono, muted, panel, row, rule, sub, title, wrap } from './ui'

function statusColor(status: string) {
  if (status === 'failed') return '#af3636'
  if (status === 'running' || status === 'starting') return '#2868bd'
  if (status === 'exited' || status === 'completed') return '#08755f'
  return muted
}

function Item(p: { label: string; info: string; status: string; active: boolean; on: () => void }) {
  return (
    <View
      role="button"
      onPress={p.on}
      style={{
        padding: 14,
        borderRadius: 8,
        gap: 7,
        cursor: 'pointer',
        backgroundColor: p.active ? theme().tint : '#f7f9fb',
      }}
      hoverStyle={{ backgroundColor: '#eaf0f5' }}
    >
      <Text style={{ fontSize: 15, fontWeight: 600, color: ink, numberOfLines: 1 }}>{p.label}</Text>
      <View style={row}>
        <Text style={{ ...mono, flex: 1, numberOfLines: 1 }}>{p.info}</Text>
        <Text style={{ ...caption, color: statusColor(p.status) }}>{p.status}</Text>
      </View>
    </View>
  )
}

const controls = { start: '启动', pause: '暂停', resume: '继续', cancel: '取消批次' }
export function Runs(props: { s: Store }) {
  const s = props.s
  const current = () => s.run()!.run
  return (
    <View style={{ flex: 1 }}>
      {!s.runs().length ? (
        <Empty label="还没有运行批次" hint="从工单详情创建批次，集中查看进度和待确认的任务" />
      ) : (
        <View style={{ flex: 1, flexDirection: 'row' }}>
          <Scroll style={{ ...sub, width: 300 }} contentStyle={{ padding: 12, gap: 4 }}>
            {s.runs().map((r) => (
              <Item
                label={r.title || r.runId}
                info={r.runId + ' · ' + r.progress.done + '/' + r.progress.total}
                status={r.status}
                active={s.run()?.run.runId === r.runId}
                on={() => s.act(() => s.openRun(r.runId))}
              />
            ))}
          </Scroll>
          {s.run() && (
            <Scroll style={{ flex: 1 }} contentStyle={{ padding: 26, gap: 16 }}>
              <Text style={mono}>{current().runId + '  /  ' + current().status}</Text>
              <Text style={title}>{current().title || current().runId}</Text>
              <View style={wrap}>
                {s.run()?.executionRestricted && (
                  <Button label="查看 GitHub 派工记录" on={() => s.act(() => s.navigate('GitHub', 'history'))} />
                )}
                {(s.run()?.allowedControls ?? []).map((key) => (
                  <Button
                    label={controls[key]}
                    danger={key === 'cancel'}
                    disabled={s.busy()}
                    on={() =>
                      s.confirmTarget(
                        () => (s.run()?.allowedControls?.includes(key) ? current().runId : undefined),
                        (id) => controls[key] + ' · ' + id + '？',
                        (id) => s.control(id, key),
                      )
                    }
                  />
                ))}
              </View>
              <Text style={caption}>
                {'完成 ' +
                  current().progress.done +
                  ' / ' +
                  current().progress.total +
                  '    ·    失败 ' +
                  current().progress.failed +
                  '    ·    阻塞 ' +
                  current().progress.blocked}
              </Text>
              {s.run()!.items.map((item) => (
                <View style={{ gap: 8, borderTopWidth: 1, borderColor: rule, paddingVertical: 13 }}>
                  <View style={wrap}>
                    <Button label={item.nodeId} on={() => s.act(() => s.openNode(item.nodeId))} />
                    <Text style={{ fontSize: 14, color: ink }}>
                      {item.state + '    ·    尝试 ' + item.attempts + ' 次'}
                    </Text>
                    {item.canReview && (
                      <View style={row}>
                        <Button
                          label="确认完成"
                          primary
                          on={() => s.act(() => s.control(item.runId, 'approve', item.nodeId))}
                        />
                        <Button
                          label="打回"
                          on={() => s.act(() => s.control(item.runId, 'reject', item.nodeId))}
                        />
                      </View>
                    )}
                    {item.canRetry && (
                      <Button
                        label="重试"
                        on={() => s.act(() => s.control(item.runId, 'retry', item.nodeId))}
                      />
                    )}
                  </View>
                  {!!item.lastError && (
                    <Text style={{ fontSize: 13, color: '#b73535' }}>{item.lastError}</Text>
                  )}
                </View>
              ))}
            </Scroll>
          )}
        </View>
      )}
    </View>
  )
}

const defaultModel = '默认（不指定）'

// NSH shows a header for adjacent entries in the same group.
function modelItems(models: HarnessModel[]): SelectItem[] {
  const groups = new Map<string, SelectItem[]>()
  const ungrouped: SelectItem[] = []
  const seen = new Set<string>()
  for (const { id, group } of models) {
    if (!id || seen.has(id)) continue
    seen.add(id)
    if (group && !groups.has(group)) groups.set(group, [])
    const items = group ? groups.get(group)! : ungrouped
    items.push({ title: id, value: id, group })
  }
  return [{ title: defaultModel, value: '' }, ...Array.from(groups.values()).flat(), ...ungrouped]
}

export function Launch(props: { s: Store }) {
  const s = props.s
  const interactive = s.launch() === 'master'
  const model = signal('')
  const unattended = signal(false)
  const harness = signal('')
  const selected = computed(() => s.harnesses().find((h) => h.id === harness()))
  const automatic = () => selected()?.unattendedFlag.length === 0
  const items = signal<SelectItem[]>([])
  // Leave enough room for the trigger and popup margin on small windows.
  const popupHeight = () => Math.min(386, Math.floor(windowSize().height / 2) - 34)
  const loading = signal(false)
  const preferences = s.dispatchPreferences()
  let request = 0
  cleanup(() => {
    request++
  })
  async function choose(id: string) {
    if (harness() === id) return
    const token = ++request
    unattended.set(false)
    harness.set(id)
    if (interactive) return
    model.set('')
    items.set([])
    loading.set(true)
    const models = await s.listModels(id).catch(() => [])
    if (token !== request) return
    const remembered = preferences.models?.[id]
    if (remembered && models.some((m) => m.id === remembered)) model.set(remembered)
    if (models.length) items.set(modelItems(models))
    loading.set(false)
  }
  if (!interactive) {
    const available = s.harnesses().filter((h) => h.enabled && h.installed && !h.workerUnsupported)
    const initial = available.find((h) => h.id === preferences.defaultHarness) ?? available[0]
    if (initial) void choose(initial.id)
  }
  return (
    <Scroll style={{ flex: 1 }} contentStyle={{ padding: 30, gap: 15 }}>
      <Text style={title}>{interactive ? '打开交互终端' : '派发工单'}</Text>
      <Text style={caption}>{interactive ? s.home()?.path : s.detail()?.node.title}</Text>
      <View style={wrap}>
        {s.harnesses().map((h) => (
          <Button
            label={h.label}
            active={harness() === h.id}
            on={() => void choose(h.id)}
            disabled={
              !h.enabled || !h.installed || !!(interactive ? h.masterUnsupported : h.workerUnsupported)
            }
          />
        ))}
      </View>
      <Text style={caption}>仅可选择已启用、已安装且支持当前模式的工具。可在设置中管理。</Text>
      {!interactive && (
        <View style={{ gap: 12 }}>
          {loading() ? (
            <Text style={caption}>正在读取模型列表…</Text>
          ) : items().length > 0 ? (
            <View style={{ gap: 7, maxWidth: 560 }}>
              <Text style={caption}>执行模型</Text>
              <Select
                testID="model"
                accessibilityLabel="执行模型"
                items={items()}
                value={model()}
                onChange={(e) => {
                  const next = e.value ?? ''
                  if (next !== model()) unattended.set(false)
                  model.set(next)
                }}
                searchable
                searchTestID="model-search"
                searchAccessibilityLabel="搜索模型"
                searchPlaceholder="搜索模型或提供商"
                searchStyle={{
                  height: 40,
                  paddingHorizontal: 12,
                  color: ink,
                  fontSize: 14,
                  placeholderColor: muted,
                  borderBottomWidth: 1,
                  borderColor: rule,
                }}
                offset={5}
                popupClass="shadow-lg"
                popupStyle={{
                  backgroundColor: '#ffffff',
                  borderColor: rule,
                  borderWidth: 1,
                  borderRadius: 9,
                  overflow: 'hidden',
                  maxHeight: popupHeight(),
                }}
                listStyle={{ padding: 5, maxHeight: popupHeight() - 44 }}
                itemClass={`selected:bg-[${theme().tint}] focus:bg-[${theme().tint}] hover:bg-[#eaf0f5]`}
                itemStyle={{
                  paddingHorizontal: 10,
                  paddingVertical: 8,
                  fontSize: 14,
                  color: ink,
                  borderRadius: 6,
                  cursor: 'pointer',
                }}
                renderGroup={({ title }) => (
                  <Text
                    style={{
                      ...caption,
                      color: theme().accent,
                      fontWeight: 600,
                      paddingHorizontal: 10,
                      paddingVertical: 8,
                    }}
                  >
                    {title}
                  </Text>
                )}
                empty={<Text style={{ ...caption, padding: 12 }}>没有匹配的模型</Text>}
                cover={false}
                trigger={
                  <View
                    style={{
                      ...row,
                      height: 38,
                      paddingHorizontal: 12,
                      borderRadius: 7,
                      borderWidth: 1,
                      borderColor: rule,
                      cursor: 'pointer',
                    }}
                  >
                    <Text style={{ color: ink, fontSize: 14, flex: 1, numberOfLines: 1 }}>
                      {model() || defaultModel}
                    </Text>
                    <Text style={caption}>▾</Text>
                  </View>
                }
              />
            </View>
          ) : harness() ? (
            <Text style={caption}>没有可选模型，将使用工具的默认模型。</Text>
          ) : null}
          {selected() && (
            <View style={wrap}>
              <Button
                id="worker-permission"
                label={(unattended() ? '☑ ' : '☐ ') + (automatic() ? '我已知悉' : '允许无人值守')}
                active={unattended()}
                disabled={loading() || s.busy()}
                on={() => unattended.update((v) => !v)}
              />
              <Text style={caption}>
                {automatic()
                  ? selected()!.label + ' 将自动执行文件和命令操作，无法逐项确认。仅用于可信工作区。'
                  : '启用后工具可自动执行文件和命令操作。仅用于可信工作区。'}
              </Text>
            </View>
          )}
        </View>
      )}
      <View style={row}>
        <Button
          primary
          label="确认启动"
          disabled={!harness() || loading() || s.busy() || (!interactive && automatic() && !unattended())}
          on={() => s.act(() => s.start(harness(), model(), unattended()))}
        />
        <Button label="取消" on={() => s.launch.set(undefined)} />
      </View>
    </Scroll>
  )
}

function Terminal(props: { s: Store }) {
  const s = props.s
  let ref: TerminalRef
  let timer: ReturnType<typeof setTimeout>
  let disposed = false
  const ready = signal(false)
  const notice = signal('')
  const size = signal('')
  async function pump() {
    try {
      const chunk = await s.readTerminal()
      if (disposed) return
      if (chunk.reset) ref.reset()
      if (chunk.data) ref.write(chunk.data)
      notice.set(chunk.notice)
      if (chunk.ready && !ready()) ref.focus()
      ready.set(chunk.ready)
      if (chunk.alive) timer = setTimeout(pump, chunk.data ? 16 : 65)
      else {
        ready.set(false)
        notice.set(chunk.notice || '连接已断开，请分离后重新连接。')
      }
    } catch (e) {
      if (!disposed) {
        ready.set(false)
        notice.set(String(e))
      }
    }
  }
  cleanup(() => {
    disposed = true
    clearTimeout(timer)
  })
  return (
    <View style={{ flex: 1, gap: 10 }}>
      <View style={{ flex: 1, padding: 10, borderRadius: 9, backgroundColor: '#162230' }}>
        <Console
          testID="console"
          ref={(node) => {
            ref = node
            timer = setTimeout(pump, 0)
          }}
          style={{ flex: 1 }}
          palette={{ background: '#162230', foreground: '#e4f2ef' }}
          onData={(e) => {
            if (ready()) void s.input(e.data)
          }}
          onResize={(e) => {
            if (e.cols && e.rows) {
              size.set(e.cols + ' × ' + e.rows)
              void s.resize({ cols: e.cols, rows: e.rows })
            }
          }}
        />
      </View>
      <View style={row}>
        <Text style={{ ...caption, flex: 1 }}>{notice() || size() + '   ·   分离后会话继续在后台运行'}</Text>
        <Button
          label="分离"
          on={() =>
            s.act(async () => {
              await s.detach()
              await s.refresh()
            })
          }
        />
      </View>
    </View>
  )
}

function AgentDetail(props: { s: Store }) {
  const s = props.s
  const initial = untracked(s.selected)!
  const e = () => s.selected() ?? initial
  const live = () => ['running', 'starting'].includes(e().status)
  return (
    <View style={{ ...panel, gap: 10, padding: 20 }}>
      <View style={{ ...row, minHeight: 32 }}>
        <Text style={{ ...title, fontSize: 20, flexShrink: 1, numberOfLines: 1 }}>{e().name}</Text>
        <Text style={{ ...caption, color: statusColor(e().status) }}>{e().status}</Text>
        <View style={{ flex: 1 }} />
        <Text style={caption}>{new Date(Number(e().startedAt)).toLocaleString()}</Text>
        {live() && (
          <Button
            danger
            label="停止执行"
            disabled={s.busy()}
            on={() => s.confirmTarget(() => s.selected()?.execId, () => '停止当前执行？', s.stop)}
          />
        )}
        {e().mode === 'interactive' &&
          !s.terminal() &&
          (live() ? (
            <Button
              label="连接终端"
              disabled={s.busy()}
              on={() =>
                s.confirmTarget(
                  () => s.selected()?.execId,
                  () => '将断开此会话在其他窗口的连接，继续？',
                  s.attach,
                )
              }
            />
          ) : (
            <Button
              label="恢复会话"
              disabled={s.busy() || !e().canResume}
              on={() => s.act(() => s.start(e().harness, '', false, e().execId))}
            />
          ))}
      </View>
      <View style={{ ...wrap, gap: 12 }}>
        <Text style={mono}>{[e().harness, e().model, e().role].filter(Boolean).join('  /  ')}</Text>
        <Text style={mono}>
          {[e().nodeId, e().runId, e().tokens != null && e().tokens!.toLocaleString() + ' tok']
            .filter(Boolean)
            .join('  ·  ')}
        </Text>
      </View>
      {s.terminal() ? (
        <Terminal s={s} />
      ) : initial.mode === 'interactive' ? (
        <Text style={caption}>
          {!live() && !e().canResume ? '当前没有可恢复的会话引用。' : '连接后查看交互终端。'}
        </Text>
      ) : (
        <WorkerLog
          s={s}
          execId={initial.execId}
          harness={initial.harness}
          live={live()}
          failure={e().failureDetail}
        />
      )}
    </View>
  )
}

export function Agents(props: { s: Store }) {
  const s = props.s
  // A poll replaces the execution objects, even when selection hasn't changed.
  const selectedId = computed(() => s.selected()?.execId)
  return (
    <View style={{ flex: 1, flexDirection: 'row' }}>
      {!s.terminal() && (
        <Scroll style={{ ...sub, width: 270 }} contentStyle={{ padding: 12, gap: 3 }}>
          {s.execs().map((x) => (
            <Item
              label={x.name}
              status={x.status}
              active={x.execId === s.selected()?.execId}
              info={x.harness + '  ·  ' + (x.nodeId || x.role)}
              on={() => s.act(() => s.pick(x.execId))}
            />
          ))}
        </Scroll>
      )}

      {selectedId() ? (
        <AgentDetail s={s} />
      ) : (
        <Empty label="还没有 Agent 会话" hint="在工单中选择「执行」，或从工作区打开终端" />
      )}
    </View>
  )
}
