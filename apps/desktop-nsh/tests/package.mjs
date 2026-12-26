// Test the shipped NSH bits with a private HOME, no development PATH and no real harnesses.
import { execFileSync, spawn } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as delay } from 'node:timers/promises'
import { once } from 'node:events'
import assert from 'node:assert/strict'

const cwd = fileURLToPath(new URL('..', import.meta.url))
const { name, id, version } = JSON.parse(readFileSync(join(cwd, 'nsh.json'), 'utf8'))
const tmp = mkdtempSync('/tmp/omt-nsh-app-')
const env = { HOME: tmp, TMPDIR: tmp, PATH: '/usr/bin:/bin', OMT_RUNTIME_DIR: join(tmp, 'run'), OMT_HOME: join(tmp, '.omt') }
const run = (exe, args, opts) => execFileSync(exe, args, { cwd: tmp, env, encoding: 'utf8', timeout: 20000, ...opts }).trim()
const archive = process.argv[2]
const bundle = join(archive ? tmp : join(cwd, 'target/package'), name + '.app')
const bin = join(bundle, 'Contents/MacOS')
const resources = join(bundle, 'Contents/Resources')
const plist = (key) => run('plutil', ['-extract', key, 'raw', join(bundle, 'Contents/Info.plist')])
const cli = (...args) => JSON.parse(run(join(bin, 'omt'), [...args, '--json']))

function verifyBundle() {
  run('codesign', ['--verify', '--strict', '--deep', bundle])
  assert.equal(plist('CFBundleIdentifier'), id)
  assert.equal(plist('CFBundleShortVersionString'), version)
  const icon = plist('CFBundleIconFile')
  const iconData = readFileSync(join(resources, icon.endsWith('.icns') ? icon : icon + '.icns'))
  assert.equal(iconData.toString('ascii', 0, 4), 'icns')
  assert.equal(iconData.readUInt32BE(4), iconData.length)
  assert.match(readFileSync(join(resources, 'NSH-LICENSE-APACHE'), 'utf8'), /Apache License/)
  for (const exe of ['omt', 'omt-daemon', 'omt-nsh-bridge', 'nsh-host', plist('CFBundleExecutable')]) {
    run('codesign', ['--verify', '--strict', join(bin, exe)])
    // Use the build's toolchain only for the host inspection, never the app.
    run('/usr/bin/lipo', [join(bin, exe), '-verify_arch', 'arm64'], {
      env: { ...env, DEVELOPER_DIR: process.env.DEVELOPER_DIR },
    })
  }
  assert.equal(run(join(bin, 'omt'), ['--version']), 'omt ' + version)
  // CI must use the same signed sidecars as the standalone archive.
  if (process.env.OMT_NSH_SIDECARS) {
    for (const exe of ['omt', 'omt-daemon']) {
      run('/usr/bin/cmp', [join(bin, exe), join(process.env.OMT_NSH_SIDECARS, exe)])
    }
  }
}

function checkBridge() {
  const bridge = (...requests) => {
    const input = requests.map(([method, params = {}], i) => JSON.stringify({ id: i + 1, method, params })).join('\n') + '\n'
    const replies = run(join(bin, 'omt-nsh-bridge'), [], { input }).split('\n').map((line) => JSON.parse(line))
    assert.equal(replies.length, requests.length)
    return replies.map((reply, i) => {
      assert.equal(reply.id, i + 1)
      assert.equal(reply.error, undefined)
      return reply.result
    })
  }
  const [session] = bridge(['session/open'])
  assert.equal(session.version, version)
  assert.equal(session.homes.length, 1)
  const { homeId } = session.homes[0]
  const [, created] = bridge(['session/open'], ['node/create', { homeId, type: 'epic', title: 'NSH smoke' }])
  const { nodeId } = created.node
  const shown = cli('show', nodeId)
  assert.equal(shown.node.title, 'NSH smoke')
  cli('update', nodeId, '--expected-revision', String(shown.node.revision), '--title', 'CLI smoke')
  const [, tree, updated] = bridge(['session/open'], ['node/tree', { homeId }], ['node/get', { homeId, nodeId }])
  assert.deepEqual(tree.trees.map(item => item.nodeId), [nodeId])
  assert.equal(updated.node.title, 'CLI smoke')
}

async function launch() {
  const app = spawn(join(bin, plist('CFBundleExecutable')), [], { cwd: tmp, env, stdio: 'inherit' })
  const exit = once(app, 'exit')
  let original
  try {
    const start = Date.now()
    while (app.exitCode === null && app.signalCode === null && Date.now() - start < 20000) {
      await delay(150)
      if (cli('daemon-status').running) break
    }
    original = cli('daemon-status')
    assert(original.running, 'the bundled bridge did not start the isolated daemon')
    assert(original.pid && original.generation != null)
    console.log('Bundled daemon ready in', Date.now() - start, 'ms')
    const { runtime } = cli('doctor', env.OMT_HOME)
    assert.equal(runtime.daemonVersion, version)
    assert.equal(runtime.match, true)
    checkBridge()
    assert.equal(app.exitCode, null)
    assert.equal(app.signalCode, null)
  } finally {
    if (app.exitCode === null && app.signalCode === null) app.kill('SIGTERM')
    const timer = setTimeout(() => app.kill('SIGKILL'), 5000)
    try { await exit } finally { clearTimeout(timer) }
  }
  const after = cli('daemon-status')
  assert(after.running, 'closing the window must leave the shared daemon alive')
  assert.equal(after.pid, original.pid)
  assert.equal(after.generation, original.generation)
  assert.equal(cli('list').nodes.length, 1)
}

try {
  if (archive) run('ditto', ['-x', '-k', resolve(archive), tmp])
  verifyBundle()
  try {
    await launch()
    console.log('NSH app, bridge, CLI and daemon verified at', version)
  } finally {
    if (cli('daemon-status').running) cli('daemon-stop')
  }
} finally {
  rmSync(tmp, { recursive: true, force: true })
}
