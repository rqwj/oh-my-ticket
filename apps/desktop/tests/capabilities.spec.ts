/**
 * F-TERM-152：前端用到的 dialog 插件函数必须在 capability 里放行——单测
 * mock 掉了 `@tauri-apps/plugin-dialog`，缺权限只会在真实应用里静默失败
 *（ask() 被拒 → 停止主 agent 的询问框从未弹出）。
 */
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'

const root = join(__dirname, '..')
const PERMISSION_OF: Record<string, string> = {
  open: 'dialog:allow-open',
  save: 'dialog:allow-save',
  ask: 'dialog:allow-message',
  confirm: 'dialog:allow-message',
  message: 'dialog:allow-message',
}

function sourceFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap(entry =>
    entry.isDirectory()
      ? sourceFiles(join(dir, entry.name))
      : /\.tsx?$/.test(entry.name) ? [join(dir, entry.name)] : [],
  )
}

describe('dialog capability', () => {
  it('每个用到的 dialog 函数都有对应权限', () => {
    const capability = JSON.parse(readFileSync(join(root, 'src-tauri/capabilities/default.json'), 'utf8'))
    const granted = new Set<string>(capability.permissions)
    const used = new Set<string>()
    for (const file of sourceFiles(join(root, 'src'))) {
      const text = readFileSync(file, 'utf8')
      for (const match of text.matchAll(/import\s*\{([^}]*)\}\s*from\s*'@tauri-apps\/plugin-dialog'/g)) {
        for (const name of match[1].split(',')) {
          const imported = name.trim().split(/\s+as\s+/)[0]
          if (imported) used.add(imported)
        }
      }
    }
    expect(used.size).toBeGreaterThan(0)
    for (const name of used) {
      expect(PERMISSION_OF[name], `未知的 dialog 函数 ${name}`).toBeDefined()
      expect(granted.has(PERMISSION_OF[name]), `${name} 需要 ${PERMISSION_OF[name]}`).toBe(true)
    }
  })
})
