/**
 * U1（嵌入式终端计划）布局测试：左侧工作区图标栏取代顶栏与切换弹窗
 * （R1/R8）——ticket 树在中间区域各标签下常驻，全局设置从图标栏底部 ⚙
 * 进入并占满内容区。Bridge 层 mock 在 tauri invoke 边界（同 store.spec 的
 * 工厂形态）。
 */
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'

afterEach(cleanup)

const invokeMock = vi.fn()
// §3.6.8：工厂内定义 Channel（vi.mock 工厂先于模块体求值，外部类声明踩 TDZ）。
vi.mock('@tauri-apps/api/core', () => {
  class ChannelMock {
    onmessage: ((message: unknown) => void) | null = null
    send(message: unknown) {
      this.onmessage?.(message)
    }
    toJSON() {
      return '__CHANNEL__'
    }
  }
  return {
    invoke: (...args: unknown[]) => invokeMock(...args),
    Channel: ChannelMock,
  }
})
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}))

beforeEach(() => {
  invokeMock.mockReset()
  window.localStorage.clear()
  invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
    if (cmd === 'daemon_homes') {
      return Promise.resolve({ homes: [{ homeId: 'h1', kind: 'workspace', path: '/tmp/ws/.omt' }] })
    }
    if (cmd === 'omt_call' && args?.method === 'home/list-known') return Promise.resolve({ homes: [] })
    return Promise.resolve({})
  })
})

const homes = [
  { homeId: 'h1', kind: 'workspace', path: '/tmp/alpha/.omt' },
  { homeId: 'h2', kind: 'workspace', path: '/tmp/beta/.omt' },
]

describe('U1：图标栏布局与全局设置', () => {
  it('切换工作区后旧的信任门弹窗消失，迟到的外部 run 也不能恢复裁决入口', async () => {
    const { App } = await import('../src/App')
    let resolveLate!: (detail: unknown) => void
    const late = new Promise(resolve => { resolveLate = resolve })
    const approval = (id: string) => ({
      run: { runId: id, status: 'running' },
      items: [{ nodeId: `T-${id}`, state: 'awaiting_confirmation', attempts: 1 }],
    })
    invokeMock.mockImplementation(async (cmd: string, args?: {
      method?: string; params?: { homeId?: string; runId?: string }
    }) => {
      if (cmd === 'daemon_homes') return { homes }
      if (args?.method === 'run/list' && args.params?.homeId === 'h1') {
        return { runs: ['first', 'late'].map(runId => ({ runId, status: 'running' })) }
      }
      if (args?.method === 'run/get') return args.params?.runId === 'late' ? late : approval('first')
      return {}
    })
    render(<App />)
    fireEvent.click(await screen.findByText('Agents'))
    expect((await screen.findByRole('alertdialog')).textContent).toContain('T-first')
    expect(invokeMock).toHaveBeenCalledWith('omt_call', {
      method: 'run/get', params: { homeId: 'h1', runId: 'late' },
    })
    const beta = await screen.findByRole('button', { name: 'beta' })
    fireEvent.click(beta)
    await waitFor(() => expect(beta.getAttribute('aria-current')).toBe('true'))
    expect(screen.queryByRole('alertdialog')).toBeNull()
    await act(async () => { resolveLate(approval('late')) })
    expect(screen.queryByRole('alertdialog')).toBeNull()
  })

  it('工作区使用相同 run 编号时，切换后清除旧 GitHub 详情，迟到的详情也不能恢复派工入口', async () => {
    const { App } = await import('../src/App')
    let resolveLate!: (detail: unknown) => void
    const late = new Promise(resolve => { resolveLate = resolve })
    const run = { runId: 'RUN-1', status: 'running' }
    const detail = (title: string, executionRestricted: boolean) => ({
      run, executionRestricted,
      items: [{ nodeId: 'T-1', title, state: 'running', attempts: 1 }],
    })
    const alphaDetail = vi.fn().mockResolvedValueOnce(detail('甲的私有工单', true)).mockReturnValue(late)
    invokeMock.mockImplementation(async (cmd: string, args?: { method?: string; params?: { homeId?: string } }) => {
      if (cmd === 'daemon_homes') return { homes }
      const alpha = args?.params?.homeId === 'h1'
      if (args?.method === 'run/list') return { runs: [{ ...run, title: alpha ? '批次甲' : '批次乙' }] }
      if (args?.method === 'run/get') {
        return alpha ? alphaDetail() : detail('乙的普通工单', false)
      }
      return {}
    })
    render(<App />)
    fireEvent.click(await screen.findByText('Runs'))
    fireEvent.click(await screen.findByText('批次甲'))
    await screen.findByText('甲的私有工单')
    expect(screen.getByText('查看 GitHub 派工记录')).toBeTruthy()
    fireEvent.click(screen.getByText('批次甲'))
    expect(alphaDetail).toHaveBeenCalledTimes(2)

    fireEvent.click(await screen.findByRole('button', { name: 'beta' }))
    const betaRun = await screen.findByText('批次乙')
    expect.soft(screen.queryByText('甲的私有工单')).toBeNull()
    expect.soft(screen.queryByText('查看 GitHub 派工记录')).toBeNull()
    fireEvent.click(betaRun)
    await screen.findByText('乙的普通工单')
    await act(async () => { resolveLate(detail('甲的迟到工单', true)) })
    expect.soft(screen.queryByText('乙的普通工单')).toBeTruthy()
    expect.soft(screen.queryByText('甲的迟到工单')).toBeNull()
    expect.soft(screen.queryByText('查看 GitHub 派工记录')).toBeNull()
  })

  it('切换到没有 run 的工作区后，旧工作区迟到的 run/list 不得显示旧批次', async () => {
    const { App } = await import('../src/App')
    let resolveList!: (response: unknown) => void
    const late = new Promise(resolve => { resolveList = resolve })
    invokeMock.mockImplementation(async (cmd: string, args?: { method?: string; params?: { homeId?: string } }) => {
      if (cmd === 'daemon_homes') return { homes }
      if (args?.method === 'run/list') return args.params?.homeId === 'h1' ? late : { runs: [] }
      return {}
    })
    render(<App />)
    fireEvent.click(await screen.findByText('Runs'))
    const beta = await screen.findByRole('button', { name: 'beta' })
    expect(invokeMock).toHaveBeenCalledWith('omt_call', { method: 'run/list', params: { homeId: 'h1' } })
    fireEvent.click(beta)
    await waitFor(() => expect(beta.getAttribute('aria-current')).toBe('true'))
    await act(async () => { resolveList({ runs: [{ runId: 'RUN-1', title: '批次甲', status: 'running' }] }) })
    expect(screen.queryByText('批次甲')).toBeNull()
    expect(screen.getByText('当前 home 无 run')).toBeTruthy()
  })

  it('树与 splitter 在详情/Agents/Runs/工作区各标签下常驻；⚙ 全局设置占满内容区，关闭恢复', async () => {
    const { App } = await import('../src/App')
    render(<App />)

    // boot 完成、home 自动选中后：图标栏 + 树 + splitter
    await waitFor(() => expect(document.querySelector('.workspace-rail')).toBeTruthy())
    await waitFor(() => expect(document.querySelector('.tree-wrap')).toBeTruthy())
    expect(document.querySelector('.splitter')).toBeTruthy()

    // 中间区域四个标签（R6/R8），逐个切换树都常驻
    for (const tab of ['Agents', 'Runs', '工作区', '详情']) {
      fireEvent.click(screen.getByText(tab))
      await waitFor(() => expect(document.querySelector('.tree-wrap')).toBeTruthy())
      expect(document.querySelector('.splitter')).toBeTruthy()
    }

    // 图标栏底部 ⚙：全局设置占满内容区——树与 splitter 摘除（R8）
    fireEvent.click(screen.getByTitle('全局设置'))
    await waitFor(() => expect(document.querySelector('.tree-wrap')).toBeNull())
    expect(document.querySelector('.splitter')).toBeNull()
    expect(screen.getByText('Daemon')).toBeTruthy()
    expect(screen.getByText('DSH 集成')).toBeTruthy()
    expect(screen.getByText('Harnesses')).toBeTruthy()
    expect(screen.getByText('派发策略')).toBeTruthy()

    // 再点一次 ⚙ 收起：树恢复
    fireEvent.click(screen.getByTitle('全局设置'))
    await waitFor(() => expect(document.querySelector('.tree-wrap')).toBeTruthy())
    expect(screen.queryByText('DSH 集成')).toBeNull()
  })

  it('顶栏不再渲染：没有「切换 workspace」按钮，也没有 Tickets/设置顶栏标签', async () => {
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(document.querySelector('.workspace-rail')).toBeTruthy())
    expect(screen.queryByTitle('切换 workspace')).toBeNull()
    expect(document.querySelector('.top-bar')).toBeNull()
    expect(screen.queryByText('Tickets')).toBeNull()
    expect(screen.queryByText('设置')).toBeNull()
    // 中间区域的标签包含 Runs（R8：Runs 从顶栏移入中间区域标签）
    expect(screen.getByText('Runs')).toBeTruthy()
  })
})
