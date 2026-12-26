import { cleanup, Scroll, signal, Text, View, type ScrollRef } from 'nsh'
import { Input } from 'nsh/base'
import {
  createGitHubDesk,
  sections,
  type GitHubButton,
  type GitHubField,
  type Section,
} from '../desktop-shared/github'
import { BridgeTransportError, type Call } from './bridge'
import type { Store } from './store'
import { Button, caption, Empty, ink, mono, muted, row, rule, title, wrap } from './ui'
import { theme } from './theme'

function DraftField(p: { field: GitHubField; onEdit: (key: string, value: string) => void }) {
  const f = p.field
  const value = signal(f.value)
  return (
    <View style={{ gap: 6 }}>
      <Text style={{ ...caption, color: ink, fontWeight: 600 }}>{f.label}</Text>
      <Input
        testID={'github-' + f.key}
        accessibilityLabel={f.label}
        placeholder={f.hint}
        value={value()}
        multiline={f.multi}
        autoCorrect={false}
        onChange={(e) => {
          value.set(e.value)
          p.onEdit(f.key, e.value)
        }}
        style={{
          height: f.multi ? 72 : 36,
          borderColor: '#d6dfe7',
          borderWidth: 1,
          borderRadius: 7,
          fontSize: 14,
          paddingHorizontal: 11,
          paddingVertical: 8,
          backgroundColor: '#fff',
          color: ink,
        }}
        focusStyle={{ borderColor: theme().accent }}
      />
    </View>
  )
}

export function GitHub(p: { s: Store; call: Call }) {
  const s = p.s
  const home = s.home()!
  if (s.session()?.sample)
    return <Empty label="演示模式不接入 GitHub" hint="在独立工作区使用本机 gh 登录读取 Issue。" />
  const disconnected = signal(false)
  const desk = createGitHubDesk({
    home,
    selectedId: s.detail()?.node.nodeId,
    openAt: s.githubEntry(),
    call: async (params) => {
      // Cleanup may need the original home after the user has switched away.
      if (params.homeId !== home.homeId || (params.action !== 'discard' && s.home()?.homeId !== home.homeId))
        throw new Error('工作区已切换，请重新预览')
      try {
        return await p.call('github/operator', params)
      } catch (error) {
        if (error instanceof BridgeTransportError) disconnected.set(true)
        throw error
      }
    },
    // Returning to the ticket list reloads the selected workspace.
    onChanged: () => {},
    openTicket: (id) => void s.act(() => s.openNode(id)),
  })
  const page = signal(desk.read())
  function reconnect() {
    const { tab } = page()
    void s.act(async () => {
      await s.connect()
      // Reopen local records only in the original home. Never replay the failed operation.
      if (s.home()?.homeId === home.homeId)
        await s.navigate('GitHub', tab === 'history' || tab === 'links' ? tab : undefined)
    })
  }
  let scroll: ScrollRef | undefined
  let previous = desk.read()
  cleanup(
    desk.connect((next) => {
      const reset = previous.formKey !== next.formKey || (next.error && next.error !== previous.error)
      previous = next
      page.set(next)
      if (reset) scroll?.scrollTo({ y: 0, animated: false })
    }),
  )
  function Actions(props: { actions: GitHubButton[] }) {
    return (
      <View style={wrap}>
        {props.actions.map((item) => (
          <Button
            label={item.label}
            primary={item.tone === 'primary'}
            danger={item.tone === 'danger'}
            disabled={page().busy}
            on={() => void item.run()}
          />
        ))}
      </View>
    )
  }

  return (
    <View style={{ flex: 1 }}>
      <View
        style={{
          ...row,
          paddingHorizontal: 22,
          paddingVertical: 14,
          borderBottomWidth: 1,
          borderColor: rule,
        }}
      >
        {(Object.keys(sections) as Section[]).map((key) => (
          <Button label={sections[key]} active={page().tab === key} on={() => desk.select(key)} />
        ))}
        <View style={{ flex: 1 }} />
        <Button label="刷新本地记录" disabled={page().busy} on={() => void desk.reload()} />
      </View>
      <Scroll
        ref={(node) => {
          scroll = node
        }}
        style={{ flex: 1 }}
        contentStyle={{ paddingHorizontal: 24, paddingVertical: 22, gap: 14 }}
      >
        <View style={{ gap: 7 }}>
          <Text style={{ ...title, fontSize: 20 }}>{page().title}</Text>
          <Text style={{ ...caption, fontSize: 13, color: muted }}>{page().hint}</Text>
        </View>
        {!!page().error && (
          <Text role="alert" style={{ ...caption, color: '#9c3721', userSelect: 'text' }}>
            {page().error}
          </Text>
        )}
        {disconnected() && !s.error() && (
          <View style={row}>
            <Button label="重新连接" disabled={s.busy() || page().busy} on={reconnect} />
          </View>
        )}
        {!!page().message && <Text style={{ ...caption, color: theme().accent }}>{page().message}</Text>}
        {page().fields?.map((field) => (
          <DraftField field={field} onEdit={desk.set} />
        ))}
        {!!page().fields && <Actions actions={page().actions} />}
        {page().busy && <Text style={caption}>正在处理…</Text>}
        {page().rows.map((item) => (
          <View
            style={{
              padding: 15,
              gap: 9,
              borderWidth: 1,
              borderRadius: 9,
              borderColor: item.tone === 'warning' ? '#e8c17a' : item.tone === 'ok' ? theme().accent : rule,
              backgroundColor: item.tone === 'warning' ? '#fff8e9' : '#f7f9fb',
            }}
          >
            <Text style={{ color: ink, fontWeight: 600, fontSize: 15, userSelect: 'text' }}>
              {item.title}
            </Text>
            {!!item.info && <Text style={{ ...caption, fontSize: 13, userSelect: 'text' }}>{item.info}</Text>}
            {!!item.text && (
              <Text style={{ ...mono, fontSize: 13, color: ink, userSelect: 'text' }}>{item.text}</Text>
            )}
            {!!item.actions?.length && <Actions actions={item.actions!} />}
          </View>
        ))}
        {!page().fields && <Actions actions={page().actions} />}
      </Scroll>
    </View>
  )
}
