import { readFileSync } from 'node:fs'
import { Context } from '@deepseek-ai/cordis'
import { describe, expect, it, vi } from 'vitest'
import * as client from '../src/client/index.ts'

describe('client service injection', () => {
  it.each([
    { hasSettings: false, layout: 'absent' },
    { hasSettings: true, layout: 'partial' },
    { hasSettings: true, layout: 'native' },
  ])('activates and disposes independent slots with $layout details and settings=$hasSettings', async ({ hasSettings, layout }) => {
    const root = new Context()
    interface Slot {
      name: string
      id?: string
      inject?: () => {
        select: (id: string, session: string, scope: string) => Promise<void>
        closeDoc: () => void
      }
    }
    const slots = new Map<string, Slot>()
    const find = (name: string) => Array.from(slots.values()).find(entry => entry.name === name)
    const openDetails = vi.fn()
    const closeDetails = vi.fn()
    const call = vi.fn(async () => ({
      ok: true,
      value: { node: { id: 'TICKET-0001', title: 'example' }, scope: 'global' },
    }))
    const close = vi.fn()
    const bind = vi.fn(() => ({ getSnapshot: () => ({ value: {} }) }))
    vi.stubGlobal('EventSource', class {
      close = close
    })
    try {
      await root.plugin(ctx => {
        ctx.provide('connection', { rpc: { call } } as never)
        ctx.provide('locale', { register() {}, bind: () => () => '' } as never)
        ctx.provide('layout', (layout === 'absent' ? {} : layout === 'partial'
          ? { openDetails } : { openDetails, closeDetails }) as never)
        ctx.provide('inputTriggers', { registerSource() {} } as never)
        ctx.provide('slots', {
          inject(_name: string, register: () => () => void) { return register() },
          register(entry: Slot) {
            const key = entry.name + '/' + (entry.id ?? '')
            slots.set(key, entry)
            return () => { slots.delete(key) }
          },
        } as never)
        if (hasSettings) ctx.provide('settingsScope', { bind } as never)
      })
      const plugin = await root.plugin({ inject: client.inject, apply: ctx => client.apply(ctx as never) })
      const drawer = slots.get('shell.overlay/omt-drawer')!
      expect(drawer).toBeDefined()
      expect(slots.has('shell.overlay/omt-float')).toBe(true)
      expect(find('sidebar.footer.action')).toBeDefined()
      expect(find('conversation.chat.turnTail')?.id).toBeTruthy()
      expect(!!find('settings.section')).toBe(hasSettings)
      const native = layout === 'native'
      const docKey = native ? 'details/' : 'shell.overlay/omt-doc'
      expect(slots.has(docKey)).toBe(false)
      await drawer.inject!().select('TICKET-0001', 'sessionA', 'global')
      expect(call).toHaveBeenCalledWith('/api', 'omt', {
        endpoint: 'get', payload: { sessionId: 'sessionA', id: 'TICKET-0001', scope: 'global' },
      }, undefined)
      expect(slots.has(docKey)).toBe(true)
      expect(slots.has(native ? 'shell.overlay/omt-doc' : 'details/')).toBe(false)
      expect(openDetails).toHaveBeenCalledTimes(native ? 1 : 0)
      slots.get(docKey)!.inject!().closeDoc()
      expect(slots.has(docKey)).toBe(false)
      expect(closeDetails).toHaveBeenCalledTimes(native ? 1 : 0)
      expect(slots.get('shell.overlay/omt-drawer')).toBe(drawer)
      await drawer.inject!().select('TICKET-0001', 'sessionA', 'global')
      expect(bind).toHaveBeenCalledTimes(hasSettings ? 1 : 0)
      await plugin.dispose()
      expect(slots.has(docKey)).toBe(false)
      expect(close).toHaveBeenCalledTimes(1)
    } finally {
      await root.fiber.dispose()
      vi.unstubAllGlobals()
    }
  })

  it('gives the settings section a locale-backed nav label', () => {
    const source = readFileSync(new URL('../src/client/index.ts', import.meta.url), 'utf8')
    expect(source).toContain("label: () => ctx.locale.bind(NS)('settings.nav')")
  })

  it('binds the prompt settings namespace as a spec object', () => {
    const source = readFileSync(new URL('../src/client/index.ts', import.meta.url), 'utf8')
    expect(source).toContain('bind({ namespace: OMT_PROMPT_SETTINGS_NS })')
    expect(source).not.toContain("bind('oh-my-ticket-prompt')")
  })

  it('persists prompt fields in one atomic settings mutation', () => {
    const source = readFileSync(new URL('../src/client/index.ts', import.meta.url), 'utf8')
    expect(source).toContain('await promptSettings.mutate(ops)')
    expect(source).not.toContain("promptSettings.set('extraPrompt'")
    expect(source).not.toContain("promptSettings.set('boundSkillNames'")
  })
})
