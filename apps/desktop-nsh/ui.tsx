import { Text, View, type Signal } from 'nsh'
import { Input } from 'nsh/base'
import { theme } from './theme'

export const ink = '#192635'
export const muted = '#687789'
export const rule = '#e1e7ed'
export const row = { flexDirection: 'row', alignItems: 'center', gap: 8 } as const
export const wrap = { ...row, flexWrap: 'wrap' } as const
export const caption = { color: muted, fontSize: 12, fontWeight: 500 } as const
export const title = { color: ink, fontSize: 23, fontWeight: 700 } as const
export const mono = { ...caption, fontFamily: 'Menlo, monospace' }
export const panel = { flex: 1, padding: 25, gap: 16 } as const
export const sub = { backgroundColor: '#f7f9fb', borderRightWidth: 1, borderColor: rule } as const

export function Button(p: {
  label: string
  on: () => void
  primary?: boolean
  active?: boolean
  danger?: boolean
  disabled?: boolean
  id?: string
}) {
  return (
    <View
      role="button"
      testID={p.id}
      accessibilityLabel={p.label}
      onPress={p.on}
      disabled={p.disabled}
      style={{
        backgroundColor: p.primary ? theme().accent : p.active ? theme().tint : '#ffffff',
        paddingHorizontal: 11,
        height: 31,
        justifyContent: 'center',
        alignItems: 'center',
        borderRadius: 7,
        borderColor: p.primary ? theme().accent : p.active ? theme().bright : rule,
        borderWidth: 1,
        cursor: 'pointer',
      }}
      hoverStyle={{ borderColor: theme().accent }}
      activeStyle={{ opacity: 0.65 }}
      disabledStyle={{ opacity: p.active ? 1 : 0.42 }}
    >
      <Text
        style={{
          fontWeight: 600,
          fontSize: 13,
          color: p.primary ? '#ffffff' : p.danger ? '#b43939' : p.active ? theme().accent : ink,
        }}
      >
        {p.label}
      </Text>
    </View>
  )
}
export function Field(p: {
  id: string
  value: Signal<string>
  hint: string
  multi?: boolean
  submit?: () => void
}) {
  return (
    <Input
      testID={p.id}
      accessibilityLabel={p.hint}
      placeholder={p.hint}
      multiline={p.multi}
      value={p.value()}
      onChange={(e) => p.value.set(e.value)}
      autoCorrect={false}
      onSubmit={() => p.submit?.()}
      style={{
        color: ink,
        fontSize: 14,
        backgroundColor: '#ffffff',
        height: p.multi ? 230 : 37,
        borderRadius: 8,
        borderWidth: 1,
        borderColor: '#d6dfe7',
        paddingHorizontal: 11,
        paddingVertical: 8,
      }}
      focusStyle={{ borderColor: theme().accent }}
    />
  )
}

export function Empty(p: { label: string; hint?: string }) {
  return (
    <View style={{ flex: 1, justifyContent: 'center', alignItems: 'center', padding: 25, gap: 9 }}>
      <Text style={{ fontSize: 17, fontWeight: 600, color: ink }}>{p.label}</Text>
      {p.hint && <Text style={{ ...caption, textAlign: 'center' }}>{p.hint}</Text>}
    </View>
  )
}
