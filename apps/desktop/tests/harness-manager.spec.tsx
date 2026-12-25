/**
 * U7 (R-A) 设置页 Harnesses 管理面测试：启用/禁用投影、禁用语义（存活
 * Agent 仅挡新派发）、env 保留键/空键前端拒绝（不发起 invoke）、Manual
 * path 必配提示与保存。Bridge 层 mock 沿 settings-install.spec 边界
 * （tauri invoke / dialog / app-version）。
 */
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

import { SettingsPanel } from '../src/SettingsPanel'

/** harness_list 单条投影 fixture（Rust harness_entry 键位契约 + U7 回显字段）。 */
const harnessWire = (over: Record<string, unknown> = {}) => ({
  id: 'omp',
  label: 'OMP (oh-my-pi)',
  installed: false,
  detectedPath: null,
  detectedVersion: null,
  enabled: false,
  binarySource: 'detected',
  manualPath: null,
  state: 'notDetected',
  unattendedFlag: ['--yolo'],
  extraArgs: [],
  env: {},
  ...over,
})

/** agents_list 条目 fixture（R-E wire 契约）。 */
const agentWire = (over: Record<string, unknown> = {}) => ({
  id: 'agent-1',
  displayName: 'Agent 1',
  title: null,
  harness: 'omp',
  status: 'running',
  attachment: 'live',
  lastExecId: 'exec-1',
  lastSessionId: null,
  execs: [],
  ...over,
})

const baseProps = {
  homes: [{ homeId: 'h1', name: 'demo', kind: 'workspace', path: '/tmp/demo/.omt' }] as never[],
  legacyDshByHome: {} as Record<string, boolean>,
  activeHome: null,
}

/** 设置页默认 tab 是「通用」：先点进 Harnesses 内层 tab 再断言。 */
const openHarnessesTab = async () => {
  await waitFor(() => screen.getByText('Harnesses'))
  screen.getByText('Harnesses').click()
  // 详情头也渲染 label——取首个（DOM 序 = 左列 nav 行）
  await waitFor(() => expect(screen.getAllByText('OMP (oh-my-pi)').length).toBeGreaterThan(0))
}

/** 左列 nav 行（label 文本在 nav 与详情头各出现一次，取首个点击选中）。 */
const navRow = (label: string) => screen.getAllByText(label)[0]

beforeEach(() => {
  invokeMock.mockReset()
  openMock.mockReset()
  askMock.mockReset()
})

describe('SettingsPanel Harnesses 终端登录 (F-ACC-13)', () => {
  it('点击「终端登录」→ harness_open_login 携 providerId，成功后给出引导文案', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'harness_list')
        return { harnesses: [harnessWire({ id: 'omp', state: 'ready', installed: true })] }
      if (cmd === 'harness_open_login') return { opened: true, program: '/opt/homebrew/bin/omp' }
      return {}
    })
    render(<SettingsPanel {...baseProps} />)
    await openHarnessesTab()
    fireEvent.click(screen.getByRole('button', { name: '在 Terminal 中登录 OMP (oh-my-pi)' }))
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('harness_open_login', { harness: 'omp' }),
    )
    await waitFor(() => expect(screen.getByText(/已在 Terminal 中启动/)).toBeTruthy())
  })

  it('打开失败（binary 缺失）→ 错误横幅呈现后端可读文案', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'harness_list') return { harnesses: [harnessWire({ id: 'omp' })] }
      if (cmd === 'harness_open_login') throw 'PATH 上未找到 omp，请先安装或在设置中手动指定'
      return {}
    })
    render(<SettingsPanel {...baseProps} />)
    await openHarnessesTab()
    fireEvent.click(screen.getByRole('button', { name: '在 Terminal 中登录 OMP (oh-my-pi)' }))
    await waitFor(() => expect(screen.getByText(/PATH 上未找到 omp/)).toBeTruthy())
  })
})

describe('SettingsPanel Harnesses 管理面 (U7)', () => {
  it('启用开关 → harness_config_set 以 enabled 调用，返回的最新投影被渲染', async () => {
    const off = harnessWire({})
    const on = harnessWire({
      enabled: true,
      installed: true,
      detectedPath: '/opt/homebrew/bin/omp',
      detectedVersion: '1.2.4',
      state: 'ready',
    })
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'daemon_status') return { running: true, pid: 1, generation: 1, endpoint: 'x', spawned_by_us: false }
      if (cmd === 'omt_call') throw new Error('FORBIDDEN')
      if (cmd === 'harness_list') return { harnesses: [off] }
      if (cmd === 'harness_config_set') {
        expect(args).toMatchObject({
          harness: 'omp',
          config: { enabled: true, binary: { kind: 'detected' }, extraArgs: [], env: {} },
        })
        return on
      }
      throw new Error(`unexpected command: ${cmd}`)
    })
    render(<SettingsPanel {...baseProps} />)
    await openHarnessesTab()
    const switchControl = screen.getByRole('switch', { name: '启用 OMP (oh-my-pi)' })
    expect(switchControl.getAttribute('aria-checked')).toBe('false')
    switchControl.click()
    // 返回的最新投影被渲染：探测版本回显 + 状态徽章 + 开关态
    await waitFor(() => expect(screen.getByText('1.2.4')).toBeTruthy())
    await waitFor(() =>
      expect(screen.getByRole('switch', { name: '启用 OMP (oh-my-pi)' }).getAttribute('aria-checked')).toBe('true'),
    )
    // 左列与详情头各渲染一枚状态徽章
    await waitFor(() => expect(screen.getAllByText('就绪').length).toBeGreaterThan(0))
  })

  it('禁用且有存活 Agent → 显示「N 个运行中 Agent…仅阻止新派发」并引导去 Agents 面板', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'daemon_status') return { running: true, pid: 1, generation: 1, endpoint: 'x', spawned_by_us: false }
      if (cmd === 'omt_call') throw new Error('FORBIDDEN')
      if (cmd === 'harness_list') return { harnesses: [harnessWire({ id: 'opencode', label: 'OpenCode' }), harnessWire({})] }
      if (cmd === 'agents_list') return { agents: [agentWire({ status: 'running' }), agentWire({ id: 'agent-2', status: 'starting' })], agentSeq: 2, parseFailed: false }
      throw new Error(`unexpected command: ${cmd}`)
    })
    render(<SettingsPanel {...baseProps} />)
    await openHarnessesTab()
    // 默认选中首个类型（opencode，无存活 Agent）；选中 omp 才能看到禁用语义提示
    navRow('OMP (oh-my-pi)').click()
    await waitFor(() => expect(screen.getByText(/2 个运行中 Agent/)).toBeTruthy())
    expect(screen.getByText(/2 个运行中 Agent/).textContent).toContain('终止请前往 Agents 面板')
  })

  it.each(['PATH', 'OMT_EXEC_ID', 'OMT_MASTER_EXEC', 'OMT_CODEX_REMOTE_TOKEN'])('env 保留键 %s → 前端拒绝保存（不发起 invoke）+ 可读错误', async key => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'daemon_status') return { running: true, pid: 1, generation: 1, endpoint: 'x', spawned_by_us: false }
      if (cmd === 'omt_call') throw new Error('FORBIDDEN')
      if (cmd === 'harness_list') return { harnesses: [harnessWire({ state: 'ready', installed: true, enabled: true })] }
      throw new Error(`unexpected command: ${cmd}`)
    })
    render(<SettingsPanel {...baseProps} />)
    await openHarnessesTab()
    screen.getByText('＋ 添加变量').click()
    await waitFor(() => screen.getByLabelText('环境变量名 1'))
    fireEvent.change(screen.getByLabelText('环境变量名 1'), { target: { value: key } })
    fireEvent.change(screen.getByLabelText('环境变量值 1'), { target: { value: '/evil' } })
    screen.getByText('保存').click()
    await waitFor(() => expect(screen.getByText(/保留键/)).toBeTruthy())
    expect(invokeMock.mock.calls.some(c => c[0] === 'harness_config_set')).toBe(false)
  })

  it('env 空键 → 前端拒绝保存（不发起 invoke）+ 可读错误', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'daemon_status') return { running: true, pid: 1, generation: 1, endpoint: 'x', spawned_by_us: false }
      if (cmd === 'omt_call') throw new Error('FORBIDDEN')
      if (cmd === 'harness_list') return { harnesses: [harnessWire({ state: 'ready', installed: true, enabled: true })] }
      throw new Error(`unexpected command: ${cmd}`)
    })
    render(<SettingsPanel {...baseProps} />)
    await openHarnessesTab()
    screen.getByText('＋ 添加变量').click()
    await waitFor(() => screen.getByLabelText('环境变量值 1'))
    fireEvent.change(screen.getByLabelText('环境变量值 1'), { target: { value: '1' } })
    screen.getByText('保存').click()
    await waitFor(() => expect(screen.getByText(/环境变量名不能为空/)).toBeTruthy())
    expect(invokeMock.mock.calls.some(c => c[0] === 'harness_config_set')).toBe(false)
  })

  it('Manual path：检测不到时提示必配；填路径保存成功', async () => {
    const saved = harnessWire({
      binarySource: 'manual',
      manualPath: '/opt/tools/omp',
      installed: true,
      detectedPath: '/opt/tools/omp',
      detectedVersion: '3.0.1',
      enabled: true,
      state: 'ready',
    })
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'daemon_status') return { running: true, pid: 1, generation: 1, endpoint: 'x', spawned_by_us: false }
      if (cmd === 'omt_call') throw new Error('FORBIDDEN')
      if (cmd === 'harness_list') return { harnesses: [harnessWire({})] }
      if (cmd === 'harness_config_set') {
        expect(args).toMatchObject({
          harness: 'omp',
          config: { enabled: false, binary: { kind: 'manual', path: '/opt/tools/omp' } },
        })
        return saved
      }
      throw new Error(`unexpected command: ${cmd}`)
    })
    render(<SettingsPanel {...baseProps} />)
    await openHarnessesTab()
    // 检测不到 → Manual 模式的「必配」提示
    screen.getByText('手动指定').click()
    await waitFor(() => expect(screen.getByText(/必须手动指定/)).toBeTruthy())
    // Manual 空路径保存 → 前端镜像 Rust validate_config 拒绝，不发起 invoke
    screen.getByText('保存').click()
    await waitFor(() => expect(screen.getByText(/路径不能为空/)).toBeTruthy())
    expect(invokeMock.mock.calls.some(c => c[0] === 'harness_config_set')).toBe(false)
    // 填路径 → 保存成功，返回的最新投影被渲染（版本回显）
    fireEvent.change(screen.getByLabelText('手动 binary 路径'), { target: { value: '/opt/tools/omp' } })
    screen.getByText('保存').click()
    await waitFor(() => expect(screen.getByText('3.0.1')).toBeTruthy())
  })
})

/** C3：Codex 投影复用相同身份、能力与沙箱参数，避免继承 OMP 的放行 flag。 */
const codexWire = (over: Record<string, unknown> = {}) => harnessWire({
  id: 'codex', label: 'Codex', masterUnsupported: null,
  workerUnsupported: 'Codex worker 尚未验收', takeoverUnsupported: 'Codex 接管尚未验收',
  unattendedFlag: ['--sandbox', 'workspace-write'],
  ...over,
})

it('U17: enabled master-only harness explains worker and takeover limits', async () => {
  invokeMock.mockImplementation(async (cmd: string) => cmd === 'harness_list' ? { harnesses: [
    harnessWire(), codexWire({ enabled: true, installed: true, state: 'ready' }),
  ] } : {})
  render(<SettingsPanel {...baseProps} />)
  await openHarnessesTab()
  fireEvent.click(navRow('Codex'))
  expect(screen.getByText('Codex worker 尚未验收')).toBeTruthy()
  expect(screen.getByText('Codex 接管尚未验收')).toBeTruthy()
  expect(screen.queryByText('已启用——可被派发；开关即时保存。')).toBeNull()
})

it('C3: missing Codex stays not ready while settings can enable and configure it alongside ready harnesses', async () => {
  const codex = codexWire()
  invokeMock.mockImplementation(async (cmd: string, args?: { harness?: string; config?: Record<string, unknown> }) => {
    if (cmd === 'harness_list') return { harnesses: [harnessWire({ enabled: true, installed: true, state: 'ready' }), codex] }
    if (cmd === 'harness_config_set') return {
      ...codex,
      enabled: args!.config!.enabled,
      env: args!.config!.env,
    }
    return {}
  })
  render(<SettingsPanel {...baseProps} />)
  await openHarnessesTab()
  expect(navRow('OMP (oh-my-pi)').closest('button')?.textContent).toContain('就绪')
  expect(navRow('Codex').closest('button')?.textContent).toContain('未检测到')
  fireEvent.click(navRow('Codex'))
  fireEvent.click(screen.getByRole('switch', { name: '启用 Codex' }))
  await waitFor(() => expect(screen.getByRole('switch', { name: '启用 Codex' }).getAttribute('aria-checked')).toBe('true'))
  fireEvent.click(screen.getByText('＋ 添加变量'))
  fireEvent.change(screen.getByLabelText('环境变量名 1'), { target: { value: 'CODEX_HOME' } })
  fireEvent.change(screen.getByLabelText('环境变量值 1'), { target: { value: '/tmp/c3-isolated-codex' } })
  fireEvent.click(screen.getByText('保存'))
  await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('harness_config_set', {
    harness: 'codex', config: { enabled: true, binary: { kind: 'detected' }, extraArgs: [], env: { CODEX_HOME: '/tmp/c3-isolated-codex' } },
  }))
  expect(navRow('Codex').closest('button')?.textContent).toContain('未检测到')
  expect(navRow('OMP (oh-my-pi)').closest('button')?.textContent).toContain('就绪')
})
