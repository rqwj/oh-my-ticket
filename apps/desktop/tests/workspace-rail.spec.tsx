/**
 * U1 工作区图标栏测试（KTD14 / R1–R3、R5、R7、R8）：首次迁移、点击切换
 * （懒声明 + homeId 轮换回写）、同缩写异色、路径失效置灰、声明配额失败、
 * 底部 ⚙ 全局设置、localStorage 抛错降级。Bridge 层 mock 在 tauri invoke
 * 边界（同 app-layout.spec 的工厂形态）。U1 返工（§64）：F-TERM-2..7 的
 * 回归测试与 P3 顺带项（aria、空态文案、对齐 effect）。
 */
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'

afterEach(() => {
  cleanup()
  // 不用 vi.restoreAllMocks——它会把模块级 mock 工厂（event listen 等）的
  // 实现一并抹掉；用例内的 spy 自行 mockRestore
})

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
vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(),
  ask: vi.fn(),
}))

const STORED_KEY = 'omt-desktop-workspaces'
const homeA = { homeId: 'h_a', kind: 'workspace', path: '/tmp/ws1/.omt' }
const homeB = { homeId: 'h_b', kind: 'workspace', path: '/tmp/ws2/.omt' }

/** App boot 所需的最小 daemon 环境；各用例按需覆盖个别命令。 */
function mockDaemon(homes: Array<{ homeId: string; kind: string; path: string }>, known: unknown[] = []) {
  invokeMock.mockReset()
  invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
    if (cmd === 'daemon_homes') return Promise.resolve({ homes, homeDir: '/Users/test' })
    if (cmd === 'daemon_reconnect') return Promise.resolve({})
    if (cmd === 'omt_call' && args?.method === 'home/list-known') return Promise.resolve({ homes: known })
    return Promise.resolve({})
  })
}

const railIcons = () => [...document.querySelectorAll<HTMLButtonElement>('.rail-icon')]

beforeEach(() => window.localStorage.clear())

describe('U1 首次迁移（KTD14）', () => {
  it('localStorage 为空：daemon 两个 home + known-homes 另一个 open 条目 → 3 个图标，顺序一致并落盘', async () => {
    mockDaemon(
      [homeA, homeB],
      [
        // 同一个 home 的规范路径 + 一个额外的 open 条目
        { path: '/private/tmp/ws1/.omt', name: '.omt', kind: 'workspace', open: true, missing: false, lastHomeId: 'h_a' },
        { path: '/tmp/ws3/.omt', name: '.omt', kind: 'workspace', open: true, missing: false, lastHomeId: 'h_c' },
      ],
    )
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(3))
    expect(railIcons().map(b => b.title)).toEqual(['ws1（/tmp）', 'ws2（/tmp）', 'ws3（/tmp）'])
    expect(railIcons().map(b => within(b).getByText('ws'))).toHaveLength(3) // 缩写 = 显示名前两字符
    expect(railIcons()[0].className).toContain('active') // 当前工作区指示条
    // P3（§64）：图标可访问性——aria-label 全名、aria-current 标记当前项
    expect(railIcons()[0].getAttribute('aria-label')).toBe('ws1')
    expect(railIcons()[0].getAttribute('aria-current')).toBe('true')
    expect(railIcons()[1].getAttribute('aria-current')).toBeNull()
    // 迁移结果持久化（空列表语义留给用户增删）
    expect(JSON.parse(window.localStorage.getItem(STORED_KEY)!)).toEqual([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/ws2/.omt', homeId: 'h_b', name: 'ws2' },
      { path: '/tmp/ws3/.omt', homeId: 'h_c', name: 'ws3' },
    ])
  })

  it('清理已保存的路径别名并同步侧栏，同时保留共享历史 id 的其他目录', async () => {
    const global = { path: '/tmp/u19/global', homeId: 'h_global', name: 'global' }
    const alias = { ...global, path: '/private/tmp/u19/global' }
    const other = { path: '/tmp/other/global', homeId: 'h_global', name: 'other' }
    const expected = [global, other]
    window.localStorage.setItem(STORED_KEY, JSON.stringify([global, alias, other]))
    mockDaemon([{ ...global, kind: 'global' }])
    const invokeDefault = invokeMock.getMockImplementation()!
    invokeMock.mockImplementation((cmd, args) => {
      if (cmd === 'workspace_path_aliases') {
        return Promise.resolve(args.paths.includes(alias.path) ? [alias.path] : [])
      }
      return invokeDefault(cmd, args)
    })

    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons()).toHaveLength(2))
    expect(invokeMock).toHaveBeenCalledWith('workspace_path_aliases', {
      paths: [global.path, alias.path, other.path],
    })
    expect(JSON.parse(window.localStorage.getItem(STORED_KEY)!)).toEqual(expected)
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('rail_sync', { paths: expected.map(w => w.path) }),
    )
  })
})

describe('U1 点击切换（懒声明）', () => {
  it('点击未开的第二个图标：declareHome → selectHome；ticket 栏顶部显示显示名与路径；homeId 轮换回写列表', async () => {
    // 存量列表的第二项 homeId 是 known-homes 的历史值（h_b_old），声明后轮换为 h_b
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/ws2/.omt', homeId: 'h_b_old', name: 'ws2' },
    ]))
    let declared: string[] = []
    mockDaemon([homeA], [{ path: '/tmp/ws2/.omt', name: '.omt', kind: 'workspace', open: false, missing: false, lastHomeId: 'h_b_old' }])
    invokeMock.mockImplementation((cmd: string, args?: { method?: string; params?: { path?: string } }) => {
      if (cmd === 'daemon_homes') {
        // 声明成功后 home 列表带上第二项（homeId 轮换为 h_b）
        return Promise.resolve({
          homes: declared.length > 0 ? [homeA, homeB] : [homeA],
          homeDir: '/Users/test',
        })
      }
      if (cmd === 'daemon_reconnect') return Promise.resolve({})
      if (cmd === 'omt_call' && args?.method === 'home/declare') {
        declared.push(args.params?.path!)
        return Promise.resolve({})
      }
      if (cmd === 'omt_call' && args?.method === 'home/list-known') {
        return Promise.resolve({
          homes: [{ path: '/tmp/ws2/.omt', name: '.omt', kind: 'workspace', open: false, missing: false, lastHomeId: 'h_b_old' }],
        })
      }
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(2))
    expect(document.querySelector('.workspace-name')?.textContent).toBe('ws1')

    fireEvent.click(screen.getByTitle('ws2（/tmp）'))
    await waitFor(() => expect(declared).toEqual(['/tmp/ws2/.omt']))
    await waitFor(() => expect(document.querySelector('.workspace-name')?.textContent).toBe('ws2'))
    expect(document.querySelector('.workspace-path')?.textContent).toBe('/tmp/ws2')
    // homeId 轮换回写（lastHomeId 只是历史值）
    await waitFor(() =>
      expect(JSON.parse(window.localStorage.getItem(STORED_KEY)!)[1]).toEqual({
        path: '/tmp/ws2/.omt',
        homeId: 'h_b',
        name: 'ws2',
      }),
    )
  })
})

describe('U1 同缩写异色（KTD14）', () => {
  it('两个目录都叫 app：缩写相同、颜色不同、悬停提示各带上级目录', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/one/app/.omt', homeId: 'h_1', name: 'app' },
      { path: '/tmp/two/app/.omt', homeId: 'h_2', name: 'app' },
    ]))
    mockDaemon([
      { homeId: 'h_1', kind: 'workspace', path: '/tmp/one/app/.omt' },
      { homeId: 'h_2', kind: 'workspace', path: '/tmp/two/app/.omt' },
    ])
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(2))
    const [one, two] = railIcons()
    expect(within(one).getByText('ap')).toBeTruthy()
    expect(within(two).getByText('ap')).toBeTruthy()
    expect(one.title).toBe('app（/tmp/one）')
    expect(two.title).toBe('app（/tmp/two）')
    expect(one.style.background).not.toBe(two.style.background) // 路径哈希色
  })
})

describe('U1 路径失效（KTD14）', () => {
  it('known-homes 标记 missing：图标置灰带警告；点击显示原因，不清空当前选中、不声明', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/ws2/.omt', homeId: 'h_b_old', name: 'ws2' },
    ]))
    mockDaemon([homeA], [{ path: '/tmp/ws2/.omt', name: '.omt', kind: 'workspace', open: false, missing: true, lastHomeId: 'h_b_old' }])
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(2))
    const missing = railIcons()[1]
    expect(missing.className).toContain('missing')
    expect(within(missing).getByText('⚠')).toBeTruthy()

    fireEvent.click(missing)
    await waitFor(() => expect(screen.getByText(/目录已不存在/)).toBeTruthy())
    // 不清空当前选中、不发起声明
    expect(document.querySelector('.workspace-name')?.textContent).toBe('ws1')
    expect(invokeMock.mock.calls.some(c => c[0] === 'omt_call' && (c[1] as { method?: string }).method === 'home/declare')).toBe(false)
  })
})

describe('F-TERM-12 移动过的项目', () => {
  it('旧路径 missing、新路径同 homeId：新路径图标不置灰，点击声明新路径', async () => {
    // homeId 存在 home 自己的库里，移动后不变；known-homes 的旧路径条目
    // 永久 missing 且排在前面——按 homeId 命中就判失效会让新路径永远打不开
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/ws2-moved/.omt', homeId: 'h_b', name: 'ws2-moved' },
    ]))
    const known = [
      { path: '/tmp/ws2/.omt', name: '.omt', kind: 'workspace', open: false, missing: true, lastHomeId: 'h_b' },
      { path: '/tmp/ws2-moved/.omt', name: '.omt', kind: 'workspace', open: false, missing: false, lastHomeId: 'h_b' },
    ]
    const declared: string[] = []
    mockDaemon([homeA], known)
    invokeMock.mockImplementation((cmd: string, args?: { method?: string; params?: { path?: string } }) => {
      if (cmd === 'daemon_homes') return Promise.resolve({ homes: [homeA], homeDir: '/Users/test' })
      if (cmd === 'daemon_reconnect') return Promise.resolve({})
      if (cmd === 'omt_call' && args?.method === 'home/list-known') return Promise.resolve({ homes: known })
      if (cmd === 'omt_call' && args?.method === 'home/declare') {
        declared.push(args.params?.path!)
        return Promise.resolve({ homeId: 'h_b' })
      }
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(2))
    const moved = railIcons()[1]
    expect(moved.className).not.toContain('missing')

    fireEvent.click(moved)
    await waitFor(() => expect(declared).toEqual(['/tmp/ws2-moved/.omt']))
    expect(screen.queryByText(/目录已不存在/)).toBeNull()
  })
})

describe('U1 懒声明失败（QUOTA_EXCEEDED）', () => {
  it('声明被配额拒绝：图标错误态，提示文案点名配额；当前选中不变', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/ws2/.omt', homeId: 'h_b', name: 'ws2' },
    ]))
    mockDaemon([homeA], [{ path: '/tmp/ws2/.omt', name: '.omt', kind: 'workspace', open: false, missing: false, lastHomeId: 'h_b' }])
    invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
      if (cmd === 'daemon_homes') return Promise.resolve({ homes: [homeA], homeDir: '/Users/test' })
      if (cmd === 'omt_call' && args?.method === 'home/declare') {
        return Promise.reject(new Error('QUOTA_EXCEEDED(rule=open-homes): daemon 已达 8 个上限'))
      }
      if (cmd === 'omt_call' && args?.method === 'home/list-known') {
        return Promise.resolve({ homes: [{ path: '/tmp/ws2/.omt', name: '.omt', kind: 'workspace', open: false, missing: false, lastHomeId: 'h_b' }] })
      }
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(2))
    fireEvent.click(screen.getByTitle('ws2（/tmp）'))
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('配额'))
    expect(railIcons()[1].className).toContain('error')
    expect(document.querySelector('.workspace-name')?.textContent).toBe('ws1')
    // 提示可关闭
    fireEvent.click(screen.getByRole('button', { name: '关闭工作区提示' }))
    await waitFor(() => expect(document.querySelector('.workspace-error-banner')).toBeNull())
  })
})

describe('U1 全局设置（R8）', () => {
  it('底部 ⚙：内容区显示 Daemon/DSH 集成/Harnesses/派发策略，没有 Workspaces 列表', async () => {
    mockDaemon([homeA])
    invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
      if (cmd === 'daemon_homes') return Promise.resolve({ homes: [homeA], homeDir: '/Users/test' })
      if (cmd === 'daemon_status') {
        return Promise.resolve({ running: true, pid: 42, generation: 3, endpoint: 'unix:///x', spawned_by_us: false })
      }
      if (cmd === 'omt_call' && args?.method === 'home/list-known') return Promise.resolve({ homes: [] })
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(1))
    fireEvent.click(screen.getByTitle('全局设置'))
    await waitFor(() => expect(screen.getByText('Daemon')).toBeTruthy())
    expect(screen.getByText('DSH 集成')).toBeTruthy()
    expect(screen.getByText('Harnesses')).toBeTruthy()
    expect(screen.getByText('派发策略')).toBeTruthy()
    expect(screen.queryByText('Workspaces')).toBeNull()
    expect(screen.queryByText('已知未开')).toBeNull()
  })
})

describe('U1 localStorage 抛错降级（F-TERM-2）', () => {
  it('所有 key 的 getItem 都抛错（Storage.prototype spy）：图标栏退回 daemon 的 homes，页面照常渲染', async () => {
    // jsdom 下 spy localStorage 实例不生效——必须 spy Storage.prototype
    const getItemSpy = vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('SecurityError')
    })
    try {
      mockDaemon([homeA, homeB])
      const { App } = await import('../src/App')
      render(<App />)
      await waitFor(() => expect(railIcons().length).toBe(2))
      expect(railIcons().map(b => b.title)).toEqual(['ws1（/tmp）', 'ws2（/tmp）'])
      expect(document.querySelector('.tree-wrap')).toBeTruthy() // 页面照常渲染
    } finally {
      getItemSpy.mockRestore()
    }
  })
})

describe('U1 daemon 不可达时不迁移（F-TERM-3）', () => {
  it('daemon_homes 失败：不执行首次迁移、不持久化空列表；daemon 恢复（focus 重拉）后再迁移', async () => {
    invokeMock.mockReset()
    invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
      if (cmd === 'daemon_homes') return Promise.reject(new Error('connect ECONNREFUSED'))
      if (cmd === 'omt_call' && args?.method === 'home/list-known') return Promise.resolve({ homes: [] })
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(document.querySelector('.error-banner')).toBeTruthy())
    // 不得把「空列表」当成「用户清空过」落盘——否则首启 daemon 不可达
    // 会永久失去已迁移的工作区列表
    expect(window.localStorage.getItem(STORED_KEY)).toBeNull()
    // daemon 恢复：focus 重拉成功后补首次迁移
    invokeMock.mockReset()
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'daemon_homes') return Promise.resolve({ homes: [homeA], homeDir: '/Users/test' })
      return Promise.resolve({})
    })
    fireEvent(window, new Event('focus'))
    await waitFor(() => expect(railIcons().length).toBe(1))
    expect(JSON.parse(window.localStorage.getItem(STORED_KEY)!)).toEqual([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
    ])
  })
})

describe('U1 添加工作区（F-TERM-4 / F-TERM-7）', () => {
  it('经「已知未开」添加：按声明返回的 homeId 找回——daemon 回报的路径写法不同（符号链接/首个声明者）也能收录并切换', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
    ]))
    let declared = false
    invokeMock.mockReset()
    invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
      if (cmd === 'daemon_homes') {
        // 声明后 daemon 回报的路径是首次声明者的原始写法（/private 前缀），
        // 与声明的 /tmp 写法不同——按路径字符串比对会找不到
        return Promise.resolve({
          homes: declared
            ? [homeA, { homeId: 'h_b', kind: 'workspace', path: '/private/tmp/ws2/.omt' }]
            : [homeA],
          homeDir: '/Users/test',
        })
      }
      if (cmd === 'daemon_reconnect') return Promise.resolve({})
      if (cmd === 'omt_call' && args?.method === 'home/declare') {
        declared = true
        return Promise.resolve({ homeId: 'h_b', requiresRehandshake: true })
      }
      if (cmd === 'omt_call' && args?.method === 'home/list-known') {
        return Promise.resolve({
          homes: [{ path: '/tmp/ws2/.omt', name: '.omt', kind: 'workspace', open: false, missing: false, lastHomeId: 'h_b_old' }],
        })
      }
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(1))
    fireEvent.click(screen.getByTitle('添加工作区'))
    fireEvent.click(await screen.findByText('/tmp/ws2'))
    await waitFor(() => expect(railIcons().length).toBe(2))
    await waitFor(() => expect(document.querySelector('.workspace-name')?.textContent).toBe('ws2'))
    // 收录条目按声明返回的 homeId（不是路径字符串比对）
    expect(JSON.parse(window.localStorage.getItem(STORED_KEY)!)).toEqual([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/ws2/.omt', homeId: 'h_b', name: 'ws2' },
    ])
    expect(document.querySelector('.workspace-error-banner')).toBeNull()
  })
})

describe('U1 添加弹窗候选（F-TERM-5）', () => {
  it('候选 = known-homes 未收录条目 + daemon 已开但不在图标栏的 home；已在列表里的不重复显示', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/ws3/.omt', homeId: 'h_c', name: 'ws3' },
    ]))
    mockDaemon(
      [homeA, { homeId: 'h_d', kind: 'workspace', path: '/tmp/ws4/.omt' }],
      [
        { path: '/tmp/ws2/.omt', name: '.omt', kind: 'workspace', open: false, missing: false, lastHomeId: 'h_b' },
        // ws3 已在图标栏里（path/homeId 命中）——不得再显示为可添加
        { path: '/tmp/ws3/.omt', name: '.omt', kind: 'workspace', open: false, missing: false, lastHomeId: 'h_c' },
      ],
    )
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(2))
    fireEvent.click(screen.getByTitle('添加工作区'))
    await waitFor(() => expect(screen.getByText('可添加的工作区（点击即添加）')).toBeTruthy())
    // 断言限定在弹窗内（workspace 头部也会显示当前工作区的根路径）
    const dialogPanel = within(document.querySelector('.modal-panel') as HTMLElement)
    expect(dialogPanel.getByText('/tmp/ws4')).toBeTruthy() // daemon 已开、不在图标栏（如 DSH/CLI 打开）
    expect(dialogPanel.getByText('/tmp/ws2')).toBeTruthy() // known 未开、未收录
    expect(dialogPanel.queryByText('/tmp/ws1')).toBeNull() // 已在图标栏
    expect(dialogPanel.queryByText('/tmp/ws3')).toBeNull() // 已在图标栏
    // 点 daemon 已开的 ws4：声明幂等返回现有 home，收录并切换
    fireEvent.click(dialogPanel.getByText('/tmp/ws4'))
    await waitFor(() => expect(railIcons().length).toBe(3))
    await waitFor(() => expect(document.querySelector('.workspace-name')?.textContent).toBe('ws4'))
  })
})

describe('U1 选择序号守卫（F-TERM-6）', () => {
  it('先点慢的未开 B、再点快的已开 C：B 的声明完成后被丢弃，最终停在 C', async () => {
    const homeC = { homeId: 'h_c', kind: 'workspace', path: '/tmp/ws3/.omt' }
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/ws2/.omt', homeId: 'h_b', name: 'ws2' },
      { path: '/tmp/ws3/.omt', homeId: 'h_c', name: 'ws3' },
    ]))
    let declared = false
    let releaseDeclare: (() => void) | undefined
    invokeMock.mockReset()
    invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
      if (cmd === 'daemon_homes') {
        return Promise.resolve({
          homes: declared ? [homeA, homeB, homeC] : [homeA, homeC],
          homeDir: '/Users/test',
        })
      }
      if (cmd === 'daemon_reconnect') return Promise.resolve({})
      if (cmd === 'omt_call' && args?.method === 'home/declare') {
        // 慢声明：直到 releaseDeclare 才返回
        return new Promise(resolve => {
          releaseDeclare = () => {
            declared = true
            resolve({ homeId: 'h_b' })
          }
        })
      }
      if (cmd === 'omt_call' && args?.method === 'home/list-known') {
        return Promise.resolve({
          homes: [{ path: '/tmp/ws2/.omt', name: '.omt', kind: 'workspace', open: false, missing: false, lastHomeId: 'h_b' }],
        })
      }
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(3))
    expect(document.querySelector('.workspace-name')?.textContent).toBe('ws1')

    // 先点未开的 ws2（声明挂起），再点已开的 ws3（立即选中）
    fireEvent.click(screen.getByTitle('ws2（/tmp）'))
    fireEvent.click(screen.getByTitle('ws3（/tmp）'))
    await waitFor(() => expect(document.querySelector('.workspace-name')?.textContent).toBe('ws3'))

    // ws2 的声明此时才完成——过期结果必须丢弃，不得覆盖 ws3
    await act(async () => {
      releaseDeclare!()
    })
    await waitFor(() => expect(declared).toBe(true))
    expect(document.querySelector('.workspace-name')?.textContent).toBe('ws3')
    expect(railIcons()[2].className).toContain('active')
    expect(document.querySelector('.workspace-error-banner')).toBeNull()
  })
})

describe('U1 经目录选择添加（F-TERM-7）', () => {
  it('选择目录：resolveHomeFromPickedDir → 声明 → 收录并切换；取消选择不声明、弹窗保留', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
    ]))
    let declaredCount = 0
    invokeMock.mockReset()
    invokeMock.mockImplementation((cmd: string, args?: { method?: string }) => {
      if (cmd === 'daemon_homes') {
        return Promise.resolve({
          homes: declaredCount > 0
            ? [homeA, { homeId: 'h_p', kind: 'workspace', path: '/tmp/picked/.omt' }]
            : [homeA],
          homeDir: '/Users/test',
        })
      }
      if (cmd === 'daemon_reconnect') return Promise.resolve({})
      if (cmd === 'omt_call' && args?.method === 'home/declare') {
        declaredCount += 1
        return Promise.resolve({ homeId: 'h_p' })
      }
      if (cmd === 'omt_call' && args?.method === 'home/list-known') return Promise.resolve({ homes: [] })
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    const dialog = await import('@tauri-apps/plugin-dialog')
    const openDialogMock = vi.mocked(dialog.open)
    openDialogMock.mockReset()
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(1))
    fireEvent.click(screen.getByTitle('添加工作区'))

    // 取消：openDialog 返回 null → 不声明、弹窗保留
    openDialogMock.mockResolvedValueOnce(null)
    fireEvent.click(screen.getByText('＋ 选择目录…'))
    await waitFor(() => expect(openDialogMock).toHaveBeenCalledTimes(1))
    expect(invokeMock.mock.calls.some(c => c[0] === 'omt_call' && (c[1] as { method?: string }).method === 'home/declare')).toBe(false)
    expect(screen.getByText('添加工作区')).toBeTruthy() // 弹窗仍在

    // 选择 /tmp/picked（工作区根目录）→ 声明 <root>/.omt
    openDialogMock.mockResolvedValueOnce('/tmp/picked')
    fireEvent.click(screen.getByText('＋ 选择目录…'))
    await waitFor(() => expect(railIcons().length).toBe(2))
    await waitFor(() => expect(document.querySelector('.workspace-name')?.textContent).toBe('picked'))
    expect(
      invokeMock.mock.calls.some(
        c => c[0] === 'omt_call'
          && (c[1] as { method?: string; params?: { path?: string } }).method === 'home/declare'
          && (c[1] as { params?: { path?: string } }).params?.path === '/tmp/picked/.omt',
      ),
    ).toBe(true)
    expect(JSON.parse(window.localStorage.getItem(STORED_KEY)!)).toEqual([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/picked/.omt', homeId: 'h_p', name: 'picked' },
    ])
  })
})

describe('U1 对齐 effect（F-TERM-7 / P3）', () => {
  it('boot 自动选中的 home 不在列表里：不主动声明、不弹回首项（等用户点图标）', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/ws2/.omt', homeId: 'h_b', name: 'ws2' },
    ]))
    mockDaemon([{ homeId: 'h_x', kind: 'workspace', path: '/tmp/other/.omt' }])
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(document.querySelector('.workspace-name')?.textContent).toBe('other'))
    // boot 不主动开 home（KTD14）：不懒声明 list[0]
    expect(invokeMock.mock.calls.some(c => c[0] === 'omt_call' && (c[1] as { method?: string }).method === 'home/declare')).toBe(false)
    expect(railIcons().length).toBe(2)
    expect(railIcons().some(b => b.className.includes('active'))).toBe(false)
  })

  it('点击存量 homeId 已过期的图标（daemon 已按新 id 开着同一目录）：对齐 effect 按 path 回写，选中不被弹回首项', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
      { path: '/tmp/ws2/.omt', homeId: 'h_b_old', name: 'ws2' },
    ]))
    mockDaemon([homeA, { homeId: 'h_b', kind: 'workspace', path: '/tmp/ws2/.omt' }])
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(2))
    expect(document.querySelector('.workspace-name')?.textContent).toBe('ws1')
    fireEvent.click(screen.getByTitle('ws2（/tmp）'))
    await waitFor(() => expect(document.querySelector('.workspace-name')?.textContent).toBe('ws2'))
    // 轮换后的 homeId 回写列表（P3），不再被对齐 effect 弹回 ws1
    expect(JSON.parse(window.localStorage.getItem(STORED_KEY)!)[1]).toEqual({
      path: '/tmp/ws2/.omt',
      homeId: 'h_b',
      name: 'ws2',
    })
  })

  it('boot 选中的 home 与存量条目同路径但 homeId 已轮换：effect 兑底回写，图标点亮', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a_old', name: 'ws1' },
    ]))
    mockDaemon([homeA])
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(1))
    await waitFor(() => expect(railIcons()[0].className).toContain('active'))
    expect(JSON.parse(window.localStorage.getItem(STORED_KEY)!)).toEqual([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
    ])
  })
})

describe('U1 空态与悬停提示（P3）', () => {
  it('图标栏有工作区但 daemon 未开任何 home：提示去点图标，不显示「还没有打开的工作区」空态', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
    ]))
    mockDaemon([]) // daemon 一个 home 都没开
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(1))
    expect(screen.getByText('从左侧图标栏选择一个工作区')).toBeTruthy()
    expect(screen.queryByText('还没有打开的工作区')).toBeNull()
  })

  it('全局 home 悬停提示只有 ~，不是「~（~）」', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/Users/test/.omt', homeId: 'h_g', name: '~' },
    ]))
    mockDaemon([{ homeId: 'h_g', kind: 'global', path: '/Users/test/.omt' }])
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(1))
    expect(railIcons()[0].title).toBe('~')
  })
})

// ── F-TERM-113：图标栏列表 → rail.json 镜像（master 派发闸门的数据源）────

describe('F-TERM-113 图标栏列表镜像（rail_sync）', () => {
  const railCalls = () =>
    invokeMock.mock.calls.filter(c => c[0] === 'rail_sync') as Array<[string, { paths: string[] }]>
  const lastRailPaths = () => railCalls()[railCalls().length - 1]?.[1]?.paths

  it('首次迁移（localStorage 为空）即同步全部路径', async () => {
    mockDaemon([homeA, homeB], [])
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(2))
    await waitFor(() => expect(railCalls().length).toBeGreaterThan(0))
    expect(lastRailPaths()).toEqual(['/tmp/ws1/.omt', '/tmp/ws2/.omt'])
  })

  it('存量列表照常同步（存量是权威，不随 daemon 开合抖动）', async () => {
    window.localStorage.setItem(STORED_KEY, JSON.stringify([
      { path: '/tmp/ws1/.omt', homeId: 'h_a', name: 'ws1' },
    ]))
    mockDaemon([homeA, homeB], [])
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railIcons().length).toBe(1))
    await waitFor(() => expect(railCalls().length).toBeGreaterThan(0))
    expect(lastRailPaths()).toEqual(['/tmp/ws1/.omt'])
  })

  it('初始化之后的每次列表变化都重写（移除条目 → 缩减后的列表）', async () => {
    mockDaemon([homeA], [])
    const { useTreeStore } = await import('../src/store')
    const { renderHook } = await import('@testing-library/react')
    const { result } = renderHook(() => useTreeStore())
    await waitFor(() => expect(railCalls().length).toBeGreaterThan(0))
    expect(lastRailPaths()).toEqual(['/tmp/ws1/.omt'])
    const before = railCalls().length
    await act(async () => { await result.current.removeWorkspace(result.current.state.workspaces[0]) })
    await waitFor(() => {
      expect(railCalls().length).toBeGreaterThan(before)
      expect(lastRailPaths()).toEqual([])
    })
  })

  it('F-TERM-160：快速变更串行落盘——前一次写未完成时不并发，末次写入即最新列表', async () => {
    mockDaemon([homeA, homeB], [])
    const railCalls = () =>
      invokeMock.mock.calls.filter(c => c[0] === 'rail_sync') as Array<[string, { paths: string[] }]>
    // 第一次（初始化）的 rail_sync 挂起不回——后续变更不得并发写入
    //（门控用捕获标志：vi.fn 的实现运行时本次调用已入 mock.calls）
    let releaseFirst!: () => void
    let firstPending = true
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'rail_sync' && firstPending) {
        firstPending = false
        return new Promise<void>(resolve => { releaseFirst = resolve })
      }
      if (cmd === 'daemon_homes') return Promise.resolve({ homes: [homeA, homeB], homeDir: '/Users/test' })
      if (cmd === 'daemon_reconnect') return Promise.resolve({})
      return Promise.resolve({})
    })
    const { useTreeStore } = await import('../src/store')
    const { renderHook } = await import('@testing-library/react')
    const { result } = renderHook(() => useTreeStore())
    await waitFor(() => expect(railCalls().length).toBe(1))
    // 变更列表（移除一个）——挂起的首次写未完成，第二次必须排队
    await act(async () => { await result.current.removeWorkspace(result.current.state.workspaces[1]) })
    await act(async () => { await Promise.resolve(); await Promise.resolve() })
    expect(railCalls().length, '串行：首次写未完成时不得并发发出第二次').toBe(1)
    releaseFirst()
    await waitFor(() => {
      expect(railCalls().length).toBe(2)
      expect(railCalls()[1][1].paths).toEqual(['/tmp/ws1/.omt'], '末次写入是最新列表')
    })
  })

  it('F-TERM-160：同步失败上屏提示并定时重试，收敛后清除提示', async () => {
    vi.useFakeTimers()
    try {
      mockDaemon([homeA], [])
      const railCalls = () =>
        invokeMock.mock.calls.filter(c => c[0] === 'rail_sync') as Array<[string, { paths: string[] }]>
      // 序列：初始化成功 → 变更失败 → 定时重试失败 → 定时重试成功
      const outcomes = [null, 'disk full', 'still full', null]
      invokeMock.mockImplementation((cmd: string) => {
        if (cmd === 'rail_sync') {
          // vi.fn 的实现运行时本次调用已入 mock.calls——序号减一
          const nth = railCalls().length - 1
          const outcome = outcomes[Math.min(nth, outcomes.length - 1)]
          return outcome === null ? Promise.resolve({}) : Promise.reject(new Error(outcome))
        }
        if (cmd === 'daemon_homes') return Promise.resolve({ homes: [homeA], homeDir: '/Users/test' })
        if (cmd === 'daemon_reconnect') return Promise.resolve({})
        return Promise.resolve({})
      })
      const { useTreeStore } = await import('../src/store')
      const { renderHook } = await import('@testing-library/react')
      const { result } = renderHook(() => useTreeStore())
      // fake timers 下不用 waitFor（轮询定时器也被冻结）——确定性推进微任务
      const settle = async () => {
        for (let i = 0; i < 6; i++) {
          await act(async () => { await vi.advanceTimersByTimeAsync(0) })
        }
      }
      await settle()
      expect(railCalls().length, '初始化同步一次').toBe(1)
      // 列表变更 → 同步失败：全局错误横幅点名后果与去向
      //（列表变更 + 对齐 effect 的引用重写各触发一次 enqueue，都失败）
      await act(async () => { await result.current.removeWorkspace(result.current.state.workspaces[0]) })
      await settle()
      expect(result.current.state.railNotice).toContain('图标栏列表未生效')
      expect(result.current.state.railNotice).toContain('自动重试')
      // 每 5s 定时重试；失败期间提示保留，收敛后清除（F-TERM-162：粘性字段）
      for (let round = 0; result.current.state.railNotice !== null && round < 5; round++) {
        await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
        await settle()
      }
      expect(result.current.state.railNotice, '收敛后清除提示').toBeNull()
      const lastCall = railCalls()[railCalls().length - 1]
      expect(lastCall[1].paths, '收敛那次写的是最新（移除后）列表').toEqual([])
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-162：StrictMode 下失败提示仍显示（mount 重新置存活）', async () => {
    // §104 探针：alive 只在 cleanup 置 false、mount 不置回——StrictMode 的
    // mount→unmount→remount 之后永远是 false，tauri:dev 不显示提示
    const { StrictMode } = await import('react')
    mockDaemon([homeA], [])
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'rail_sync') return Promise.reject(new Error('disk full'))
      if (cmd === 'daemon_homes') return Promise.resolve({ homes: [homeA], homeDir: '/Users/test' })
      if (cmd === 'daemon_reconnect') return Promise.resolve({})
      return Promise.resolve({})
    })
    const { useTreeStore } = await import('../src/store')
    const { renderHook } = await import('@testing-library/react')
    const { result } = renderHook(() => useTreeStore(), { wrapper: StrictMode })
    await waitFor(() => expect(result.current.state.railNotice).toContain('图标栏列表'))
    // F-TERM-167：两种后果都要写清——新加的工作区派不进（误拒）、已移除
    // 的工作区仍能被派进
    expect(result.current.state.railNotice).toContain('未生效')
    expect(result.current.state.railNotice).toContain('已移除')
  })

  it('F-TERM-162：提示是粘性的——成功刷新不清、重试仍失败时回到屏上', async () => {
    vi.useFakeTimers()
    try {
      mockDaemon([homeA], [])
      let fail = true
      invokeMock.mockImplementation((cmd: string) => {
        if (cmd === 'rail_sync') return fail ? Promise.reject(new Error('disk full')) : Promise.resolve({})
        if (cmd === 'daemon_homes') return Promise.resolve({ homes: [homeA], homeDir: '/Users/test' })
        if (cmd === 'daemon_reconnect') return Promise.resolve({})
        return Promise.resolve({})
      })
      const { useTreeStore } = await import('../src/store')
      const { renderHook } = await import('@testing-library/react')
      const { result } = renderHook(() => useTreeStore())
      const settle = async () => {
        for (let i = 0; i < 6; i++) {
          await act(async () => { await vi.advanceTimersByTimeAsync(0) })
        }
      }
      await settle()
      expect(result.current.state.railNotice).toContain('图标栏列表未生效')
      // 旧实现写在普通 error：任何成功刷新（focus 的 refreshHomes 等）都会
      // 清掉它——粘性字段不得被清
      await act(async () => { await result.current.refreshHomes() })
      await settle()
      expect(result.current.state.railNotice).toContain('图标栏列表未生效')
      // 收敛一次（提示清除），随后再次失败——提示必须能**回到**屏上
      fail = false
      for (let round = 0; result.current.state.railNotice !== null && round < 5; round++) {
        await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
        await settle()
      }
      expect(result.current.state.railNotice).toBeNull()
      fail = true
      await act(async () => { await result.current.removeWorkspace(result.current.state.workspaces[0]) })
      await settle()
      expect(result.current.state.railNotice).toContain('图标栏列表未生效')
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-163：重试写最新列表——在途新写入完成后，排队的重试不得把旧列表落盘', async () => {
    // §104 探针：失败时记下的旧列表 X 在新列表 B 在途期间被定时器排到
    // B 之后；B 成功清掉失败标记，X 随后写入成功——已移除的工作区回到
    // rail.json，闸门放行。链上每一步都必须写**最新**列表。
    vi.useFakeTimers()
    try {
      mockDaemon([homeA, homeB], [])
      const railCalls = () =>
        invokeMock.mock.calls.filter(c => c[0] === 'rail_sync') as Array<[string, { paths: string[] }]>
      let call = 0
      let releaseSecond!: () => void
      invokeMock.mockImplementation((cmd: string) => {
        if (cmd === 'rail_sync') {
          call += 1
          if (call === 1) return Promise.reject(new Error('disk full')) // 初始化失败 → 旧列表进失败标记
          if (call === 2) return new Promise<void>(resolve => { releaseSecond = resolve }) // 新列表（移除后）在途
          return Promise.resolve({})
        }
        if (cmd === 'daemon_homes') return Promise.resolve({ homes: [homeA, homeB], homeDir: '/Users/test' })
        if (cmd === 'daemon_reconnect') return Promise.resolve({})
        return Promise.resolve({})
      })
      const { useTreeStore } = await import('../src/store')
      const { renderHook } = await import('@testing-library/react')
      const { result } = renderHook(() => useTreeStore())
      const settle = async () => {
        for (let i = 0; i < 6; i++) {
          await act(async () => { await vi.advanceTimersByTimeAsync(0) })
        }
      }
      await settle()
      expect(railCalls().length).toBe(1)
      // 移除 ws2 → 新列表（[]）在途挂起；期间 5s 定时器把「上次失败」排进链
      await act(async () => { await result.current.removeWorkspace(result.current.state.workspaces[1]) })
      await settle()
      expect(railCalls().length).toBe(2)
      await act(async () => { await vi.advanceTimersByTimeAsync(5000) })
      // 放行在途的新写入 → 链继续：重试那次也必须写最新列表（[]），
      // 不是失败时捕获的 [ws1, ws2]（修复前旧列表成为最终内容）
      releaseSecond()
      await settle()
      await act(async () => { await vi.advanceTimersByTimeAsync(0) })
      await settle()
      expect(railCalls().length).toBe(3)
      const last = railCalls()[railCalls().length - 1]
      expect(last[1].paths, '重试写的是最新列表（已移除 ws2）').toEqual(['/tmp/ws1/.omt'])
      expect(
        railCalls().slice(2).every(c => JSON.stringify(c[1].paths) === JSON.stringify(['/tmp/ws1/.omt'])),
        '旧列表（含 ws2）不得再被落盘',
      ).toBe(true)
    } finally {
      vi.useRealTimers()
    }
  })

  it('F-TERM-3：daemon_homes 拉取失败时不初始化 → 不写 rail_sync（不把空列表写给闸门）', async () => {
    invokeMock.mockReset()
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'daemon_homes') return Promise.reject(new Error('connect ECONNREFUSED'))
      if (cmd === 'daemon_reconnect') return Promise.resolve({})
      return Promise.resolve({})
    })
    const { App } = await import('../src/App')
    render(<App />)
    await act(async () => { await Promise.resolve(); await Promise.resolve() })
    expect(railCalls()).toHaveLength(0)
  })

  it('localStorage 损坏（storage 降级）：派生出的列表照常同步', async () => {
    // getItem 抛错 → storageBroken；daemon_homes 成功后的派生列表仍要写 rail
    const spy = vi.spyOn(window.localStorage, 'getItem')
      .mockImplementation(() => { throw new Error('quota') })
    mockDaemon([homeA], [])
    const { App } = await import('../src/App')
    render(<App />)
    await waitFor(() => expect(railCalls().length).toBeGreaterThan(0))
    expect(lastRailPaths()).toEqual(['/tmp/ws1/.omt'])
    spy.mockRestore()
  })
})
