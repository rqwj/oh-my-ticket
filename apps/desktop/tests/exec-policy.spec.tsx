// @vitest-environment jsdom
/**
 * A8 派发策略设置页（ExecPolicySection）测试：生效策略与来源展示、无人
 * 值守 / 威胁模型如实文案（Q-10 同源的「能执行 shell 的 agent」）、保存
 * 经 exec_policy_set、数值校验拒绝（不发 invoke）、空 harness 警示、
 * POLICY_INVALID 预填文档默认值 + 恢复默认值、读取失败重试。Mock 边界照
 * harness-manager.spec.tsx（tauri invoke / Channel / dialog / app-version）。
 */
import '@testing-library/jest-dom/vitest'
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest'
import { cleanup, render, screen, waitFor, fireEvent } from '@testing-library/react'

afterEach(cleanup)

const invokeMock = vi.fn()
// §3.6.8：mock 工厂必须导出 Channel（凡 import Channel 的模块在只导出
// invoke 的旧 mock 下会崩）。类定义收在工厂内：vi.mock 工厂先于模块体
// 求值，外部类声明会踩 TDZ。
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
vi.mock('@tauri-apps/api/app', () => ({
  getVersion: vi.fn().mockResolvedValue('0.6.4'),
}))
const openMock = vi.fn()
const askMock = vi.fn()
vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: (...args: unknown[]) => openMock(...args),
  ask: (...args: unknown[]) => askMock(...args),
}))

import { ExecPolicySection } from '../src/ExecPolicySection'

const defaults = {
  allowFromCli: true, allowFromMcp: false, harnesses: ['pi', 'omp', 'opencode'],
  workspaces: 'homeWorkspaceOnly', maxConcurrent: 4, maxDurationSec: 1800, approvalMode: 'inherit',
}
const ok = (extra: object = {}) => ({ policy: defaults, defaults, source: 'default', path: '/p', ...extra })
const desktopDefaults = { desktopMaxDurationSec: 7200, interactiveMaxDurationSec: null, terminalMasterDispatch: false }
const desktopOk = (extra: object = {}) => ({ settings: { ...desktopDefaults }, defaults: { ...desktopDefaults }, source: 'default', path: '/d.json', warning: null, ...extra })

/** 两个命令各回各的视图；desktop_settings_set 回读入参里的 patch。 */
function bothMocks(overrides: { policy?: object; desktop?: object } = {}) {
  return (cmd: string, args?: { policy?: typeof defaults; patch?: Record<string, unknown> }) => {
    if (cmd === 'exec_policy_get') return Promise.resolve(overrides.policy ?? ok())
    if (cmd === 'desktop_settings_get') return Promise.resolve(overrides.desktop ?? desktopOk())
    if (cmd === 'exec_policy_set') return Promise.resolve(ok({ policy: args!.policy, source: 'file' }))
    if (cmd === 'desktop_settings_set') return Promise.resolve(desktopOk({ settings: { ...desktopDefaults, ...args!.patch }, source: 'file' }))
    return cmd ? Promise.reject(new Error(cmd)) : Promise.resolve(undefined)
  }
}

describe('ExecPolicySection', () => {
  beforeEach(() => invokeMock.mockReset())

  it('C3 offers Codex only by opt-in and explains sandbox boundaries next to the checkbox', async () => {
    invokeMock.mockImplementation(bothMocks())
    render(<ExecPolicySection />)
    const codex = await screen.findByRole('checkbox', { name: 'codex' })
    expect(codex).not.toBeChecked()
    const note = screen.getByText(/可读工作区外的文件/)
    expect(note.textContent).toContain('只能写入工作区')
    expect(note.textContent).toContain('不能提交')
    expect(note.textContent).toContain('不能联网')
    expect(note.textContent).toContain('即使沙箱禁用联网，run__report 的 note 仍可将读到的内容带出')
    expect(note.id).toBeTruthy()
    expect(codex).toHaveAttribute('aria-describedby', note.id)
    fireEvent.click(codex)
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('exec_policy_set', {
      policy: { ...defaults, harnesses: [...defaults.harnesses, 'codex'] },
    }))
  })

  it('shows the effective policy, its source and the unattended/CLI warnings', async () => {
    invokeMock.mockImplementation(bothMocks())
    render(<ExecPolicySection />)
    expect(await screen.findByLabelText('允许经 MCP 派发')).not.toBeChecked()
    expect(screen.getByLabelText('允许经 CLI 派发')).toBeChecked()
    // §49 策略设置测试守「默认来源」提示：文案已改为「出厂默认」，旧断言
    // /默认值/ 只匹配到「恢复默认值」按钮——提示被删掉测试也绿。
    expect(screen.getByText(/出厂默认/)).toBeInTheDocument()
    // R27 的终端主 agent 说明也含「无人值守」——按原警告段的完整短语匹配
    expect(screen.getByText(/一律无人值守运行/)).toBeInTheDocument()
    expect(screen.getByText(/能执行 shell 的 agent/)).toBeInTheDocument()
    expect(screen.getByText(/只影响之后的派发/)).toBeInTheDocument()
  })

  it('§49 source=file 时不显示「出厂默认」提示', async () => {
    invokeMock.mockImplementation(bothMocks({ policy: ok({ source: 'file' }) }))
    render(<ExecPolicySection />)
    expect(await screen.findByLabelText('允许经 MCP 派发')).not.toBeChecked()
    expect(screen.queryByText(/出厂默认/)).toBeNull()
  })

  it('saves toggles and numeric limits through exec_policy_set', async () => {
    invokeMock.mockImplementation(bothMocks())
    render(<ExecPolicySection />)
    fireEvent.click(await screen.findByLabelText('允许经 MCP 派发'))
    fireEvent.change(screen.getByLabelText('最大并发'), { target: { value: '2' } })
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('exec_policy_set', {
      policy: { ...defaults, allowFromMcp: true, maxConcurrent: 2 },
    }))
    expect(await screen.findByRole('status')).toHaveTextContent('已保存')
  })

  it('reports validation errors as an alert tied to the field, without invoking', async () => {
    invokeMock.mockImplementation(bothMocks())
    render(<ExecPolicySection />)
    const field = await screen.findByLabelText('最大并发')
    fireEvent.change(field, { target: { value: '0' } })
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/最大并发须在 1–32 之间/)
    expect(field).toHaveAttribute('aria-invalid', 'true')
    expect(invokeMock).not.toHaveBeenCalledWith('exec_policy_set', expect.anything())
  })

  it('warns inline when no harness is allowed', async () => {
    invokeMock.mockImplementation(bothMocks({ policy: ok({ policy: { ...defaults, harnesses: [] } }) }))
    render(<ExecPolicySection />)
    expect(await screen.findByText(/一个 harness 都没选/)).toBeInTheDocument()
  })

  it('prefills documented defaults when the file is invalid and offers restore-defaults', async () => {
    invokeMock.mockImplementation(bothMocks({ policy: { error: 'POLICY_INVALID: 无法解析', defaults, path: '/p' } }))
    render(<ExecPolicySection />)
    expect(await screen.findByText(/策略文件无效/)).toBeInTheDocument()
    expect(screen.getByText(/CLI 和 MCP 派发已全部拒绝/)).toBeInTheDocument()
    expect(screen.getByText(/下面已填入默认值/)).toBeInTheDocument()
    expect(screen.getByLabelText('允许经 CLI 派发')).toBeChecked()
    fireEvent.click(screen.getByLabelText('允许经 CLI 派发'))
    fireEvent.click(screen.getByRole('button', { name: '恢复默认值' }))
    expect(screen.getByLabelText('允许经 CLI 派发')).toBeChecked()
  })

  it('shows the load error with a retry button instead of loading forever', async () => {
    invokeMock.mockReset()
      .mockRejectedValueOnce(new Error('boom'))
      .mockImplementationOnce((cmd: string) => (cmd === 'exec_policy_get' ? Promise.resolve(ok()) : cmd ? Promise.reject(new Error(cmd)) : Promise.resolve(undefined)))
      .mockImplementation(bothMocks())
    render(<ExecPolicySection />)
    expect(await screen.findByRole('alert')).toHaveTextContent(/读取派发策略失败/)
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByLabelText('允许经 MCP 派发')).toBeInTheDocument()
  })

  // ── U3（KTD5）：三项时长上限 ─────────────────────────────────────────────

  it('F-TERM-32：取消「交互式终端不限时」后数值框可编辑（回填 3600 而非 null）', async () => {
    invokeMock.mockImplementation(bothMocks())
    render(<ExecPolicySection />)
    const unlimited = await screen.findByLabelText('交互式终端不限时')
    expect(unlimited).toBeChecked()
    const field = screen.getByLabelText('交互式终端时长上限（秒）') as HTMLInputElement
    expect(field).toBeDisabled()
    fireEvent.click(unlimited)
    expect(unlimited).not.toBeChecked()
    expect(field).not.toBeDisabled()
    expect(field.value).toBe('3600')
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('desktop_settings_set', {
      patch: { desktopMaxDurationSec: 7200, interactiveMaxDurationSec: 3600, terminalMasterDispatch: false },
    }))
  })

  it('shows the three duration caps with the only-new-execs note and desktop.json defaults', async () => {
    invokeMock.mockImplementation(bothMocks())
    render(<ExecPolicySection />)
    // 默认：交互式不限时（勾选、数值禁用）、桌面端 7200、CLI/MCP 1800
    expect(await screen.findByLabelText('交互式终端不限时')).toBeChecked()
    expect(screen.getByLabelText('交互式终端时长上限（秒）')).toBeDisabled()
    expect((screen.getByLabelText('桌面端派发时长上限（秒）') as HTMLInputElement).value).toBe('7200')
    expect((screen.getByLabelText('CLI / MCP 最长时长（秒）') as HTMLInputElement).value).toBe('1800')
    expect(screen.getByText(/时长上限的修改只对之后新启动的 exec 生效/)).toBeInTheDocument()
  })

  it('R27：终端主 agent 派发授权开关随 desktop_settings_set 保存，说明全局 MCP 开关的影响范围', async () => {
    invokeMock.mockImplementation(bothMocks())
    render(<ExecPolicySection />)
    const toggle = await screen.findByLabelText('允许内嵌终端主 agent 派发')
    expect(toggle).not.toBeChecked()
    // R27：说明文案点名全局 MCP 派发会让其他 MCP 客户端也能无人值守派发
    expect(
      screen.getByText(/打开它会让其他 MCP 客户端也能发起无人值守的 exec/),
    ).toBeInTheDocument()
    fireEvent.click(toggle)
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('desktop_settings_set', {
      patch: { desktopMaxDurationSec: 7200, interactiveMaxDurationSec: null, terminalMasterDispatch: true },
    }))
    expect(await screen.findByRole('status')).toHaveTextContent('已保存')
  })

  it('saves duration caps through desktop_settings_set with null meaning unlimited', async () => {
    invokeMock.mockImplementation(bothMocks())
    render(<ExecPolicySection />)
    // 交互式从「不限时」切到具体值；桌面端改 3600
    fireEvent.click(await screen.findByLabelText('交互式终端不限时'))
    fireEvent.change(screen.getByLabelText('交互式终端时长上限（秒）'), { target: { value: '3600' } })
    fireEvent.change(screen.getByLabelText('桌面端派发时长上限（秒）'), { target: { value: '3600' } })
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('desktop_settings_set', {
      patch: { desktopMaxDurationSec: 3600, interactiveMaxDurationSec: 3600, terminalMasterDispatch: false },
    }))
    expect(await screen.findByRole('status')).toHaveTextContent('已保存')
  })

  it('rejects sub-minute desktop caps client-side without invoking', async () => {
    invokeMock.mockImplementation(bothMocks())
    render(<ExecPolicySection />)
    fireEvent.click(await screen.findByLabelText('交互式终端不限时'))
    fireEvent.change(screen.getByLabelText('交互式终端时长上限（秒）'), { target: { value: '30' } })
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/不得小于 60 秒/)
    expect(invokeMock).not.toHaveBeenCalledWith('desktop_settings_set', expect.anything())
  })

  it('surfaces the INVALID_INPUT text error from the server', async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'exec_policy_get') return Promise.resolve(ok())
      if (cmd === 'desktop_settings_get') return Promise.resolve(desktopOk())
      if (cmd === 'exec_policy_set') return Promise.resolve(ok({ source: 'file' }))
      if (cmd === 'desktop_settings_set') return Promise.reject('INVALID_INPUT：desktopMaxDurationSec 不得小于 60 秒')
      return cmd ? Promise.reject(new Error(cmd)) : Promise.resolve(undefined)
    })
    render(<ExecPolicySection />)
    fireEvent.click(await screen.findByRole('button', { name: '保存' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/INVALID_INPUT：desktopMaxDurationSec/)
  })

  it('shows the desktop.json fallback warning when the file is corrupt', async () => {
    invokeMock.mockImplementation(bothMocks({
      desktop: desktopOk({ warning: '/d.json 无法解析：expected value，已回落默认值' }),
    }))
    render(<ExecPolicySection />)
    expect(await screen.findByText(/无法读取/)).toBeInTheDocument()
    expect(screen.getByText(/已回落默认值/)).toBeInTheDocument()
    expect((screen.getByLabelText('桌面端派发时长上限（秒）') as HTMLInputElement).value).toBe('7200')
  })
})


describe('F-TERM-188：派发策略白名单含 claude', () => {
  it('HARNESS_IDS 勾选项含 claude——存量 policy.json（pi/omp/opencode）在设置页可勾回 claude', async () => {
    // 存量文件形态：harnesses 不含 claude（不自动改写），界面必须提供勾选
    invokeMock.mockImplementation(bothMocks({
      policy: ok({ policy: { ...defaults, harnesses: ['pi', 'omp', 'opencode'] } }),
    }))
    render(<ExecPolicySection />)
    await waitFor(() => {
      const group = screen.getByRole('group', { name: '允许的 harness' })
      const labels = [...group.querySelectorAll('label')].map(l => l.textContent)
      expect(labels).toContain('claude')
    })
    // 勾选 claude → harnesses 数组带上 claude（可保存）
    const claudeLabel = [...screen.getByRole('group', { name: '允许的 harness' }).querySelectorAll('label')]
      .find(l => l.textContent === 'claude')!
    fireEvent.click(claudeLabel.querySelector('input')!)
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /保存/ })).toBeEnabled()
    })
  })
})
