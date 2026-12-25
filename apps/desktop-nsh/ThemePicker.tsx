import { Text, View } from 'nsh'
import { Icon } from './Icon'
import { selectTheme, theme, themes, themeWarning } from './theme'
import { caption, ink, row, rule, wrap } from './ui'

export function ThemePicker(p: { compact?: boolean }) {
  const compact = p.compact
  return (
    <View style={{ gap: 8 }}>
      <View style={{ ...row, paddingHorizontal: compact ? 5 : 0 }}>
        <Text style={{ fontSize: compact ? 12 : 16, fontWeight: 600, color: compact ? '#afbed0' : ink }}>
          主色调
        </Text>
        {compact ? (
          <Text style={{ ...caption, color: theme().bright, flex: 1, textAlign: 'right' }}>
            {theme().name}
          </Text>
        ) : (
          <Text style={caption}>即选即存，适用于本机所有 NSH 工作区</Text>
        )}
      </View>
      <View style={compact ? { ...row, gap: 0 } : wrap}>
        {themes.map((t) => (
          <View
            role="button"
            testID={(compact ? 'quick-theme-' : 'theme-') + t.id}
            accessibilityLabel={t.name}
            accessibilityState={{ selected: theme().id === t.id }}
            tooltip={t.name}
            onPress={() => void selectTheme(t)}
            style={{
              ...row,
              justifyContent: 'center',
              cursor: 'pointer',
              height: compact ? 29 : 36,
              ...(compact ? { flex: 1 } : { paddingHorizontal: 12 }),
              borderRadius: 8,
              borderWidth: compact ? 0 : 1,
              borderColor: theme().id === t.id ? t.accent : rule,
              backgroundColor: compact ? '#192735' : theme().id === t.id ? t.tint : '#ffffff',
            }}
            hoverStyle={compact ? { backgroundColor: '#364959' } : { borderColor: t.accent }}
          >
            <View
              style={{
                width: compact ? 18 : 19,
                height: compact ? 18 : 19,
                borderRadius: 10,
                alignItems: 'center',
                justifyContent: 'center',
                backgroundColor: t.accent,
                borderWidth: compact ? 1 : 0,
                borderColor: theme().id === t.id ? '#ffffff' : t.bright,
              }}
            >
              {theme().id === t.id && <Icon name="check" color="#ffffff" size={14} />}
            </View>
            {!compact && (
              <Text style={{ fontSize: 13, fontWeight: 600, color: theme().id === t.id ? t.accent : ink }}>
                {t.name}
              </Text>
            )}
          </View>
        ))}
      </View>
      {compact && !!themeWarning() && (
        <Text role="alert" style={{ ...caption, color: '#ffce94' }}>
          {themeWarning()}
        </Text>
      )}
    </View>
  )
}
