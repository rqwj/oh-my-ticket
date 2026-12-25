import { Scroll, signal, Text, View } from 'nsh'
import { ThemePicker } from './ThemePicker'
import type { Store } from './store'
import { Button, caption, Field, ink, mono, row, rule, title, wrap } from './ui'

export function Settings(props: { s: Store }) {
  const s = props.s
  const state = s.settings()!
  const worker = signal(String(state.desktopMaxDurationSec ?? ''))
  const master = signal(String(state.interactiveMaxDurationSec ?? ''))
  const dispatch = signal(state.terminalMasterDispatch)
  function seconds(value: string) {
    if (!value.trim()) return null
    if (!/^\d+$/.test(value.trim())) throw new Error('时长应为整数秒')
    return Number(value)
  }
  return (
    <Scroll style={{ flex: 1 }} contentStyle={{ padding: 26, gap: 17 }}>
      <Text style={title}>桌面设置</Text>
      <ThemePicker />
      <View style={{ height: 1, backgroundColor: rule }} />
      <Text style={mono}>
        {'OMT ' +
          s.session()?.version +
          '   /   daemon ' +
          s.session()?.daemon.generation +
          '   /   ' +
          s.session()?.daemon.endpoint}
      </Text>
      <Text style={caption}>与 Tauri 共用运行目录时，以下更改会影响两端的新会话。时长留空表示不限时。</Text>
      <View style={wrap}>
        <View style={{ width: 210, gap: 6 }}>
          <Text style={caption}>工单执行上限（秒）</Text>
          <Field id="worker-seconds" hint="不限时" value={worker} />
        </View>
        <View style={{ width: 210, gap: 6 }}>
          <Text style={caption}>交互终端上限（秒）</Text>
          <Field id="master-seconds" hint="不限时" value={master} />
        </View>
      </View>
      <Text style={caption}>终端主 Agent 派发开关全局生效，派发目标限于 Tauri 桌面端工作区列表中的项目。</Text>
      {!s.masterDispatchReady() && (
        <Text style={caption}>
          {s.home()?.kind === 'workspace'
            ? '无法确认当前工作区在列表中。请在 Tauri 桌面端将它加入工作区列表，再刷新设置。'
            : '请先切换到 Tauri 桌面端工作区列表中的项目，再启用派发。'}
        </Text>
      )}
      <View style={row}>
        <Button
          id="master-dispatch"
          label={dispatch() ? '☑ 允许终端主 Agent 派发任务' : '☐ 允许终端主 Agent 派发任务'}
          active={dispatch()}
          disabled={s.busy() || (!dispatch() && !s.masterDispatchReady())}
          on={() => dispatch.update((v) => !v)}
        />
        <Button
          label="保存设置"
          primary
          on={() =>
            s.act(() =>
              s.configure({
                desktopMaxDurationSec: seconds(worker()),
                interactiveMaxDurationSec: seconds(master()),
                ...(dispatch() !== s.settings()?.terminalMasterDispatch
                  ? { terminalMasterDispatch: dispatch() }
                  : {}),
              }),
            )
          }
        />
      </View>
      <View style={{ height: 1, backgroundColor: rule }} />
      <Text style={title}>执行工具</Text>
      {s.harnesses().map((h) => (
        <View style={row}>
          <Text style={{ width: 165, fontSize: 14, fontWeight: 600, color: ink }}>{h.label}</Text>
          <Text style={{ ...caption, flex: 1, numberOfLines: 1 }}>
            {h.installed ? h.detectedVersion || '已安装' : '未检测到'}
          </Text>
          <Button
            label={h.enabled ? '已启用' : '启用'}
            active={h.enabled}
            disabled={s.busy() || s.session()?.sample || (!h.installed && !h.enabled)}
            on={() =>
              s.confirmInHome((h.enabled ? '停用 ' : '启用 ') + h.label + '？', () =>
                s.enable(h.id, !h.enabled),
              )
            }
          />
        </View>
      ))}
      {s.policy() && <PolicyForm s={s} />}
    </Scroll>
  )
}

function PolicyForm(props: { s: Store }) {
  const s = props.s
  const state = s.policy()!
  const cli = signal(state.allowFromCli)
  const mcp = signal(state.allowFromMcp)
  const allowed = signal(state.harnesses)
  const max = signal(String(state.maxConcurrent))
  const duration = signal(String(state.maxDurationSec))
  return (
    <View style={{ gap: 14 }}>
      <View style={{ height: 1, backgroundColor: rule }} />
      <Text style={title}>CLI 与 MCP 派发策略</Text>
      <Text style={caption}>开启后，外部调用方可在允许的工作区启动无人值守任务。仅授权可信调用方。</Text>
      <View style={wrap}>
        <Button label={cli() ? '☑ 允许 CLI' : '☐ 允许 CLI'} active={cli()} on={() => cli.update((v) => !v)} />
        <Button label={mcp() ? '☑ 允许 MCP' : '☐ 允许 MCP'} active={mcp()} on={() => mcp.update((v) => !v)} />
      </View>
      <Text style={caption}>允许的工具</Text>
      <View style={wrap}>
        {s.harnesses().map((h) => (
          <Button
            label={h.label}
            active={allowed().includes(h.id)}
            on={() =>
              allowed.update((ids) => (ids.includes(h.id) ? ids.filter((id) => id !== h.id) : [...ids, h.id]))
            }
          />
        ))}
      </View>
      <View style={wrap}>
        <View style={{ width: 210, gap: 6 }}>
          <Text style={caption}>最大并发数</Text>
          <Field id="concurrent" value={max} hint="并发数" />
        </View>
        <View style={{ width: 210, gap: 6 }}>
          <Text style={caption}>时长上限（秒）</Text>
          <Field id="duration" value={duration} hint="时长" />
        </View>
      </View>
      <View style={row}>
        <Button
          label="保存策略"
          primary
          disabled={s.busy()}
          on={() => {
            const policy = {
              ...state,
              allowFromCli: cli(),
              allowFromMcp: mcp(),
              harnesses: allowed(),
              maxConcurrent: Number(max()),
              maxDurationSec: Number(duration()),
            }
            s.confirmInHome('确认修改 CLI 与 MCP 共用的执行权限？', () => s.savePolicy(policy))
          }}
        />
      </View>
    </View>
  )
}
