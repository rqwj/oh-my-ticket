import { computed, Scroll, signal, Text, untracked, View } from 'nsh'
import { TextView } from 'nsh/base'
import { theme } from './theme'
import { statusKeys, statuses, type Store } from './store'
import { Button, caption, Empty, Field, ink, mono, muted, panel, row, rule, sub, title, wrap } from './ui'

const colors = {
  open: '#8190a3',
  in_progress: '#3879cf',
  done: '#169576',
  blocked: '#d5554e',
  skipped: '#c38b2b',
}
const badge = { epic: 'E', story: 'S', substory: 'SS', ticket: 'T', subticket: 'ST' }
const badges = {
  epic: '#7653bc',
  story: '#3974b5',
  substory: '#468aaa',
  subticket: '#648659',
}
function Edit(props: { s: Store }) {
  const s = props.s
  const form = s.editor()!
  const name = signal(form.edit?.node.title ?? '')
  const body = signal(String(form.edit?.displayBody ?? form.edit?.body ?? ''))
  const type = signal(form.type)
  return (
    <Scroll style={{ flex: 1 }} contentStyle={panel}>
      <Text style={title}>{form.edit ? '编辑工单' : '新建工单'}</Text>
      <Text style={mono}>
        {form.edit?.node.nodeId ?? (form.parentId ? '父节点  /  ' + form.parentId : '根节点')}
      </Text>
      {!form.edit && (
        <View style={row}>
          {(form.choices ?? [form.type]).map((t) => (
            <Button label={t} active={type() === t} on={() => type.set(t)} />
          ))}
        </View>
      )}
      <Field id="title" hint="标题" value={name} />
      <Field id="body" hint="正文 · Markdown" multi value={body} />
      <View style={row}>
        <Button
          label={form.edit ? '保存' : '创建'}
          primary
          disabled={!name().trim() || s.busy()}
          on={() => s.act(() => s.save(name(), body(), type()))}
        />
        <Button label="取消" on={() => s.editor.set(undefined)} />
      </View>
    </Scroll>
  )
}

function Detail(props: { s: Store }) {
  const s = props.s
  // Detail bindings can run once as the selection clears, before unmount.
  const initial = untracked(s.detail)!
  const d = () => s.detail() ?? initial
  const n = () => d().node
  return (
    <View style={{ flex: 1 }}>
      <View
        style={{
          ...wrap,
          justifyContent: 'space-between',
          paddingHorizontal: 22,
          paddingVertical: 14,
          borderBottomWidth: 1,
          borderColor: rule,
        }}
      >
        <View style={row}>
          <Text style={{ ...mono, color: theme().accent, fontWeight: 600 }}>{n().nodeId}</Text>
          <Text style={caption}>{n().type + '  ·  v' + n().revision}</Text>
        </View>
        {n().archived ? (
          <Button label="恢复归档" on={() => s.act(() => s.update({ archived: false }))} />
        ) : (
          <View style={wrap}>
            {d().executionRestricted ? (
              <Button primary label="GitHub 派工" on={() => s.act(() => s.navigate('GitHub', 'links'))} />
            ) : (
              <Button primary label="执行" on={() => s.act(s.openWorker)} />
            )}
            <Button label="编辑" on={() => s.editor.set({ type: n().type, edit: d() })} />
            {!!d().allowedChildTypes.length && (
              <Button
                label="＋ 子节点"
                disabled={s.busy()}
                on={() => {
                  const choices = d().allowedChildTypes
                  s.editor.set({ type: choices[0], choices, parentId: n().nodeId })
                }}
              />
            )}
            {d().canCreateRun && <Button label="创建批次" on={() => s.act(s.createRun)} />}
            <Button
              label="归档"
              danger
              disabled={s.busy()}
              on={() =>
                s.confirmTarget(
                  () => s.detail()?.node.nodeId,
                  (id) => '归档 ' + id + ' 后将无法编辑，确定继续？',
                  s.archive,
                )
              }
            />
          </View>
        )}
      </View>
      <Scroll style={{ flex: 1 }} contentStyle={{ padding: 22, gap: 17 }}>
        <Text style={{ ...title, fontSize: 26, userSelect: 'text' }}>{n().title}</Text>
        {d().parent && (
          <View onPress={() => s.act(() => s.openNode(d().parent!.nodeId))} style={{ cursor: 'pointer' }}>
            <Text style={{ fontSize: 13, color: theme().accent }}>
              {'↑  ' + d().parent!.nodeId + '   ' + d().parent!.title}
            </Text>
          </View>
        )}
        <View style={{ ...wrap, gap: 6 }}>
          {statusKeys.map((key) => (
            <Button
              label={statuses[key]}
              id={'change-' + key}
              active={key === n().status}
              disabled={n().archived || key === n().status}
              on={() => s.act(() => s.update({ status: key }))}
            />
          ))}
        </View>
        <View style={wrap}>
          <Text style={caption}>优先级</Text>
          {[0, 1, 2, 3].map((priority) => (
            <Button
              label={'P' + priority}
              active={priority === n().priority}
              disabled={n().archived || priority === n().priority}
              on={() => s.act(() => s.update({ priority }))}
            />
          ))}
        </View>
        <View style={{ height: 1, backgroundColor: rule }} />
        <Text style={caption}>描述</Text>
        <TextView
          markdown={String(d().displayBody ?? d().body) || '暂无描述'}
          selectable
          class="text-[#192635]"
          styles={{ link: { color: theme().accent } }}
        />
        {!!d().children.length && <Text style={caption}>{'子节点  ·  ' + d().children.length}</Text>}
        {d().children.map((child) => (
          <View
            role="button"
            onPress={() => s.act(() => s.openNode(child.nodeId))}
            style={{ ...row, cursor: 'pointer' }}
          >
            <Text style={{ ...mono, color: colors[child.status] }}>{child.nodeId}</Text>
            <Text style={{ flex: 1, fontSize: 14, color: ink }}>{child.title}</Text>
          </View>
        ))}
        <Text style={{ ...caption, userSelect: 'text' }}>
          {'更新于 ' + n().updatedAt.slice(0, 16).replace('T', ' ') + ' UTC\n' + n().path}
        </Text>
      </Scroll>
    </View>
  )
}

export function Tickets(props: { s: Store }) {
  const s = props.s
  // Recreate the scroll view only when the selection changes, not on every poll.
  const selectedId = computed(() => s.detail()?.node.nodeId)
  return (
    <View style={{ flex: 1, flexDirection: 'row' }}>
      <View style={{ ...sub, width: '43%', minWidth: 350 }}>
        <View style={{ padding: 17, gap: 12 }}>
          <Field id="search" value={s.query} hint="搜索标题或编号" />
          <View style={{ ...wrap, gap: 5 }}>
            {(['', ...statusKeys] as const).map((key) => (
              <View
                testID={'filter-' + key}
                role="button"
                style={{
                  paddingVertical: 5,
                  paddingHorizontal: 8,
                  borderRadius: 5,
                  backgroundColor: s.filter() === key ? theme().tint : '#f7f9fb',
                  cursor: 'pointer',
                }}
                onPress={() => s.filter.set(key)}
              >
                <Text style={{ ...caption, color: s.filter() === key ? theme().accent : muted }}>
                  {key ? statuses[key] : '全部'}
                </Text>
              </View>
            ))}
          </View>
          <View style={row}>
            <Text style={{ ...caption, flex: 1 }}>{'工单树   ' + s.rows().length}</Text>
            <View role="checkbox" style={{ cursor: 'pointer' }} onPress={() => s.archived.update((v) => !v)}>
              <Text style={caption}>{s.archived() ? '☑  包含归档' : '☐  包含归档'}</Text>
            </View>
          </View>
        </View>
        {!s.rows().length ? (
          <Empty
            label={s.trees().length ? '没有匹配的工单' : '还没有工单'}
            hint={s.trees().length ? '调整搜索或状态筛选' : '用右上角的「新建」创建首个 Epic'}
          />
        ) : (
          <Scroll style={{ flex: 1 }} contentStyle={{ paddingHorizontal: 10, paddingBottom: 20, gap: 2 }}>
            {s.rows().map(({ node, depth }) => (
              <View
                style={{
                  ...row,
                  gap: 2,
                  paddingLeft: 5 + Math.min(depth, 6) * 14,
                  paddingRight: 10,
                  borderRadius: 8,
                  backgroundColor: s.detail()?.node.nodeId === node.nodeId ? theme().tint : '#f7f9fb',
                }}
                hoverStyle={{ backgroundColor: '#eaf0f5' }}
              >
                {node.children?.length ? (
                  <View
                    role="button"
                    testID={'fold-' + node.nodeId}
                    onPress={() =>
                      s.folded.update((ids) =>
                        ids.includes(node.nodeId)
                          ? ids.filter((x) => x !== node.nodeId)
                          : [...ids, node.nodeId],
                      )
                    }
                    style={{ width: 19, height: 42, justifyContent: 'center', cursor: 'pointer' }}
                  >
                    <Text style={{ color: muted, fontSize: 15 }}>
                      {s.folded().includes(node.nodeId) ? '›' : '⌄'}
                    </Text>
                  </View>
                ) : (
                  <View style={{ width: 19 }} />
                )}
                <View
                  role="button"
                  testID={'node-' + node.nodeId}
                  onPress={() => s.act(() => s.openNode(node.nodeId))}
                  style={{ ...row, flex: 1, paddingVertical: 10, cursor: 'pointer', gap: 10 }}
                >
                  <View
                    style={{
                      width: 23,
                      height: 23,
                      alignItems: 'center',
                      justifyContent: 'center',
                      backgroundColor: node.type === 'ticket' ? theme().accent : badges[node.type],
                      borderRadius: 6,
                    }}
                  >
                    <Text style={{ color: '#ffffff', fontSize: 11, fontWeight: 700 }}>
                      {badge[node.type]}
                    </Text>
                  </View>
                  <View style={{ flex: 1, gap: 4 }}>
                    <Text style={{ color: ink, fontSize: 14, fontWeight: 600, numberOfLines: 1 }}>
                      {node.title}
                    </Text>
                    <Text style={{ ...mono, fontSize: 11 }}>{node.nodeId + '  ·  P' + node.priority}</Text>
                  </View>
                  <View
                    style={{ width: 7, height: 7, borderRadius: 4, backgroundColor: colors[node.status] }}
                  />
                  <Text style={caption}>{node.archived ? '归档' : statuses[node.status]}</Text>
                </View>
              </View>
            ))}
          </Scroll>
        )}
      </View>
      {s.editor() ? (
        <Edit s={s} />
      ) : selectedId() ? (
        <Detail s={s} />
      ) : (
        <Empty label="选择一张工单" hint="在这里查看描述、更新状态或发起执行" />
      )}
    </View>
  )
}
