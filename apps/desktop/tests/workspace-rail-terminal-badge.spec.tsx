// @vitest-environment jsdom
/**
 * U8 / R2：图标栏角标——terminalCounts 里 >0 的 home 显示数字角标；0 或
 * 缺省不显示。直渲染 WorkspaceRail（其余行为已由 app-layout 套件覆盖）。
 */
import '@testing-library/jest-dom/vitest'
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest'
import { cleanup, render, screen } from '@testing-library/react'

afterEach(cleanup)

const invokeMock = vi.fn()
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
  Channel: class {},
}))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn().mockResolvedValue(() => {}) }))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn(), ask: vi.fn() }))

import { WorkspaceRail } from '../src/WorkspaceRail'

const base = {
  workspaces: [
    { path: '/tmp/ws-a', homeId: 'h_a', name: 'app' },
    { path: '/tmp/ws-b', homeId: 'h_b', name: 'beta' },
    { path: '/tmp/ws-c', homeId: 'h_c', name: 'gamma' },
  ],
  knownHomes: [],
  homes: [],
  activeHomeId: 'h_a',
  errors: {},
  isMissingWorkspace: () => false,
  settingsOpen: false,
  addOpen: false,
  onSelect: vi.fn(),
  onAdd: vi.fn().mockResolvedValue(null),
  onAddOpen: vi.fn(),
  onAddClose: vi.fn(),
  onToggleSettings: vi.fn(),
  onOpenSettings: vi.fn(),
  onOpenTerminal: vi.fn(),
  onRemove: vi.fn().mockResolvedValue(undefined),
}

beforeEach(() => {
  invokeMock.mockResolvedValue({})
})

describe('WorkspaceRail 终端角标（R2）', () => {
  it('terminalCounts >0 的工作区显示数字角标；0 与缺省不显示', () => {
    render(
      <WorkspaceRail
        {...base}
        terminalCounts={{ h_a: 2, h_b: 0 }}
      />,
    )
    expect(screen.getByLabelText('2 个运行中的终端')).toHaveTextContent('2')
    // ws-b 为 0、ws-c 缺省——只有 h_a 一个角标
    expect(screen.getAllByLabelText(/运行中的终端/)).toHaveLength(1)
  })

  it('不传 terminalCounts（旧调用方）不显示任何角标', () => {
    render(<WorkspaceRail {...base} />)
    expect(screen.queryByLabelText(/运行中的终端/)).toBeNull()
  })
})
