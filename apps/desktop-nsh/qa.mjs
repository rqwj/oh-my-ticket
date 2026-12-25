// Persistent acceptance workspaces for the packaged macOS app. Never start an agent here.
import { execFileSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const { name } = JSON.parse(readFileSync(join(here, 'nsh.json'), 'utf8'))
const app = join(here, 'target', 'package', name + '.app')
const bin = join(app, 'Contents', 'MacOS')
const root = join(homedir(), 'OMT-NSH-QA')
const runtime = join(root, 'run')
const globalHome = join(root, 'Global', '.omt')
const projects = ['Pi-QA', 'Codex-QA'].map((label) => join(root, label))
const homes = projects.map((path) => join(path, '.omt'))
const marker = join(root, '.nsh-qa-v1')
const config = join(runtime, 'harness', 'config.json')
const which = (tool) => execFileSync('/usr/bin/which', [tool], { encoding: 'utf8' }).trim()
const tools = { pi: which('pi'), codex: which('codex') }
const env = {
  HOME: homedir(),
  PATH: [
    dirname(process.execPath),
    ...Object.values(tools).map(dirname),
    '/opt/homebrew/bin',
    '/usr/local/bin',
    '/usr/bin',
    '/bin',
    '/usr/sbin',
    '/sbin',
  ].join(':'),
  OMT_RUNTIME_DIR: runtime,
  OMT_HOME: globalHome,
}
if (!existsSync(join(bin, 'omt'))) throw new Error('请先运行 pnpm nsh:package')
process.umask(0o077)
if (!existsSync(root)) {
  mkdirSync(root)
  writeFileSync(marker, 'OMT NSH QA v1\n', { flag: 'wx' })
}
if (!existsSync(marker) || readFileSync(marker, 'utf8') !== 'OMT NSH QA v1\n')
  throw new Error('已有同名目录，未写入 ' + root)

function seed(path, data) {
  if (!existsSync(path)) writeFileSync(path, data, { flag: 'wx' })
}
mkdirSync(dirname(config), { recursive: true })
seed(
  config,
  JSON.stringify(
    Object.fromEntries(
      Object.entries(tools).map(([id, path]) => [id, { enabled: true, binary: { kind: 'manual', path } }]),
    ),
  ),
)
for (const project of projects) {
  mkdirSync(join(project, '.omt'), { recursive: true })
  for (const file of ['TASK.md', 'summary.mjs', 'summary.test.mjs']) {
    seed(join(project, file), readFileSync(join(here, 'qa', file === 'TASK.md' ? file : file + '.txt')))
  }
  seed(join(project, '.gitignore'), '.omt/\n.pi/\n')
  if (!existsSync(join(project, '.git'))) execFileSync('/usr/bin/git', ['init', '-q', project], { env })
}

function cli(...args) {
  return JSON.parse(
    execFileSync(join(bin, 'omt'), [...args, '--json'], {
      cwd: root,
      encoding: 'utf8',
      env: { ...env, OMT_DAEMON: join(bin, 'omt-daemon') },
    }),
  )
}
cli(...homes.flatMap((home) => ['--home', home]), 'daemon-start')
for (const home of homes) {
  const run = (...args) => cli('--home', home, ...args)
  const ready = join(home, 'qa-seeded')
  if (!existsSync(ready)) {
    const nodes = run('list').nodes
    function create(id, type, title, body, parent) {
      if (nodes.some((n) => n.nodeId === id && n.title === title)) return id
      if (nodes.some((n) => n.nodeId === id)) throw new Error('已有其他工单，停止初始化 ' + home)
      const result = run(
        'create',
        '--type',
        type,
        '--title',
        title,
        '--body',
        body,
        ...(parent ? ['--parent', parent] : []),
      )
      if (result.node.nodeId !== id) throw new Error('工单编号与预期不符 ' + home)
      return id
    }
    const epic = create(
      'EPIC-0001',
      'epic',
      'NSH 桌面验收',
      '选择 Agents → ＋ 打开终端，选择与工作区同名的工具。',
    )
    const story = create(
      'STORY-0001',
      'story',
      '终端与工单联动',
      '在交互终端输入「按 TASK.md 完成验收」。',
      epic,
    )
    create(
      'TICKET-0001',
      'ticket',
      '修复工单完成率统计',
      readFileSync(join(here, 'qa', 'TASK.md'), 'utf8'),
      story,
    )
    seed(ready, '1\n')
  }
  const tickets = run('list', '--type', 'ticket').nodes
  // Pi does not receive a master system prompt. Supply only the public workspace ID.
  if (tickets.length) {
    seed(
      join(dirname(home), 'AGENTS.md'),
      `本次验收只操作当前目录。OMT MCP 调用请使用 homeId \`${tickets[0].homeId}\`。\n`,
    )
  }
  console.log(
    dirname(home),
    tickets.map((n) => n.nodeId + ' ' + n.status),
  )
}
if (!process.argv.includes('--prepare-only')) {
  execFileSync(
    '/usr/bin/open',
    ['-n', ...Object.entries(env).flatMap(([key, value]) => ['--env', key + '=' + value]), app],
    { env },
  )
}
