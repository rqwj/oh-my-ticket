import { cleanup, Image, Scroll, signal, Text, View } from 'nsh'
import logo from './assets/oh-my-ticket.svg'
import { restoreTheme, theme } from './theme'
import { ThemePicker } from './ThemePicker'
import type { Call } from './bridge'
import { Agents, Launch, Runs } from './Activity'
import { Icon, type IconName } from './Icon'
import { Settings } from './Settings'
import { Tickets } from './Tickets'
import { GitHub } from './GitHub'
import { createStore, homeName, type Page, type Store } from './store'
import { Button, caption, Empty, Field, ink, muted, row, rule, title } from './ui'

const pages: { page: Page; icon: IconName; testID: string }[] = [
  { page: '工单', icon: 'tickets', testID: 'nav-0' },
  { page: '运行批次', icon: 'runs', testID: 'nav-1' },
  { page: 'Agents', icon: 'agents', testID: 'nav-2' },
  { page: 'GitHub', icon: 'branch', testID: 'nav-github' },
  { page: '设置', icon: 'settings', testID: 'nav-3' },
]

function Sidebar(props: { s: Store }) {
  const s = props.s
  return (
    <View
      style={{ width: 192, backgroundColor: '#192735', paddingHorizontal: 13, paddingVertical: 20, gap: 6 }}
    >
      <View style={{ ...row, paddingHorizontal: 3, gap: 6, marginBottom: 15 }}>
        <Image testID="app-logo" src={logo} style={{ width: 36, height: 36 }} />
        <Text style={{ fontSize: 16, fontWeight: 700, color: '#ffffff' }}>Oh My Ticket</Text>
      </View>
      {pages.map(({ page, icon, testID }) => (
        <View
          role="button"
          testID={testID}
          onPress={() => s.act(() => s.navigate(page))}
          style={{
            ...row,
            gap: 13,
            height: 40,
            paddingHorizontal: 13,
            borderRadius: 7,
            cursor: 'pointer',
            backgroundColor: s.page() === page ? theme().selected : '#192735',
          }}
          hoverStyle={{ backgroundColor: '#263c4d' }}
        >
          <Icon name={icon} size={20} color={s.page() === page ? theme().bright : '#a1b5c6'} />
          <Text style={{ color: s.page() === page ? '#ffffff' : '#c0cdd9', fontWeight: 600, fontSize: 14 }}>
            {page}
          </Text>
        </View>
      ))}
      <View style={{ height: 1, backgroundColor: '#354555', marginVertical: 15 }} />
      <View style={{ ...row, paddingHorizontal: 11 }}>
        <Text style={{ ...caption, color: '#9aacbe', flex: 1 }}>工作区</Text>
        <View
          role="button"
          accessibilityLabel="添加工作区"
          disabled={!!s.terminal()}
          onPress={() => s.adding.update((v) => !v)}
          style={{ cursor: 'pointer' }}
        >
          <Icon name="plus" size={20} color="#b6cad8" />
        </View>
      </View>
      <Scroll style={{ flex: 1 }} contentStyle={{ gap: 3 }}>
        {s.session()?.homes.map((h) => (
          <View
            role="button"
            tooltip={h.path}
            onPress={() => s.act(() => s.selectHome(h))}
            style={{ ...row, padding: 11, borderRadius: 7, cursor: 'pointer' }}
            hoverStyle={{ backgroundColor: '#253a4b' }}
          >
            <View
              style={{
                width: 7,
                height: 7,
                borderRadius: 4,
                backgroundColor: s.home()?.homeId === h.homeId ? theme().bright : '#62778b',
              }}
            />
            <Text
              style={{
                flex: 1,
                fontSize: 14,
                color: s.home()?.homeId === h.homeId ? '#ffffff' : '#b9c8d4',
                numberOfLines: 1,
              }}
            >
              {homeName(h)}
            </Text>
          </View>
        ))}
      </Scroll>
      <ThemePicker compact />
      <Text style={{ color: '#93a7b9', fontSize: 11, padding: 10 }}>
        {'NSH   /   ' + (s.session()?.version || '连接中')}
      </Text>
    </View>
  )
}

function AddHome(props: { s: Store }) {
  const s = props.s
  const path = signal('')
  const declare = () => {
    const dir = path().trim().replace(/\/+$/, '')
    if (!dir.startsWith('/')) return s.error.set('请输入工作区的绝对路径')
    void s.act(() => s.connect(dir.endsWith('/.omt') ? dir : dir + '/.omt'))
  }
  return (
    <Scroll style={{ flex: 1 }} contentStyle={{ padding: 28, gap: 16 }}>
      <Text style={title}>添加工作区</Text>
      <Text style={caption}>输入已初始化的项目目录或其 .omt 目录的绝对路径。</Text>
      <Field id="workspace-path" value={path} hint="/path/to/project" submit={declare} />
      <View style={row}>
        <Button label="打开" primary on={declare} />
        <Button label="取消" on={() => s.adding.set(false)} />
      </View>
      {s.known().map((h) => (
        <View style={row}>
          <Button label={homeName(h)} on={() => s.act(() => s.connect(h.path))} />
          <Text style={caption}>{h.path}</Text>
        </View>
      ))}
    </Scroll>
  )
}

export function Desktop(p: { call: Call }) {
  const s = createStore(p.call)
  void restoreTheme()
  let timer: ReturnType<typeof setTimeout>
  let closed = false
  const cycle = () => {
    if (!closed)
      timer = setTimeout(async () => {
        await s.poll()
        cycle()
      }, 4500)
  }
  void s.act(() => s.connect()).then(cycle)
  cleanup(() => {
    closed = true
    clearTimeout(timer)
  })
  return (
    <View style={{ flex: 1, flexDirection: 'row', backgroundColor: '#ffffff' }}>
      <Sidebar s={s} />
      <View style={{ flex: 1 }}>
        <View
          style={{
            ...row,
            height: 70,
            paddingHorizontal: 22,
            gap: 12,
            borderBottomWidth: 1,
            borderColor: rule,
          }}
        >
          <Text style={{ ...title, fontSize: 21 }}>{s.page()}</Text>
          <Text style={{ ...caption, fontSize: 14, color: muted, flex: 1, numberOfLines: 1 }}>
            {s.home() ? ' /   ' + homeName(s.home()!) : ''}
          </Text>
          {s.session()?.sample && (
            <Text style={{ ...caption, color: theme().accent }}>临时演示 · Pi 为模拟工具</Text>
          )}
          {s.busy() && <Text style={{ ...caption, color: theme().accent }}>处理中…</Text>}
          {s.page() !== 'GitHub' && <Button
            label="刷新"
            disabled={s.busy() || !!s.editor() || !!s.terminal()}
            on={() => s.act(s.home() ? s.refresh : () => s.connect())}
          />}
          {s.page() === '工单' && (
            <Button
              label="＋ 新建"
              primary
              disabled={!s.home() || !!s.editor()}
              on={() => {
                s.adding.set(false)
                s.launch.set(undefined)
                s.editor.set({ type: 'epic' })
              }}
            />
          )}
          {s.page() === 'Agents' &&
            !s.terminal() &&
            s.execs().some((e) => ['running', 'starting'].includes(e.status)) && (
              <Button
                label="停止全部"
                danger
                disabled={s.busy()}
                on={() => s.confirmInHome('停止此工作区所有执行和终端会话？', s.stopAll)}
              />
            )}
          {s.page() === 'Agents' && (
            <Button
              label="＋ 打开终端"
              primary
              disabled={s.home()?.kind !== 'workspace' || !!s.terminal()}
              on={() =>
                s.act(async () => {
                  await s.loadHarnesses()
                  s.launch.set('master')
                })
              }
            />
          )}
        </View>
        {!!(s.error() || s.note()) && (
          <View style={{ ...row, padding: 12, backgroundColor: s.error() ? '#fff0e9' : theme().tint }}>
            <Text
              role="alert"
              style={{
                fontSize: 13,
                color: s.error() ? '#9c3721' : theme().accent,
                flex: 1,
                userSelect: 'text',
              }}
            >
              {s.error() || s.note()}
            </Text>
            {!!s.error() && <Button label="重新连接" on={() => s.act(() => s.connect())} />}
            <Button
              label="关闭"
              on={() => {
                s.error.set('')
                s.note.set('')
              }}
            />
          </View>
        )}
        {s.confirm() && (
          <View style={{ ...row, padding: 12, backgroundColor: '#fff6e1' }}>
            <Text style={{ flex: 1, color: ink, fontSize: 14 }}>{s.confirm()?.label}</Text>
            <Button label="确定" primary on={() => s.act(s.confirm()!.action)} />
            <Button label="取消" on={() => s.confirm.set(undefined)} />
          </View>
        )}
        {!s.home() ? (
          <Empty label={s.busy() ? '正在连接…' : '尚未连接'} hint="使用 pnpm nsh:dev 启动桌面服务" />
        ) : s.adding() ? (
          <AddHome s={s} />
        ) : s.launch() ? (
          <Launch s={s} />
        ) : s.page() === '工单' ? (
          <Tickets s={s} />
        ) : s.page() === '运行批次' ? (
          <Runs s={s} />
        ) : s.page() === 'Agents' ? (
          <Agents s={s} />
        ) : s.page() === 'GitHub' ? (
          <GitHub s={s} call={p.call} />
        ) : s.settings() ? (
          <Settings s={s} />
        ) : (
          <Empty label="正在读取设置…" />
        )}
      </View>
    </View>
  )
}
