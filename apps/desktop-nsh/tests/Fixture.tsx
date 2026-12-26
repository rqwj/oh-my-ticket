import { mount } from 'nsh'
import { Desktop } from '../Desktop'
import { github, openGitHubSession } from './github'
import type { Call } from '../bridge'

const node = {
  nodeId: 'EPIC-0001',
  title: 'Initial',
  type: 'epic',
  priority: 1,
  revision: 4,
  updatedAt: '2026-09-02T14:00:00Z',
  path: 'epic.md',
  status: 'open',
}
const homes = [
  { homeId: 'A', kind: 'global', name: '.omt' },
  { homeId: 'B', kind: 'workspace', name: 'Other' },
  { homeId: 'C', kind: 'workspace', name: 'Listed' },
]
const second = { ...node, nodeId: 'EPIC-0002', title: 'Second' }
const story = { ...node, nodeId: 'STORY-0001', type: 'story', title: 'Story' }
const substory = { ...node, nodeId: 'SUBSTORY-0001', type: 'substory', title: 'Substory' }
const ticket = { ...node, nodeId: 'TICKET-0001', type: 'ticket', title: 'Ticket' }
const delayed = { ...ticket, nodeId: 'TICKET-0002', title: 'Delayed' }
const subticket = { ...node, nodeId: 'SUBTICKET-0001', type: 'subticket', title: 'Subticket' }
const nodes = [node, second, story, substory, ticket, delayed, subticket]
const capabilities: Record<string, string[]> = {
  epic: ['story'],
  story: ['substory', 'ticket'],
  substory: ['ticket'],
  ticket: ['subticket'],
  subticket: [],
}
const run = {
  runId: 'run-1',
  title: 'Review',
  status: 'running',
  progress: { total: 1, done: 0, failed: 0, blocked: 0, awaitingConfirmation: 1 },
}
const history = { ...run, runId: 'run-2', title: 'History', status: 'completed' }
let itemState = 'awaiting_confirmation'
let masterDispatch = false
let reads = 0
let logReads = 0
const call: Call = async <T,>(method: string, params?: object) => {
  const p = params as Record<string, unknown>
  function response() {
    switch (method) {
      case 'github/operator':
        return github(p)
      case 'session/open':
        openGitHubSession()
        return { homes, version: 'test', daemon: { generation: 1, endpoint: 'test', running: true } }
      case 'home/list-known':
        return { homes: [] }
      case 'settings/get':
        return { settings: { terminalMasterDispatch: masterDispatch }, masterDispatchReady: p.homeId === 'C' }
      case 'settings/set':
        if (p.terminalMasterDispatch === true && p.homeId !== 'C') throw new Error('not listed')
        if (typeof p.terminalMasterDispatch === 'boolean') masterDispatch = p.terminalMasterDispatch
        return { terminalMasterDispatch: masterDispatch }
      case 'policy/get':
        return {
          allowFromCli: false,
          allowFromMcp: false,
          harnesses: [],
          maxConcurrent: 2,
          maxDurationSec: 60,
        }
      case 'harness/list':
        return {
          harnesses: ['omp', 'pi', 'claude', 'codex'].map((id) => ({
            id,
            label: id,
            installed: true,
            enabled: true,
            unattendedFlag: id === 'pi' ? [] : ['--auto'],
            workerUnsupported: id === 'codex' ? 'master only' : null,
          })),
        }
      case 'harness/preferences':
        return { defaultHarness: 'pi', models: { pi: 'local/large', omp: 'removed' } }
      case 'harness/models':
        if (p.harness === 'claude') throw new Error('model list unavailable')
        if (p.harness === 'omp') {
          return new Promise((resolve) =>
            setTimeout(() => resolve({ models: [{ group: null, id: 'fallback' }] }), 200),
          )
        }
        return {
          models: ['local/large', 'local/small', 'other/preview'].map((id) => ({
            id,
            group: id.split('/')[0],
          })),
        }
      case 'exec/start':
        throw new Error('dispatch ' + p.harness + '/' + p.model + ' unattended=' + p.unattended)
      case 'node/tree':
        return { trees: p.homeId === 'A' ? nodes.map((n) => ({ ...n, children: [] })) : [] }
      case 'node/get': {
        const current = nodes.find((n) => n.nodeId === p.nodeId)!
        const changed = ++reads >= 3 && current === node
        const detail = {
          node: changed ? { ...node, revision: 5, title: 'Updated' } : current,
          body: 'Long description\n\n'.repeat(60) + (changed ? 'New paragraph' : ''),
          children: [],
          allowedChildTypes: capabilities[current.type],
          canCreateRun: current === ticket || current === delayed || current === subticket,
        }
        if (current === delayed) return new Promise((resolve) => setTimeout(() => resolve(detail), 200))
        return detail
      }
      case 'node/update':
        if (p.nodeId === ticket.nodeId && (p.changes as { status?: string }).status === 'open') {
          itemState = 'interrupted'
          return {}
        }
        if (p.expectedRevision === 4 && p.homeId === 'A') throw new Error('REVISION_CONFLICT')
        throw new Error('missing revision')
      case 'run/list':
        return { runs: p.homeId === 'A' ? [run, history] : [] }
      case 'run/get': {
        if (p.runId === history.runId) {
          const result = { run: history, allowedControls: [], items: [] }
          return new Promise((resolve) => setTimeout(() => resolve(result), 200))
        }
        const interrupted = itemState === 'interrupted'
        return {
          run: interrupted ? { ...run, status: 'completed_with_failures' } : run,
          allowedControls: interrupted ? [] : ['pause', 'cancel'],
          items: [
            {
              runId: run.runId,
              nodeId: ticket.nodeId,
              state: itemState,
              attempts: 1,
              canReview: itemState === 'awaiting_confirmation',
              canRetry: interrupted,
            },
          ],
        }
      }
      case 'run/control':
        if (p.runId === run.runId && p.nodeId === ticket.nodeId && p.action === 'retry') {
          itemState = 'pending'
          return {}
        }
        throw new Error('unexpected control')
      case 'exec/list':
        return {
          execs:
            p.homeId === 'A'
              ? ['first', 'second', 'tools', 'missing', 'resumable'].map((execId) => {
                  const terminal = execId === 'missing' || execId === 'resumable'
                  return {
                    name: 'Agent ' + execId,
                    runId: execId === 'tools' ? run.runId : undefined,
                    execId,
                    harness: 'pi',
                    role: terminal ? 'master' : 'worker',
                    mode: terminal ? 'interactive' : 'headless',
                    canResume: execId === 'resumable',
                    status: !terminal && logReads < 2 ? 'running' : 'failed',
                    startedAt: 1700000000000,
                  }
                })
              : [],
        }
      case 'exec/tail': {
        if (p.execId === 'tools') {
          return [
            { kind: 'session_start', program: '/bin/pi', pid: 25, args: ['-p', 'Run a check'], cwd: '/tmp' },
            { kind: 'assistant_thinking', text: 'Plan the work\nCheck details' },
            { kind: 'tool_call', name: 'read', input: { path: 'TASK.md' }, toolId: 'A' },
            { kind: 'tool_call', name: 'test', input: { file: 'summary.mjs' }, toolId: 'B' },
            { kind: 'tool_result', toolId: 'B', summary: 'tests failed', isError: true },
            { kind: 'tool_result', toolId: 'A', summary: 'file preview\nsecret second line', isError: false },
            { kind: 'raw', text: '{"unparsed":true}', stream: 'stdout' },
            { kind: 'assistant_text', text: '**Finished** the task' },
            { kind: 'usage', tokens: 40, cost: 0.008, scope: 'message' },
            { kind: 'exit', status: 'exited', code: 0, durationMs: 9000 },
          ].map((e, seq) => ({ ...e, seq, ts: String(1000 + seq * 1000), execId: p.execId }))
        }
        const offset = p.execId === 'first' && ++logReads >= 3 ? 50 : 0
        return Array.from({ length: 150 }, (_, i) => ({
          execId: p.execId,
          kind: 'raw',
          stream: 'stdout',
          seq: i + offset,
          ts: String(i + 1000),
          text: p.execId + ' row ' + (i + offset),
        }))
      }
      default:
        throw new Error(method)
    }
  }
  return response() as T
}
mount(() => <Desktop call={call} />)
