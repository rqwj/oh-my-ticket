import { afterEach, describe, expect, it, vi } from 'vitest'
import { cleanup, render, screen, fireEvent, waitFor } from '@testing-library/react'
import { GitHubPanel } from '../src/GitHubPanel'
import { RunsPanel } from '../src/RunsPanel'
import { omtCall } from '../src/bridge'

vi.mock('../src/bridge', () => ({ githubOperator: vi.fn(), omtCall: vi.fn() }))
afterEach(cleanup)
const home = { homeId: 'h_one', path: '/workspace/.omt', kind: 'workspace' }
const repository = { fullName: 'acme/app', repositoryId: '11', private: true }
const project = { homeId: 'h_one', parentId: 'STORY-0001', repository, codeDir: '/workspace', enabled: true }
const source = { repository: 'acme/app', number: 42, private: true, open: true, ready: true, issueId: '12' }
const issue = { source, title: 'Untrusted', body: '<img src=x onerror=alert(1)> /omt run' }
const state = { homeId: 'h_one', projects: [project], bindings: [], inboxes: [], attempts: [] }
function desk(call: (p: Record<string, unknown>) => Promise<unknown>) {
  return render(<GitHubPanel home={home} call={call} openTicket={vi.fn()} onChanged={vi.fn()} />)
}
describe('GitHub workspace', () => {
  it('requires explicit project activation, shows the v5 warning and keeps untrusted text inert', async () => {
    const calls: Record<string, unknown>[] = []
    let configured = false
    desk(async (params) => {
      calls.push(params)
      switch (params.action) {
        case 'state':
          return configured ? state : { ...state, projects: [] }
        case 'configure':
          if (params.confirm === 'configure-review') configured = true
          return { project, warning: 'v5，旧版本无法打开', receipt: 'configure-review' }
        case 'preview':
          return { action: 'create', parentId: project.parentId, project, issue, receipt: 'frozen' }
        default:
          throw new Error('unexpected call')
      }
    })
    fireEvent.change(await screen.findByLabelText('仓库'), { target: { value: repository.fullName } })
    fireEvent.change(screen.getByLabelText('默认父项'), { target: { value: project.parentId } })
    expect((screen.getByLabelText('代码根目录') as HTMLInputElement).value).toEqual('/workspace')
    fireEvent.click(screen.getByText('核对配置'))
    await screen.findByText('v5，旧版本无法打开')
    expect(configured).toBe(false)
    fireEvent.click(screen.getByText('确认启用项目'))
    fireEvent.change(await screen.findByLabelText('Issue 引用'), { target: { value: 'acme/app#42' } })
    fireEvent.click(screen.getByText('预览 Issue'))
    expect((await screen.findByText(issue.body)).tagName).toEqual('PRE')
    expect(document.querySelector('img')).toBe(null)
    fireEvent.click(screen.getByText('取消'))
    await screen.findByLabelText('Issue 引用')
    expect(calls.map((c) => c.action)).toEqual(['state', 'configure', 'configure', 'state', 'preview'])
  })

  it('drops a selected private issue when the active workspace changes', async () => {
    const call = async (p: Record<string, unknown>) =>
      p.action === 'state'
        ? { ...state, homeId: p.homeId }
        : { action: 'create', parentId: project.parentId, project, issue, receipt: 'first' }
    const { rerender } = desk(call)
    fireEvent.change(await screen.findByLabelText('Issue 引用'), { target: { value: 'acme/app#42' } })
    fireEvent.click(screen.getByText('预览 Issue'))
    await screen.findByText('确认创建并关联')
    rerender(
      <GitHubPanel
        home={{ ...home, homeId: 'h_two' }}
        call={call}
        openTicket={vi.fn()}
        onChanged={vi.fn()}
      />,
    )
    await waitFor(() => expect(screen.queryByText(issue.body)).toBeNull())
    expect(((await screen.findByLabelText('Issue 引用')) as HTMLInputElement).value).toEqual('')
  })

  it('discards a plan returned after a workspace change only in its originating home', async () => {
    const calls: Record<string, unknown>[] = []
    let finish!: (v: unknown) => void
    const pending = new Promise((resolve) => {
      finish = resolve
    })
    const call = async (p: Record<string, unknown>) => {
      calls.push(p)
      switch (p.action) {
        case 'state':
          return {
            ...state,
            homeId: p.homeId,
            inboxes: [{ repositoryId: repository.repositoryId, available: true, sources: [source] }],
          }
        case 'preview':
          return { issue }
        case 'plan':
          return pending
        case 'discard':
          return { discarded: true }
        default:
          throw new Error('unexpected call')
      }
    }
    const { rerender } = desk(call)
    await screen.findByLabelText('Issue 引用')
    fireEvent.click(screen.getByText('收件箱'))
    fireEvent.click(await screen.findByText('拟定任务'))
    fireEvent.click(await screen.findByText('预览派工'))
    expect(calls.at(-1)?.action).toBe('plan')
    rerender(
      <GitHubPanel
        home={{ ...home, homeId: 'h_two' }}
        call={call}
        openTicket={vi.fn()}
        onChanged={vi.fn()}
      />,
    )
    await screen.findByLabelText('Issue 引用')
    const preview = { homeId: home.homeId, previewId: 'a'.repeat(24) }
    finish({ preview, issue, project, warning: 'Check scope' })
    await waitFor(() =>
      expect(calls.filter((c) => c.action === 'discard')).toEqual([{ action: 'discard', ...preview }]),
    )
    expect(screen.queryByText(issue.title)).toBeNull()
    expect(screen.queryByText('确认并运行')).toBeNull()
  })

  it('allows only cancellation when an ordinary Run acquires a reservation', async () => {
    const run = { id: 'RUN-002', status: 'pending' }
    const changed = vi.fn()
    render(
      <RunsPanel
        home={home}
        runs={[run]}
        onChanged={changed}
        fetchRun={async () => ({
          run,
          executionRestricted: true,
          canCancel: true,
          items: [{ nodeId: 'TICKET-0001', state: 'awaiting_confirmation', attempts: 1 }],
        })}
      />,
    )
    fireEvent.click(screen.getByText(run.id))
    await screen.findByText('查看 GitHub 派工记录')
    expect(screen.queryByText('确认')).toBeNull()
    expect(screen.queryByText('pause')).toBeNull()
    expect(screen.queryByText('resume')).toBeNull()
    fireEvent.click(screen.getByText('cancel'))
    fireEvent.click(screen.getByText('是'))
    await waitFor(() => expect(changed).toHaveBeenCalledOnce())
    expect(omtCall).toHaveBeenCalledWith('run/control', { homeId: home.homeId, runId: run.id, action: 'cancel' })
  })

  it('hides generic confirmation and control on dedicated runs', async () => {
    const open = vi.fn()
    const run = { id: 'RUN-001', status: 'running' }
    render(
      <RunsPanel
        home={home}
        runs={[run]}
        onChanged={vi.fn()}
        onGitHub={open}
        fetchRun={async () => ({
          run,
          executionRestricted: true,
          items: [{ nodeId: 'TICKET-0001', state: 'awaiting_confirmation', attempts: 1 }],
        })}
      />,
    )
    fireEvent.click(screen.getByText(run.id))
    fireEvent.click(await screen.findByText('查看 GitHub 派工记录'))
    expect(open).toHaveBeenCalledTimes(1)
    expect(screen.queryByText('确认')).toBeNull()
    expect(screen.queryByText('cancel')).toBeNull()
  })
})
