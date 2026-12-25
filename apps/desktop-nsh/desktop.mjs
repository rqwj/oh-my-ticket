// Keep the three sibling binaries together. NSH grants the renderer permission
// to start only the bridge. The bridge finds its own daemon and CLI by path.
import { execFileSync } from 'node:child_process'
import { copyFileSync, renameSync, mkdirSync, writeFileSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const cwd = fileURLToPath(new URL('.', import.meta.url))
const mode = process.argv[2]
const target = join(cwd, 'target')
const packaging = mode === 'package'
const bin = join(target, packaging ? 'release' : 'debug')
// On release CI reuse the exact signed CLI/daemon in the standalone archive.
const sidecars = packaging && process.env.OMT_NSH_SIDECARS ? resolve(process.env.OMT_NSH_SIDECARS) : undefined
if (packaging && (process.platform !== 'darwin' || process.arch !== 'arm64')) {
  throw new Error('The NSH release currently targets Apple silicon only')
}
const env = {
  CARGO_PROFILE_DEV_DEBUG: '0',
  ...process.env,
  CARGO_TARGET_DIR: target,
  PATH: bin + ':' + process.env.PATH,
}
function run(command, args, options = {}) {
  return execFileSync(command, args, { cwd, env, stdio: 'inherit', ...options })
}
run('cargo', [
  'build', '--locked', ...(packaging ? ['--release'] : []),
  ...(!sidecars ? ['-p', 'omt-runtime'] : []), '-p', 'omt-nsh-bridge', '--bins',
])
run('nsh', ['check'])
if (mode === 'test') run('nsh', ['test'])
if (mode === 'package') {
  const out = join(target, 'package')
  const { name, version } = JSON.parse(readFileSync(join(cwd, 'nsh.json'), 'utf8'))
  const cliVersion = run(join(sidecars ?? bin, 'omt'), ['--version'], { stdio: 'pipe', encoding: 'utf8' }).trim()
  if (cliVersion !== 'omt ' + version) throw new Error('NSH/CLI version mismatch: ' + cliVersion)
  const app = join(out, name + '.app')
  const mac = join(app, 'Contents', 'MacOS')
  // rust-lld on rustup macOS installs searches for libLLVM outside sysroot/lib.
  const sysroot = run('rustc', ['--print', 'sysroot'], { stdio: 'pipe', encoding: 'utf8' }).trim()
  run('nsh', ['package', '--target', 'macos', '--out', out], {
    env: { ...env, DYLD_FALLBACK_LIBRARY_PATH: join(sysroot, 'lib') },
  })
  const executable = run(
    'plutil',
    ['-extract', 'CFBundleExecutable', 'raw', join(app, 'Contents', 'Info.plist')],
    { stdio: 'pipe', encoding: 'utf8' },
  ).trim()
  renameSync(join(mac, executable), join(mac, 'nsh-host'))
  copyFileSync(join(bin, 'omt-nsh-macos'), join(mac, executable))
  copyFileSync(join(cwd, 'NSH-LICENSE-APACHE'), join(app, 'Contents/Resources/NSH-LICENSE-APACHE'))
  copyFileSync(join(cwd, '../../LICENSE'), join(app, 'Contents/Resources/OMT-LICENSE'))
  copyFileSync(join(bin, 'omt-nsh-bridge'), join(mac, 'omt-nsh-bridge'))
  for (const helper of ['omt-daemon', 'omt']) {
    copyFileSync(join(sidecars ?? bin, helper), join(mac, helper))
  }
  for (const helper of ['omt-nsh-bridge', 'nsh-host', ...(sidecars ? [] : ['omt-daemon', 'omt'])]) {
    run('codesign', ['--force', '--sign', '-', join(mac, helper)])
  }
  run('codesign', ['--force', '--sign', '-', app])
  run('codesign', ['--verify', '--strict', '--deep', app])
  const archive = 'Oh.My.Ticket.NSH_' + version + '_aarch64.app.zip'
  const path = join(out, archive)
  run('ditto', ['-c', '-k', '--keepParent', app, path])
  const sums = run('shasum', ['-a', '256', archive], { cwd: out, stdio: 'pipe', encoding: 'utf8' })
  writeFileSync(path + '.sha256', sums)
  // Open the extracted archive. Never start the user's installed .app.
  run(process.execPath, ['tests/package.mjs', path])
  console.log(path)
} else if (mode === 'build') {
  run('nsh', ['build'])
} else if (mode === 'dev') {
  run('nsh', ['dev'])
} else if (mode === 'test' || mode === 'demo') {
  // Keep the UDS path short, including on macOS.
  const tmp = mkdtempSync('/tmp/omt-nsh-')
  env.OMT_NSH_SAMPLE = tmp
  env.OMT_DAEMON = join(bin, 'omt-daemon')
  env.OMT_HOME = join(tmp, '.omt')
  env.OMT_RUNTIME_DIR = join(tmp, 'run')
  const cli = (...args) => run(join(bin, 'omt'), [...args, '--json'], { stdio: 'pipe', encoding: 'utf8' })
  try {
    const workspace = join(tmp, 'workspace', '.omt')
    mkdirSync(workspace, { recursive: true })
    cli('--home', env.OMT_HOME, '--home', workspace, 'daemon-start')
    if (mode === 'test') mkdirSync(join(tmp, 'another', '.omt'), { recursive: true })
    {
      const path = join(tmp, 'fake-pi')
      writeFileSync(
        path,
        `#!/bin/sh
if [ "$1" = --version ]; then echo '1.0.0'; exit 0; fi
if [ "$1" = --list-models ]; then
  echo 'provider model'
  echo 'local small'
  echo 'local large'
  echo 'test preview'
  exit 0
fi
echo 'NSH ready'
if [ -t 0 ]; then
  while read -r msg; do echo "received $msg"; done
fi
`,
        { mode: 0o700 },
      )
      const dir = join(env.OMT_RUNTIME_DIR, 'harness')
      mkdirSync(dir, { recursive: true })
      writeFileSync(
        join(dir, 'config.json'),
        JSON.stringify({ pi: { enabled: true, binary: { kind: 'manual', path } } }),
      )
    }
    function create(type, title, parent, body) {
      const args = ['create', '--type', type, '--title', title, '--body', body]
      if (parent) args.push('--parent', parent)
      return JSON.parse(cli('--home', env.OMT_HOME, ...args)).node.nodeId
    }
    const epic = create(
      'epic',
      '桌面端体验评测',
      null,
      '在隔离工作区验证工单编辑、运行批次和执行记录。\n\n切换左侧栏目查看各项功能，或选择下方子节点开始检查。',
    )
    const story = create('story', '工单与工作区', epic, '检查新建、切换与归档。')
    const task = create('ticket', '验证编辑冲突提示', story, '两个客户端同时编辑时，旧版本的更新应被拒绝。')
    cli('--home', env.OMT_HOME, 'update', task, '--status', 'in_progress', '--priority', '2')
    create('ticket', '检查搜索与筛选', story, '按编号查找工单，检查上级节点是否保留。')
    const review = create('story', 'Agent 执行与恢复', epic, '观察会话与运行记录。')
    create('ticket', '检查终端重连', review, '分离后再次连接终端。')
    if (mode === 'demo') {
      console.log('临时演示工作区', tmp)
      run('nsh', ['dev'])
    } else
      run('nsh', ['test', '--target', 'macos', 'App.tsx'], {
        input: readFileSync(join(cwd, 'smoke.js'), 'utf8').replace('WORKSPACE_PATH', join(tmp, 'another')),
        stdio: ['pipe', 'inherit', 'inherit'],
      })
  } finally {
    try {
      // Only our isolated fixture runs here. Let detached shims finish
      // their record writes before tearing down the ephemeral store.
      const active = () => JSON.parse(cli('exec', 'list', '--all-homes')).execs.filter((e) => e.active)
      for (const e of active()) cli('exec', 'stop', e.execId)
      for (let i = 0; i < 60 && active().length; i++)
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 100)
      if (active().length) throw new Error('测试会话仍在运行，保留临时目录 ' + tmp)
    } finally {
      cli('daemon-stop')
    }
    rmSync(tmp, { recursive: true, force: true })
  }
}
