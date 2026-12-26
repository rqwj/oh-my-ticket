import type { RunDetail, RunItemView } from './types'

// GitHub 独立验收同样使用 awaiting_confirmation。普通打回走 node/update，
// 写入前要用新的 run/get 重新核对目标，不能沿用打开面板时的授权。
export function reviewableItems(detail: RunDetail, homeId: string, runId: string): RunItemView[] {
  if (detail.executionRestricted || detail.run.id !== runId
    || (detail.run.homeId !== undefined && detail.run.homeId !== homeId)
    || (detail.run.status !== 'running' && detail.run.status !== 'paused')) return []
  return (detail.items ?? []).filter(item =>
    item.state === 'awaiting_confirmation'
    && (item.runId === undefined || item.runId === runId)
    && (item.homeId === undefined || item.homeId === homeId),
  )
}
