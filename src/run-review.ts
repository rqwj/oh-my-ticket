/** A stopped Run can retain awaiting rows, but no longer observes a rejection. */
export function canReviewRun(status: string, executionRestricted?: boolean): boolean {
  return !executionRestricted && (status === 'running' || status === 'paused')
}
