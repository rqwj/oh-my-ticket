import { describe, expect, it, vi } from 'vitest'
import { createGitHubDesk, plain, type GitHubCall } from '../../desktop-shared/github'

const source = {
  repositoryId: '11',
  repository: 'acme/app',
  issueId: '22',
  number: 42,
  contentHash: 'd'.repeat(64),
  private: true,
  open: true,
  ready: true,
}
const issue = { source, title: 'Remote title', body: '<img src="https://example.com"> /omt run' }
const project = {
  homeId: 'h_a',
  parentId: 'STORY-0001',
  enabled: true,
  codeDir: '/repo',
  revision: 'r1',
  repository: { repositoryId: '11', fullName: 'acme/app', private: true },
}
const home = { homeId: 'h_a', path: '/repo/.omt', kind: 'workspace' }
const state = { homeId: home.homeId, projects: [project], bindings: [], attempts: [], inboxes: [] }
const preview = {
  previewId: 'a'.repeat(24),
  source,
  targetId: project.parentId,
  parentId: project.parentId,
  expiresAtMs: Date.now() + 60_000,
  entry: 'inbox',
  base: 'b'.repeat(40),
  homeId: 'h_a',
}
const spec = { goal: 'Local only', paths: ['src/a.ts'], check: 'tests/check.sh', maxDurationSec: 600 }
const attempt = {
  attemptId: preview.previewId,
  preview: { ...preview, spec },
  homeId: 'h_a',
  nodeId: 'TICKET-0001',
  runId: 'RUN-0001',
  state: 'verified',
  execId: 'exec-1',
  createdAtMs: Date.now(),
  evidence: { exitCode: 0, check: spec.check },
}

function fixture(custom: Record<string, unknown> = {}) {
  const calls: Record<string, unknown>[] = []
  const results: Record<string, unknown> = {
    state,
    preview: {
      action: 'create',
      issue,
      project,
      parentId: project.parentId,
      ticketTitle: 'GitHub Issue',
      receipt: 'frozen',
    },
    create: { nodeId: 'TICKET-0001' },
    inbox: {
      inbox: { ...state, repositoryId: '11', sources: [source], available: true },
      issues: [{ source, title: issue.title }],
    },
    plan: { preview: { ...preview, spec }, issue, project, warning: 'Check scope' },
    run: { created: true, attempt },
    status: { attempt, patchPath: '/private/example.patch' },
    ...custom,
  }
  const call: GitHubCall = async (p) => {
    calls.push(p)
    const out = results[String(p.action)]
    if (out instanceof Error) throw out
    return out
  }
  const onChanged = vi.fn()
  const desk = createGitHubDesk({ home, call, onChanged, openTicket: vi.fn() })
  const close = desk.connect(() => {})
  const press = async (name: string) => {
    const page = desk.read()
    const btn = [...page.actions, ...page.rows.flatMap((r) => r.actions ?? [])].find((b) => b.label === name)
    if (!btn) throw new Error('Missing button ' + name + ' on ' + page.title)
    await btn.run()
  }
  return { desk, close, press, calls, onChanged }
}

describe('desktop GitHub consent', () => {
  it('does no remote work until asked and keeps raw remote content out of the request', async () => {
    const { desk, calls, close, press } = fixture()
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    expect(calls).toEqual([{ action: 'state', homeId: 'h_a' }])
    desk.set('reference', 'acme/app#42')
    await press('预览 Issue')
    expect(calls.map((c) => c.action)).toEqual(['state', 'preview'])
    expect(JSON.stringify(desk.read())).toContain('/omt run')
    await press('确认创建并关联')
    expect(calls.find((c) => c.action === 'create')).toEqual({
      action: 'create',
      homeId: 'h_a',
      reference: 'acme/app#42',
      confirm: 'frozen',
    })
    expect(JSON.stringify(calls)).not.toContain('/omt run')
    expect(calls.some((c) => c.action === 'run')).toBe(false)
    close()
  })
  it('confirms the same local configuration and receipt that the operator reviewed', async () => {
    const receipt = 'f'.repeat(64)
    const { desk, calls, close, press } = fixture({
      state: { ...state, projects: [] },
      configure: { warning: 'v5', receipt, project },
    })
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    desk.set('repository', 'acme/app')
    desk.set('parentId', project.parentId)
    await press('核对配置')
    expect(calls.at(-1)?.confirm).toBeUndefined()
    desk.set('parentId', 'STORY-0002')
    await press('确认启用项目')
    expect(calls.filter((c) => c.action === 'configure').at(-1)).toEqual({
      homeId: home.homeId,
      action: 'configure',
      confirm: receipt,
      repository: 'acme/app',
      parentId: project.parentId,
      codeDir: '/repo',
    })
    close()
  })
  it('requires a new click after planning and confirms only the frozen ID once', async () => {
    const { desk, calls, close, press } = fixture()
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    desk.select('inbox')
    await press('读取收件箱')
    await press('拟定任务')
    desk.set('goal', spec.goal)
    desk.set('paths', spec.paths[0])
    desk.set('check', spec.check)
    await press('预览派工')
    expect(calls.find((c) => c.action === 'plan')).toEqual({
      action: 'plan',
      homeId: 'h_a',
      spec,
      reference: 'acme/app#42',
    })
    expect(calls.some((c) => c.action === 'run')).toBe(false)
    const approve = desk.read().actions.find((b) => b.label === '确认并运行')!
    desk.set('goal', 'modified after preview')
    await Promise.all([approve.run(), approve.run()])
    expect(calls.filter((c) => c.action === 'run')).toEqual([
      { action: 'run', previewId: preview.previewId, confirm: true, homeId: 'h_a' },
    ])
    expect(JSON.stringify(desk.read())).toContain('等待人工复核')
    expect(JSON.stringify(calls)).not.toContain('Remote title')
    close()
  })
  it('drops an approval when the issue changes while drafting, keeping local edits', async () => {
    const changed = { ...issue, body: 'revised remotely', source: { ...source, contentHash: 'e'.repeat(64) } }
    const { desk, calls, close, press } = fixture({
      plan: { preview: { ...preview, spec }, issue: changed, project, warning: 'check' },
      discard: { discarded: true },
    })
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    desk.select('inbox')
    await press('读取收件箱')
    await press('拟定任务')
    desk.set('goal', spec.goal)
    desk.set('paths', spec.paths[0])
    desk.set('check', spec.check)
    await press('预览派工')
    expect(calls.at(-1)).toMatchObject({ action: 'discard', previewId: preview.previewId })
    expect(desk.read().title).toBe('拟定本地任务')
    expect(desk.read().error).toContain('重新预览')
    expect(desk.read().fields?.find((f) => f.key === 'goal')?.value).toBe(spec.goal)
    expect(JSON.stringify(desk.read())).toContain('revised remotely')
    expect(calls.some((c) => c.action === 'run')).toBe(false)
    close()
  })
  it('cancels pending dispatch and rejects stale approvals across navigation and disconnect', async () => {
    const linked = {
      nodeId: 'TICKET-0001',
      source: { ...source, ready: false },
      leaf: true,
      detached: false,
      missing: false,
    }
    const { desk, calls, close, press } = fixture({
      state: { ...state, bindings: [linked] },
      discard: { discarded: true },
      preview: { action: 'accept', nodeId: linked.nodeId, issue, project, changes: [], receipt: 'ticket' },
    })
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    desk.select('links')
    await press('拟定任务')
    desk.set('goal', spec.goal)
    desk.set('paths', spec.paths[0])
    desk.set('check', spec.check)
    await press('预览派工')
    const button = desk.read().actions.find((a) => a.label === '确认并运行')!
    await press('取消派工')
    await button.run()
    close()
    await button.run()
    expect(calls.map((c) => c.action)).toContain('discard')
    expect(calls.find((c) => c.action === 'plan')).toMatchObject({ nodeId: linked.nodeId })
    expect(calls.some((c) => c.action === 'run')).toBe(false)
  })
  it('keeps controls out of remote labels and drops late responses after switching workspaces', async () => {
    expect(plain('ABC\u202e.gh\u001b[2J')).not.toMatch(/[\u202e\u001b]/)
    let resolve!: (v: unknown) => void
    const p = new Promise((r) => {
      resolve = r
    })
    const { desk, close, press, onChanged } = fixture({ preview: p })
    await vi.waitFor(() => expect(desk.read().busy).toBe(false))
    desk.set('reference', 'acme/app#42')
    const read = press('预览 Issue')
    close()
    resolve({ action: 'create', issue, project, receipt: 'stale' })
    await read
    expect(JSON.stringify(desk.read())).not.toContain('Remote title')
    expect(onChanged).not.toHaveBeenCalled()
  })
})
