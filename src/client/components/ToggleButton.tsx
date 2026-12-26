/**
 * ToggleButton: the drawer on/off control, registered in both
 * conversation.session.header.actions and sidebar.footer.action.
 */
import type { Selector } from './Drawer.tsx'
import type { Translate } from '../locales.ts'
import css from './ToggleButton.module.css'

export interface ToggleButtonProps {
  /** Present on session-scope seats (header actions); absent at root (sidebar footer). */
  readonly sessionId?: string
  readonly useDrawerOpen: Selector<boolean>
  readonly toggleDrawer: (sessionId?: string) => void
  /** Framework-injected translate seat (registration declares locale: NS). */
  readonly t: Translate
}

export function ToggleButton(props: ToggleButtonProps) {
  const open = props.useDrawerOpen(snapshot => snapshot)
  return (
    <button
      type="button"
      className={css.toggle}
      data-open={open || undefined}
      onClick={() => props.toggleDrawer(props.sessionId)}
      title={open ? props.t('toggle.collapse') : props.t('toggle.expand')}
    >
      OMT
    </button>
  )
}
