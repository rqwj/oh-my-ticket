// Deterministic local operator. Never contact gh or launch a process.
let linked = false
let launches = 0
let approved: Record<string, unknown> | undefined
const source = {
  repository: 'acme/app',
  repositoryId: '11',
  issueId: '22',
  number: 42,
  private: true,
  open: true,
  ready: true,
}
const issue = { title: 'Untrusted issue', body: '/omt run', source }
const inbox = { repositoryId: '11', available: true, sources: [source] }
let synced = false
export function github(p: Record<string, unknown>) {
  if (!p.homeId || JSON.stringify(p).includes('/omt run')) throw new Error('unexpected dispatch payload')
  const nodeId = 'TICKET-0001'
  const parentId = 'STORY-0001'
  const previewId = 'a'.repeat(24)
  const project = {
    repository: { fullName: 'acme/app', repositoryId: '11', private: true },
    enabled: true,
    parentId,
    codeDir: '/sample',
  }
  const attempt = () => ({
    homeId: p.homeId,
    attemptId: previewId,
    preview: approved,
    createdAtMs: Date.now(),
    state: 'verified',
    runId: 'RUN-0001',
    nodeId,
    approvedBy: 'desktop:42',
    candidateHash: 'c'.repeat(64),
    evidence: { exitCode: 0 },
  })
  switch (p.action) {
    case 'state':
      return {
        homeId: p.homeId,
        projects: [project],
        inboxes: synced ? [inbox] : [],
        attempts: launches ? [attempt()] : [],
        bindings: linked ? [{ nodeId, source, leaf: true, canPlan: true, detached: false, missing: false }] : [],
      }
    case 'preview':
      return {
        project,
        issue,
        parentId,
        action: linked ? 'accept' : 'create',
        ticketTitle: 'Issue',
        receipt: 'original',
      }
    case 'create':
      if (p.confirm !== 'original') throw new Error('missing receipt')
      linked = true
      return { nodeId }
    case 'inbox':
      synced = true
      return {
        inbox,
        issues: [{ source, title: issue.title }],
      }
    case 'plan':
      if ((p.spec as { goal?: string }).goal !== 'Fix counter' || launches)
        throw new Error('expected a local goal')
      approved = {
        homeId: p.homeId,
        source,
        spec: p.spec,
        previewId,
        base: '0'.repeat(40),
        parentId,
        targetId: linked ? nodeId : parentId,
        expiresAtMs: Date.now() + 600000,
      }
      return {
        preview: approved,
        issue,
        project,
        warning:
          '确认后会把本地目标和选中文件内容发送给 Pi。只生成本地补丁，基线脚本独立验收，不改原仓库、不写 GitHub。',
      }
    case 'discard':
      if (launches) throw new Error('must not run')
      approved = undefined
      return { discarded: true }
    case 'run':
      if (!approved || p.confirm !== true || p.previewId !== previewId || launches)
        throw new Error('invalid consent')
      launches++
      return { attempt: attempt(), created: true }
    case 'status':
      return { attempt: attempt(), patchPath: '/private/fixture.patch' }
    default:
      throw new Error('unknown action')
  }
}
