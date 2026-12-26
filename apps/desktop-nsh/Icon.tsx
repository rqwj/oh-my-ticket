import { Canvas, Path2D } from 'nsh'

// Draw on a 24-point grid so icons stay aligned across fonts and display scales.
const paths = {
  check: 'M5 12 L10 17 L19 7',
  plus: 'M12 4 V20 M4 12 H20',
  tickets:
    'M8 5 H6 Q4 5 4 7 V20 Q4 22 6 22 H18 Q20 22 20 20 V7 Q20 5 18 5 H16 M10 2 H14 Q16 2 16 4 V6 H8 V4 Q8 2 10 2 Z M8 14 L11 17 L16 11',
  runs: 'M2 7 L12 2 L22 7 L12 12 Z M2 12 L12 17 L22 12 M2 17 L12 22 L22 17',
  agents:
    'M12 3 V7 M10 3 H14 M6 7 H18 Q21 7 21 10 V17 Q21 20 18 20 H6 Q3 20 3 17 V10 Q3 7 6 7 Z M1 12 V15 M23 12 V15 M9 12 V15 M15 12 V15',
  branch: 'M6 6 V16 M6 16 C6 10 18 15 18 8 M8.5 4 C8.5 7.4 3.5 7.4 3.5 4 C3.5 0.7 8.5 0.7 8.5 4 Z M8.5 19 C8.5 22.3 3.5 22.3 3.5 19 C3.5 15.7 8.5 15.7 8.5 19 Z M20.5 5 C20.5 8.3 15.5 8.3 15.5 5 C15.5 1.7 20.5 1.7 20.5 5 Z',
  settings:
    'M10 2 H14 L15 5 L17 6 L20 5.5 L22 9 L20 11 V13 L22 15 L20 18.5 L17 18 L15 19 L14 22 H10 L9 19 L7 18 L4 18.5 L2 15 L4 13 V11 L2 9 L4 5.5 L7 6 L9 5 Z M15.5 12 C15.5 16.7 8.5 16.7 8.5 12 C8.5 7.3 15.5 7.3 15.5 12 Z',
  right: 'M9 5 L16 12 L9 19',
  down: 'M5 9 L12 16 L19 9',
  start: 'M6 4 Q6 2 8 3 L21 11 Q22.5 12 21 13 L8 21 Q6 22 6 20 Z',
  steps: 'M4 5 H5 M4 12 H5 M4 19 H5 M10 5 H21 M10 12 H21 M10 19 H21',
  thought: 'M9 18 C9 15 5 14 5 9 C5 0 19 0 19 9 C19 14 15 15 15 18 Z M10 22 H14',
  tool: 'M21 6 L17 10 L14 9 L13 6 L17 2 C12 1 8 5 9 11 L3 17 C0 20 4 24 7 21 L13 15 C19 16 23 11 21 6 Z',
  message: 'M5 3 H19 Q22 3 22 6 V15 Q22 18 19 18 H10 L4 22 V18 Q2 17 2 15 V6 Q2 3 5 3 Z M7 9 H17 M7 13 H13',
  usage: 'M14 2 L4 14 H11 L10 22 L20 10 H13 Z',
  active: 'M2 12 H7 L10 3 L14 21 L17 12 H22',
  stop: 'M22 12 C22 25.3 2 25.3 2 12 C2 -1.3 22 -1.3 22 12 Z M9 9 H15 V15 H9 Z',
  alert: 'M22 12 C22 25.3 2 25.3 2 12 C2 -1.3 22 -1.3 22 12 Z M12 7 V13 M12 17 V17.2',
  output: 'M4 6 L10 12 L4 18 M12 18 H21',
}

export type IconName = keyof typeof paths

export function Icon(p: { name: IconName; color: string; size?: number }) {
  const size = p.size ?? 17
  return (
    <Canvas
      testID={'icon-' + p.name}
      style={{ width: size, height: size, flexShrink: 0 }}
      draw={(cx) => {
        cx.scale(size / 24, size / 24)
        cx.lineCap = 'round'
        cx.lineJoin = 'round'
        cx.lineWidth = p.name === 'check' ? 3 : 2
        cx.strokeStyle = p.color
        cx.stroke(new Path2D(paths[p.name]))
      }}
    />
  )
}
