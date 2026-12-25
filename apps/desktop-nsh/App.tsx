import { cleanup, mount } from 'nsh'
import { Window } from 'nsh/desktop'
import { createBridge } from './bridge'
import { Desktop } from './Desktop'

function App() {
  const bridge = createBridge()
  cleanup(bridge.disconnect)
  return <Desktop call={bridge.call} />
}

mount(() => (
  <Window
    id="main"
    title="Oh My Ticket · NSH"
    defaultSize={{ width: 1230, height: 790 }}
    minSize={{ width: 1030, height: 620 }}
    restoreBounds
  >
    {App}
  </Window>
))
