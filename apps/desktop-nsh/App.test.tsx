import { expect, open, test } from 'nsh/test'
import { createStore, treeRows } from './store'
import type { TreeNode } from '../../packages/client-ts/src/generated/common'

const options = { width: 1200, height: 780 }
test('search reveals a folded match with its ancestors, hiding archived leaves', async () => {
  const node: TreeNode = {
    nodeId: 'EPIC-0001',
    homeId: 'one',
    title: 'Parent',
    type: 'epic',
    status: 'open',
    priority: 0,
    archived: false,
    children: [],
  }
  const child = { ...node, title: 'New work', nodeId: 'STORY-0001' }
  const trees = [{ ...node, children: [child, { ...child, nodeId: 'STORY-0002', archived: true }] }]
  const folded = [node.nodeId]
  expect(treeRows(trees, '', '', false, folded).length).toBe(1)
  expect(treeRows(trees, 'Work', '', false, folded).map((r) => r.node.nodeId)).toEqual([
    'EPIC-0001',
    'STORY-0001',
  ])
  expect(treeRows(trees, '', 'blocked', true, []).length).toBe(0)
  expect(treeRows(trees, 'work', '', true, folded).length).toBe(3)
})

test('a revision conflict preserves the draft', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  await app.press('编辑')
  await app.type('title', ' draft')
  await app.press('保存')
  await app.waitFor('Error: REVISION_CONFLICT')
  expect(app.value('title')).toBe('Initial draft')
  await app.press('取消')
  expect(app.texts()).toContain('Initial')
})

test('switching workspace clears the previous detail and search', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  for (const [i, name] of ['tickets', 'runs', 'agents', 'settings'].entries()) {
    const icon = app.layout('icon-' + name)!
    const button = app.layout('nav-' + i)!
    expect([icon.width, icon.height]).toEqual([20, 20])
    expect(icon.y + icon.height / 2).toBe(button.y + button.height / 2)
  }
  await app.type('search', 'xyz')
  expect(app.texts()).toContain('没有匹配的工单')
  await app.press('Other')
  expect(app.shows('重新连接')).toBe(false)
  expect(app.value('search')).toBe('')
  expect(app.texts()).not.toContain('Initial')
  await app.press('icon-runs')
  expect(app.texts()).toContain('还没有运行批次')
  await app.press('nav-2')
  expect(app.texts()).toContain('还没有 Agent 会话')
})

test('long descriptions stay at their reading position through polling', async () => {
  const app = await open('./tests/Fixture.tsx', { width: 1030, height: 620, clock: {} })
  const top = app.layout('描述')!.y
  const actions = ['执行', '编辑', '＋ 子节点', '归档']
  const initial = actions.map((label) => app.layout(label)!.y)
  await app.scroll('描述', 200)
  const reading = app.layout('描述')!.y
  await app.press('quick-theme-rose')
  expect(app.layout('描述')!.y).toBe(reading)
  expect(reading < top).toBe(true)
  await app.clock!.fastForward(4600)
  expect(app.layout('描述')!.y).toBe(reading)
  await app.clock!.fastForward(4600)
  expect(app.texts()).toContain('Updated')
  expect(app.texts()).toContain('New paragraph')
  expect(app.layout('描述')!.y).toBe(reading)
  expect(actions.map((label) => app.layout(label)!.y)).toEqual(initial)
  for (const label of actions) expect(app.layout(label)!.clipped).toBe(false)
  await app.press('node-EPIC-0002')
  expect(app.layout('描述')!.y).toBe(top)
})

test('child choices and run creation follow the selected node capabilities', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  for (const [kind, children, runnable] of [
    ['epic', ['story'], false],
    ['story', ['substory', 'ticket'], false],
    ['substory', ['ticket'], false],
    ['ticket', ['subticket'], true],
    ['subticket', [], true],
  ] as const) {
    await app.press('node-' + kind.toUpperCase() + '-0001')
    expect(app.shows('创建批次')).toBe(runnable)
    expect(app.shows('＋ 子节点')).toBe(!!children.length)
    if (children.length) {
      await app.press('＋ 子节点')
      const kinds = ['epic', 'story', 'substory', 'ticket', 'subticket']
      expect(kinds.filter((t) => app.shows(t))).toEqual(children)
      await app.press('取消')
    }
  }
})

test('confirmations reject changes of target and workspace, and cannot open while busy', async () => {
  const s = createStore(async () => {
    throw new Error('unexpected call')
  })
  const first = { homeId: 'A', kind: 'global' as const, name: 'Home' }
  s.home.set(first)
  const writes: string[] = []
  let current = 'TICKET-0001'
  const prompt = () =>
    s.confirmTarget(
      () => current,
      (id) => 'Confirm ' + id,
      async (id) => {
        writes.push(id)
      },
    )
  await s.act(async () => prompt())
  expect(!!s.confirm()).toBe(false)
  prompt()
  current = 'TICKET-0002'
  await s.act(s.confirm()!.action)
  expect(!!s.error()).toBe(true)
  current = 'RUN-0001'
  prompt()
  s.home.set({ ...first, homeId: 'B' })
  await s.act(s.confirm()!.action)
  expect(!!s.error()).toBe(true)
  expect(writes).toEqual([])
  prompt()
  await s.act(s.confirm()!.action)
  expect(writes).toEqual(['RUN-0001'])
})

test('ticket and run confirmations are disabled while another target loads', async () => {
  const app = await open('./tests/Fixture.tsx', { ...options, clock: {} })
  await app.press('归档')
  await app.press('node-TICKET-0002')
  expect(app.enabled('归档')).toBe(false)
  await app.wait(300)
  expect(app.shows('确定')).toBe(false)
  await app.press('nav-1')
  await app.press('取消批次')
  await app.press('History')
  expect(app.enabled('取消批次')).toBe(false)
  await app.wait(300)
  for (const label of ['确定', '启动', '暂停', '继续', '取消批次', '重试', '打回'])
    expect(app.shows(label)).toBe(false)
})

test('rejecting a run item leaves it interrupted and retryable', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  await app.press('nav-1')
  expect(app.shows('启动')).toBe(false)
  expect(app.shows('继续')).toBe(false)
  await app.press('打回')
  expect(app.texts().some((line) => line.startsWith('interrupted '))).toBe(true)
  expect(app.shows('取消批次')).toBe(false)
  await app.press('重试')
  expect(app.texts().some((line) => line.startsWith('pending '))).toBe(true)
  expect(app.shows('重试')).toBe(false)
  expect(app.shows('暂停')).toBe(true)
})

test('GitHub verification drops the worker review prompt and refuses a stale reject', async () => {
  const runId = 'run-1'
  const nodeId = 'TICKET-0001'
  const execId = 'exec-gh-12ab34cd56ef12ab34cd56ef'
  let restricted = false
  const writes: string[] = []
  const s = createStore(async <T,>(method: string) => {
    if (method === 'exec/list') return { execs: [{ execId, runId, mode: 'headless' }] } as T
    if (method === 'exec/tail') return [] as T
    if (method === 'run/get') return {
      run: { runId, homeId: 'A', status: 'running', progress: { awaitingConfirmation: 1 } },
      executionRestricted: restricted,
      items: [{ runId, nodeId, homeId: 'A', state: 'awaiting_confirmation', canReview: !restricted }],
    } as T
    writes.push(method)
    throw new Error('unexpected write')
  })
  s.home.set({ homeId: 'A', kind: 'workspace', name: 'Test' })
  await s.navigate('Agents')
  expect(s.awaitingCount(execId)).toBe(1)
  await s.openRun(runId)
  restricted = true
  await s.control(runId, 'reject', nodeId)
  expect(writes).toEqual([])
  expect(s.run()?.executionRestricted).toBe(true)
  await s.refresh()
  expect(s.awaitingCount(execId)).toBe(0)
})

test('worker picker restores, searches and dispatches a model', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  await app.press('执行')
  await app.waitFor('local/large')
  expect(app.enabled('codex')).toBe(false)
  await app.press('model')
  await app.waitFor('model-search')
  expect(app.texts()).toContain('local')
  await app.type('model-search', 'small')
  await app.press('local/small')
  expect(app.enabled('确认启动')).toBe(false)
  await app.press('worker-permission')
  await app.press('确认启动')
  await app.waitFor('Error: dispatch pi/local/small unattended=true')
})

test('automatic execution requires fresh acknowledgement across models and tools', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  await app.press('执行')
  await app.waitFor('local/large')
  expect(app.texts().some((line) => line.includes('pi 将自动执行文件和命令操作'))).toBe(true)
  expect(app.enabled('确认启动')).toBe(false)
  await app.press('worker-permission')
  expect(app.enabled('确认启动')).toBe(true)
  await app.press('model')
  await app.press('local/small')
  expect(app.enabled('确认启动')).toBe(false)
  await app.press('worker-permission')
  await app.press('claude')
  await app.press('确认启动')
  await app.waitFor('Error: dispatch claude/ unattended=false')
  await app.press('worker-permission')
  await app.press('pi')
  await app.waitFor('local/large')
  expect(app.enabled('确认启动')).toBe(false)
})

test('worker picker ignores late results and falls back on a missing model or failed query', async () => {
  const app = await open('./tests/Fixture.tsx', { ...options, clock: {} })
  await app.press('执行')
  await app.waitFor('local/large')
  await app.press('omp')
  expect(app.enabled('确认启动')).toBe(false)
  await app.press('pi')
  await app.wait(300)
  expect(app.texts()).toContain('local/large')
  await app.press('omp')
  await app.wait(300)
  expect(app.texts()).toContain('默认（不指定）')
  await app.press('claude')
  expect(app.shows('model')).toBe(false)
  await app.press('确认启动')
  await app.waitFor('Error: dispatch claude/ unattended=false')
})

test('terminal resume follows the session availability reported by the bridge', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  await app.press('nav-2')
  await app.press('Agent missing')
  expect(app.texts()).toContain('当前没有可恢复的会话引用。')
  expect(app.enabled('恢复会话')).toBe(false)
  await app.press('Agent resumable')
  expect(app.enabled('恢复会话')).toBe(true)
})

test('worker log keeps its position across polls and resets for another execution', async () => {
  const app = await open('./tests/Fixture.tsx', { ...options, clock: {} })
  await app.press('nav-2')
  const y = () => app.layout('exec-log-text')!.y - app.layout('exec-log')!.y
  await app.scroll('exec-log', -30000)
  const top = y()
  await app.scroll('exec-log', 300)
  const reading = y()
  expect(reading < top).toBe(true)
  await app.clock!.fastForward(4600)
  expect(y()).toBe(reading)
  await app.clock!.fastForward(4600)
  expect(y()).toBe(reading)
  expect(app.texts().some((line) => line.includes('first row 0'))).toBe(true)
  await app.press('log-latest')
  expect(app.texts().some((line) => line.includes('first row 199'))).toBe(true)
  expect(y() < reading).toBe(true)
  await app.press('Agent second')
  expect(y() < reading).toBe(true)
  expect(app.texts().some((line) => line.includes('second row 0'))).toBe(true)
})

test('normal transcript folds tools and thinking, Raw shows lines and switching retains expansion', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  await app.press('nav-2')
  await app.press('Agent tools')
  const includes = (text: string) => app.texts().some((s) => s.includes(text))
  const column = app.layout('icon-start')!.x
  for (const name of ['steps', 'message', 'usage', 'stop']) {
    expect(app.layout('icon-' + name)!.x).toBe(column)
  }
  expect(app.shows('icon-down')).toBe(false)
  expect(includes('2 次工具调用')).toBe(true)
  expect(includes('40 tok')).toBe(true)
  expect(includes('$0.0080')).toBe(true)
  expect(includes('Finished')).toBe(true)
  expect(includes('file preview')).toBe(false)
  await app.press('turn-0-1')
  expect(app.shows('icon-down')).toBe(true)
  expect(app.shows('icon-tool')).toBe(true)
  expect(app.layout('icon-thought')!.x).toBe(app.layout('turn-0-1-1')!.x)
  expect(includes('read · file preview')).toBe(true)
  expect(includes('test · tests failed')).toBe(true)
  expect(includes('unparsed')).toBe(false)
  expect(includes('second line')).toBe(false)
  await app.press('turn-0-1-1')
  expect(includes('TASK.md')).toBe(true)
  expect(includes('second line')).toBe(true)
  await app.press('turn-0-1-0')
  expect(includes('Check details')).toBe(true)
  await app.press('Raw')
  expect(app.shows('icon-steps')).toBe(false)
  expect(includes('unparsed')).toBe(true)
  await app.press('普通')
  expect(includes('Check details')).toBe(true)
  expect(includes('1 项完成待人工确认')).toBe(true)
  await app.press('查看批次')
  expect(app.shows('确认完成')).toBe(true)
})

test('accent selection persists across launches and workspaces without saving other settings', async () => {
  const app = await open('./tests/Fixture.tsx', { ...options, storage: { 'desktop.accent': 'unknown' } })
  expect(app.texts()).toContain('松石青')
  await app.press('nav-3')
  await app.type('worker-seconds', '600')
  await app.press('theme-iris')
  expect(app.value('worker-seconds')).toBe('600')
  expect(app.storage()['desktop.accent']).toBe('iris')
  expect(app.accessibility('quick-theme-iris')?.selected).toBe(true)
  expect(app.accessibility('theme-teal')?.selected).toBe(false)
  await app.press('Other')
  expect(app.texts()).toContain('鸢尾紫')
  const restarted = await open('./tests/Fixture.tsx', { ...options, storage: app.storage() })
  expect(restarted.texts()).toContain('鸢尾紫')
  for (const color of ['blue', 'teal', 'forest', 'clay', 'rose', 'graphite']) {
    await restarted.press('quick-theme-' + color)
    expect(restarted.storage()['desktop.accent']).toBe(color)
  }
})

test('master dispatch can only be enabled from a listed workspace and disabled from any home', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  await app.press('Other')
  await app.press('nav-3')
  expect(app.enabled('master-dispatch')).toBe(false)
  expect(app.texts().some((line) => line.includes('无法确认当前工作区在列表中'))).toBe(true)
  await app.press('Listed')
  await app.press('nav-3')
  await app.press('master-dispatch')
  await app.press('保存设置')
  await app.press('Other')
  await app.press('nav-3')
  expect(app.enabled('master-dispatch')).toBe(true)
  await app.type('worker-seconds', '600')
  await app.press('保存设置')
  expect(app.shows('重新连接')).toBe(false)
  await app.press('master-dispatch')
  await app.press('保存设置')
  await app.press('刷新')
  expect(app.enabled('master-dispatch')).toBe(false)
})

test('changing theme preserves the ticket draft and expanded log details', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  await app.press('编辑')
  await app.type('title', ' Draft')
  const draft = app.value('title')
  await app.press('quick-theme-blue')
  expect(app.value('title')).toBe(draft)
  await app.press('取消')
  await app.press('nav-2')
  await app.press('Agent tools')
  await app.press('turn-0-1')
  await app.press('turn-0-1-1')
  await app.press('quick-theme-clay')
  expect(app.texts().some((t) => t.includes('second line'))).toBe(true)
})

test('GitHub reads only on request, distinguishes ticket import and drops a canceled assignment', async () => {
  const app = await open('./tests/Fixture.tsx', options)
  await app.press('Other')
  await app.press('nav-github')
  await app.waitFor('从 Issue 创建或关联')
  await app.type('github-reference', 'acme/app#42')
  await app.press('预览 Issue')
  await app.waitFor('确认创建并关联')
  expect(app.texts()).toContain('/omt run')
  await app.press('确认创建并关联')
  await app.waitFor('TICKET-0001 已关联。未启动 Agent。')
  await app.press('拟定任务')
  await app.waitFor('拟定本地任务')
  await app.type('github-goal', 'Fix counter')
  await app.type('github-paths', 'src/a.ts')
  await app.type('github-check', 'check.sh')
  await app.press('预览派工')
  await app.waitFor('确认并运行')
  await app.press('取消派工')
  await app.waitFor('已撤销本次预览，可继续编辑。')
  expect(app.value('github-goal')).toBe('Fix counter')
  expect(app.texts()).not.toContain('确认并运行')
})

test('GitHub inbox opens a single-task preview then shows evidence for the confirmed ID', async () => {
  const app = await open('./tests/Fixture.tsx', { width: 1030, height: 620 })
  await app.press('Other')
  await app.press('nav-github')
  await app.waitFor('从 Issue 创建或关联')
  await app.press('收件箱')
  await app.press('读取收件箱')
  await app.waitFor('拟定任务')
  await app.press('拟定任务')
  await app.waitFor('拟定本地任务')
  await app.type('github-goal', 'Fix counter')
  await app.type('github-paths', 'src/a.ts')
  await app.type('github-check', 'check.sh')
  const top = app.layout('拟定本地任务')!.y
  await app.scroll('拟定本地任务', 220)
  expect(app.layout('拟定本地任务')!.y < top).toBe(true)
  await app.press('预览派工')
  await app.waitFor('确认并运行')
  expect(app.layout('确认派工范围')!.y).toBe(top)
  await app.press('确认并运行')
  await app.waitFor('检查通过，等待人工复核')
  await app.waitFor('/private/fixture.patch')
  expect(app.texts()).toContain('验收退出码  0')
  await app.press('派工记录')
  await app.press('查看派工')
  await app.waitFor('检查通过，等待人工复核')
})

test('GitHub reconnects after a lost launch reply and checks only the original ID', async () => {
  const app = await open('./tests/Fixture.tsx', { width: 1030, height: 620 })
  await app.press('Other')
  await app.press('nav-github')
  await app.waitFor('从 Issue 创建或关联')
  await app.press('收件箱')
  await app.press('读取收件箱')
  await app.waitFor('拟定任务')
  await app.press('拟定任务')
  await app.waitFor('拟定本地任务')
  await app.press('预览派工')
  await app.waitFor('expected a local goal')
  expect(app.shows('重新连接')).toBe(false)
  await app.type('github-goal', 'Fix counter')
  await app.type('github-paths', 'src/a.ts')
  await app.type('github-check', 'check.sh')
  await app.type('github-model', 'test/disconnect')
  await app.press('预览派工')
  await app.waitFor('确认并运行')
  await app.press('确认并运行')
  await app.waitFor('启动结果未知，请勿重复派工')
  const id = 'a'.repeat(24)
  expect(app.shows('重新连接')).toBe(true)
  expect(app.shows('确认并运行')).toBe(false)
  expect(app.texts().some((text) => text.includes(id))).toBe(true)
  await app.press('刷新本地记录')
  await app.waitFor('请重新连接桌面服务')
  expect(app.shows('重新连接')).toBe(true)
  await app.press('重新连接')
  await app.waitFor('核对派工状态')
  expect(app.shows('重新连接')).toBe(false)
  expect(app.texts().some((text) => text.includes(id))).toBe(true)
  await app.press('核对派工状态')
  await app.waitFor('/private/fixture.patch')
  expect(app.texts()).toContain('检查通过，等待人工复核')
})
