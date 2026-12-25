import { signal, Storage } from 'nsh'

// Each accent has a pale selection fill and a brighter counterpart for dark surfaces.
export const themes = [
  { id: 'iris', name: '鸢尾紫', accent: '#6353df', tint: '#eeecff', bright: '#b7adff', selected: '#413b69' },
  { id: 'blue', name: '海洋蓝', accent: '#2062ce', tint: '#e4efff', bright: '#8fc2ff', selected: '#26466e' },
  { id: 'teal', name: '松石青', accent: '#07776f', tint: '#dff3ed', bright: '#76e2c3', selected: '#214c4d' },
  {
    id: 'forest',
    name: '森林绿',
    accent: '#427533',
    tint: '#e8f3e4',
    bright: '#a9de94',
    selected: '#334e3c',
  },
  { id: 'clay', name: '陶土橙', accent: '#b64c1d', tint: '#fcece3', bright: '#ffb78f', selected: '#604034' },
  { id: 'rose', name: '玫瑰红', accent: '#b93669', tint: '#fce8f0', bright: '#ffa7cc', selected: '#5e354e' },
  {
    id: 'graphite',
    name: '石墨灰',
    accent: '#384355',
    tint: '#e6eaf1',
    bright: '#d5dce8',
    selected: '#404e60',
  },
] as const

type Theme = (typeof themes)[number]
const key = 'desktop.accent'
const initial = themes.find((t) => t.id === 'teal')!
export const theme = signal<Theme>(initial)
export const themeWarning = signal('')
let revision = 0

export async function restoreTheme() {
  const token = revision
  try {
    const id = await Storage.getItem(key)
    if (token === revision) theme.set(themes.find((t) => t.id === id) ?? initial)
  } catch {
    if (token === revision) themeWarning.set('无法读取配色，已使用默认主色。')
  }
}

export async function selectTheme(next: Theme) {
  const token = ++revision
  theme.set(next)
  themeWarning.set('')
  try {
    await Storage.setItem(key, next.id)
  } catch {
    if (token === revision) themeWarning.set('主色仅本次生效，点选颜色可重试保存。')
  }
}
