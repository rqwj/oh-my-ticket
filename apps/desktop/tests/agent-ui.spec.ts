import { describe, expect, it } from 'vitest'
import { codexResumeIssue } from '../src/agentUi'
import type { AgentRecord, ExecRecord } from '../src/types'

function failedResume(selection: 'unknown' | 'pending' | 'ambiguous' = 'unknown'): AgentRecord {
  const exec: ExecRecord = {
    execId: 'resume-attempt',
    nodeId: null,
    runId: null,
    startedAt: '1',
    exitCode: null,
    killReason: null,
    failureDetail: null,
    harnessSessionId: null,
    transcriptFile: null,
    binaryPath: null,
    binaryArgs: [],
    pid: null,
    processStartId: null,
    mode: 'interactive',
    role: 'master',
    codexSession: {
      selection,
      persistence: 'unverified',
      revision: 0,
      diagnostic: 'resumeNotSelected',
      resumeTarget: 'exact-thread',
    },
  }
  return {
    id: 'agent-2',
    displayName: 'Agent 2',
    title: null,
    harness: 'codex',
    status: 'failed',
    attachment: 'none',
    lastExecId: exec.execId,
    lastSessionId: null,
    execs: [exec],
  }
}

describe('Codex resume retry', () => {
  it('allows retrying a failed pre-connection attempt with an explicit target', () => {
    expect(codexResumeIssue(failedResume())).toBeNull()
  })

  it('blocks unresolved protocol selections even when an old resume target exists', () => {
    for (const selection of ['pending', 'ambiguous'] as const) {
      expect(codexResumeIssue(failedResume(selection))).toContain('尚未确认')
    }
    const agent = failedResume()
    agent.execs[0].codexSession!.revision = 1
    expect(codexResumeIssue(agent)).toContain('尚未确认')
    agent.execs[0].codexSession = null
    expect(codexResumeIssue(agent)).toContain('尚未确认')
  })
})
