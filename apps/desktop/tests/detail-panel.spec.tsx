import { afterEach, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { DetailPanel } from '../src/DetailPanel'
import { omtCall } from '../src/bridge'

vi.mock('../src/bridge', () => ({ omtCall: vi.fn() }))
afterEach(() => {
  cleanup()
  vi.resetAllMocks()
})

const home = { homeId: 'h1', kind: 'workspace', path: '/workspace/.omt' }
const node = { nodeId: 'T-1', type: 'ticket', title: '普通工单', status: 'open', priority: 0, revision: 1 }
const actions = {
  onUpdated: vi.fn(async () => null),
  onSelect: vi.fn(),
  onChanged: vi.fn(),
  onDispatch: vi.fn(),
  onGitHub: vi.fn(),
}

it.each([
  ['同一工作区切换工单', 'h1', 'T-2'],
  ['跨工作区切换到相同编号', 'h2', 'T-1'],
])('%s时，迟到的普通工单详情不能覆盖 GitHub 派工入口或正文草稿', async (_, homeId, nodeId) => {
  let resolveLate!: (detail: unknown) => void
  const late = new Promise(resolve => { resolveLate = resolve })
  vi.mocked(omtCall).mockReturnValueOnce(late).mockResolvedValueOnce({
    node: { ...node, nodeId, title: '受限工单' }, executionRestricted: true, body: '原正文',
  })
  const { rerender } = render(<DetailPanel home={home} nodeId={node.nodeId} {...actions} />)
  expect(omtCall).toHaveBeenCalledWith('node/get', { homeId: home.homeId, nodeId: node.nodeId })
  rerender(<DetailPanel home={{ ...home, homeId }} nodeId={nodeId} {...actions} />)
  fireEvent.click(await screen.findByText('编辑正文'))
  fireEvent.change(screen.getByRole('textbox'), { target: { value: '未保存的修改' } })

  await act(async () => { resolveLate({ node, body: '旧正文' }) })
  expect(screen.getByRole('heading').textContent).toBe('受限工单')
  expect(screen.getByDisplayValue('未保存的修改')).toBeTruthy()
  expect(screen.queryByText('Execute')).toBeNull()
  expect(screen.queryByText('Add to run')).toBeNull()
  fireEvent.click(screen.getByText('GitHub 派工'))
  expect(actions.onGitHub).toHaveBeenCalledOnce()
})

it('同一工单重渲染保留草稿，保存后重新读取最新正文', async () => {
  vi.mocked(omtCall)
    .mockResolvedValueOnce({ node, body: '原正文' })
    .mockResolvedValueOnce({ node: { ...node, revision: 2 }, body: '已保存的正文' })
  const { rerender } = render(<DetailPanel home={home} nodeId={node.nodeId} {...actions} />)
  fireEvent.click(await screen.findByText('编辑正文'))
  fireEvent.change(screen.getByRole('textbox'), { target: { value: '草稿' } })
  rerender(<DetailPanel home={{ ...home }} nodeId={node.nodeId} {...actions} />)
  fireEvent.click(screen.getByText('保存'))
  await screen.findByText('已保存的正文')
  expect(actions.onUpdated).toHaveBeenCalledWith(node.nodeId, { body: '草稿' }, node.revision)
  expect(omtCall).toHaveBeenCalledTimes(2)
})
