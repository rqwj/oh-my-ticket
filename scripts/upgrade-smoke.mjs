// Usage: node scripts/upgrade-smoke.mjs <old-dir>/omt <new-dir>/omt
// Both programs must have their own adjacent omt-daemon. Use verified archives.
import { execFileSync, spawn } from 'node:child_process'
import { mkdtempSync, mkdirSync, rmSync, statSync } from 'node:fs'
import { resolve, dirname, join } from 'node:path'
import { createInterface } from 'node:readline'
import { once } from 'node:events'
import assert from 'node:assert/strict'

const [, , from, to] = process.argv
assert(from && to, 'expected two paths to omt')
const [oldCli, newCli] = [from, to].map(file => resolve(file))
for (const exe of [oldCli, newCli]) {
  assert(statSync(exe).isFile() && statSync(join(dirname(exe), 'omt-daemon')).isFile())
}

const tmp = mkdtempSync('/tmp/omt-up-')
const home = join(tmp, 'ws/.omt')
const runtime = join(tmp, 'run')
const env = { HOME: tmp, TMPDIR: tmp, OMT_HOME: join(tmp, '.omt'), OMT_RUNTIME_DIR: runtime, PATH: '/usr/bin:/bin' }
const options = { cwd: tmp, env }
const run = (cli, args) => execFileSync(cli, args, { ...options, encoding: 'utf8', timeout: 20000 }).trim()
const json = (cli, ...args) => JSON.parse(run(cli, ['--runtime-dir', runtime, '--home', home, ...args, '--json']))
const current = (...args) => json(newCli, ...args)
const old = (...args) => json(oldCli, ...args)

function start(call, expected) {
  call('daemon-start')
  const { runtime } = call('doctor', home)
  assert.equal(runtime.match, true)
  assert.equal('omt ' + runtime.daemonVersion, expected)
  return call('daemon-status').pid
}

async function completeRun(homeId, nodeId, runId) {
  const mcp = spawn(newCli, ['--runtime-dir', runtime, 'mcp'], { ...options, stdio: ['pipe', 'pipe', 'ignore'] })
  const exit = once(mcp, 'exit')
  const lines = createInterface({ input: mcp.stdout })[Symbol.asyncIterator]()
  let id = 0
  const send = frame => mcp.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...frame }) + '\n')
  const request = async (method, params) => {
    send({ id: ++id, method, params })
    for (;;) {
      const line = await lines.next()
      assert(!line.done, 'MCP exited before responding')
      const response = JSON.parse(line.value)
      if (response.id !== id) continue
      assert(!response.error, 'MCP request failed')
      return response.result
    }
  }
  const call = async (name, args) => {
    const result = await request('tools/call', { name, arguments: { homeId, runId, ...args } })
    assert(!result.isError, name)
    return JSON.parse(result.content[0].text)
  }
  const timer = setTimeout(() => mcp.kill('SIGKILL'), 30000)
  try {
    await request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'smoke', version: '1' } })
    send({ method: 'notifications/initialized', params: {} })
    const claim = await call('run__claim', {})
    assert(claim.claimed && claim.item.nodeId === nodeId)
    await call('run__report', { nodeId, leaseToken: claim.lease.token, outcome: 'done', note: 'synthetic test' })
  } finally {
    mcp.stdin.end()
    try { await exit } finally { clearTimeout(timer) }
  }
}

try {
  for (const dir of [home, env.OMT_HOME, runtime]) mkdirSync(dir, { recursive: true, mode: 0o700 })
  const versions = [oldCli, newCli].map(exe => run(exe, ['--version']))
  console.log(versions.join(' → '))
  const initialPid = start(old, versions[0])
  const epic = old('create', '--type', 'epic', '--title', 'Upgrade').node
  const story = old('create', '--type', 'story', '--title', 'Story', '--parent', epic.nodeId).node
  const ticket = old('create', '--type', 'ticket', '--parent', story.nodeId, '--title', 'Sample', '--body', '升级前笔记').node
  const runId = old('run-create', ticket.nodeId, '--title', 'Pending before upgrade').run.runId
  const before = old('show', ticket.nodeId)
  old('daemon-stop')

  const upgradedPid = start(current, versions[1])
  assert.notEqual(upgradedPid, initialPid)
  const after = current('show', ticket.nodeId)
  assert.equal(after.node.homeId, before.node.homeId)
  assert.equal(after.parent.nodeId, story.nodeId)
  assert.equal(after.body, before.body)
  assert.equal(current('run-get', runId).run.status, 'pending')
  current('update', ticket.nodeId, '--expected-revision', String(ticket.revision), '--append', '升级后追加')
  current('run-control', runId, '--action', 'start')
  await completeRun(ticket.homeId, ticket.nodeId, runId)
  current('daemon-stop')
  const restartedPid = start(current, versions[1])
  assert.notEqual(restartedPid, upgradedPid)
  const saved = current('show', ticket.nodeId)
  assert.equal(saved.node.status, 'done')
  assert(saved.body.includes('升级前笔记') && saved.body.includes('升级后追加'))
  for (const read of [current, old]) {
    assert.equal(read('list').nodes.length, 3)
    assert.equal(read('run-get', runId).run.status, 'completed')
  }
  assert.equal(current('daemon-status').pid, restartedPid)
  console.log('Home, hierarchy, notes, pending run, MCP completion, restart and old CLI read verified')
} finally {
  if (current('daemon-status').running) current('daemon-stop')
  rmSync(tmp, { recursive: true, force: true })
}
