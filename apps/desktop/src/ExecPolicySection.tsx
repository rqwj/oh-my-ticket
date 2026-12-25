/**
 * A8 设置页「派发策略」（设计 §3.6 / KD-E5）：exec/policy.json 的界面编辑入口
 * （同一用户的进程也能直接改这个文件——见计划「威胁模型」）。只约束 CLI / MCP
 * 发起的派发；桌面端派发不受影响（Q-4）。
 *
 * U3（KTD5）：时长上限三项同页展示——CLI / MCP 上限在 policy.json；交互式
 * 终端与桌面端派发的上限在桌面端自有的 exec/desktop.json（损坏回落默认值并
 * 警告，绝不阻塞）。修改只对新 exec 生效。
 */
import { useCallback, useEffect, useState, type ReactNode } from 'react'
import { desktopSettingsGet, desktopSettingsSet, execPolicyGet, execPolicySet } from './bridge'
import type { DesktopSettings, DesktopSettingsView, ExecPolicy, ExecPolicyView } from './types'
import { CODEX_UNATTENDED_NOTE } from './harnessNotes'

// F-TERM-188：claude 进勾选项（U14）——存量 policy.json 的 harnesses 不自动
// 改写，用户在界面上勾回即可
const HARNESS_IDS = ['pi', 'omp', 'opencode', 'claude', 'codex'] as const

type FieldError = { field: 'maxConcurrent' | 'maxDurationSec' | 'desktopMaxDurationSec' | 'interactiveMaxDurationSec'; text: string }

function validate(p: ExecPolicy): FieldError | null {
  if (!Number.isInteger(p.maxConcurrent) || p.maxConcurrent < 1 || p.maxConcurrent > 32) {
    return { field: 'maxConcurrent', text: '最大并发须在 1–32 之间' }
  }
  if (!Number.isInteger(p.maxDurationSec) || p.maxDurationSec < 60) {
    return { field: 'maxDurationSec', text: '最长时长不得小于 60 秒' }
  }
  return null
}

/** desktop.json 的两项时长：null = 不限时；数值须为 ≥60 的整数秒。 */
function validateDesktop(d: DesktopSettings): FieldError | null {
  for (const [field, value] of [
    ['desktopMaxDurationSec', d.desktopMaxDurationSec],
    ['interactiveMaxDurationSec', d.interactiveMaxDurationSec],
  ] as const) {
    if (value !== null && (!Number.isInteger(value) || value < 60)) {
      return { field, text: '时长上限不得小于 60 秒（勾选「不限时」或填 ≥60 的整数秒）' }
    }
  }
  return null
}

/** 空输入保持空串让校验报错，而不是被 Number('') 变成 0 */
const numberOrNaN = (raw: string) => (raw.trim() === '' ? Number.NaN : Number(raw))

/** 秒数的口语换算（「= 2 小时」「= 6 分钟」）；非法值不显示 */
function humanDuration(sec: number): string {
  if (!Number.isFinite(sec) || sec < 60) return ''
  const h = Math.floor(sec / 3600)
  const m = Math.floor((sec % 3600) / 60)
  const s = sec % 60
  const parts = [h ? `${h} 小时` : '', m ? `${m} 分钟` : '', s ? `${s} 秒` : ''].filter(Boolean)
  return `= ${parts.join(' ')}`
}

const DESKTOP_DEFAULTS: DesktopSettings = { desktopMaxDurationSec: 7200, interactiveMaxDurationSec: null, terminalMasterDispatch: false }
/** F-TERM-32：取消「不限时」时的回填值——`interactiveMaxDurationSec` 的默认
 * 恰是 null，按默认回填会让复选框立刻又变回勾选、数值框永远禁用。 */
const UNLIMITED_OFF_DEFAULT = 3600

export function ExecPolicySection() {
  const [view, setView] = useState<ExecPolicyView | null>(null)
  const [desktopView, setDesktopView] = useState<DesktopSettingsView | null>(null)
  const [draft, setDraft] = useState<ExecPolicy | null>(null)
  const [desktopDraft, setDesktopDraft] = useState<DesktopSettings | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [fieldError, setFieldError] = useState<FieldError | null>(null)
  const [saveError, setSaveError] = useState<string | null>(null)
  const [saved, setSaved] = useState(false)
  const [saving, setSaving] = useState(false)

  const load = useCallback(() => {
    setLoadError(null)
    void Promise.all([execPolicyGet(), desktopSettingsGet()])
      .then(([v, d]) => {
        setView(v)
        // 文件无效时预填文档默认值（不是「全部拒绝」）——保存即修复成默认策略
        setDraft(v.policy ?? v.defaults)
        setDesktopView(d)
        setDesktopDraft(d.settings)
      })
      .catch(error => setLoadError(String(error)))
  }, [])

  useEffect(load, [load])

  if (loadError) {
    return (
      <div role="alert" className="error">
        读取派发策略失败：{loadError}
        <button className="chip" onClick={load}>重试</button>
      </div>
    )
  }
  if (!view || !draft || !desktopView || !desktopDraft) return <p className="muted">读取派发策略…</p>

  const policy = draft
  const desktop = desktopDraft
  const update = (patch: Partial<ExecPolicy>) => {
    setFieldError(null)
    setSaveError(null)
    setSaved(false)
    setDraft({ ...policy, ...patch })
  }
  const updateDesktop = (patch: Partial<DesktopSettings>) => {
    setFieldError(null)
    setSaveError(null)
    setSaved(false)
    setDesktopDraft({ ...desktop, ...patch })
  }
  const save = async () => {
    const problem = validate(policy) ?? validateDesktop(desktop)
    if (problem) {
      setFieldError(problem)
      return
    }
    setSaving(true)
    try {
      // 两份文件先后保存：policy 失败即停（desktop 单独成功也无需回滚——
      // 两边都是独立可编辑的文件，界面如实显示保存错误即可）
      const nextPolicy = await execPolicySet(policy)
      setView(nextPolicy)
      setDraft(nextPolicy.policy ?? policy)
      const nextDesktop = await desktopSettingsSet({
        desktopMaxDurationSec: desktop.desktopMaxDurationSec,
        interactiveMaxDurationSec: desktop.interactiveMaxDurationSec,
        terminalMasterDispatch: desktop.terminalMasterDispatch,
      })
      setDesktopView(nextDesktop)
      setDesktopDraft(nextDesktop.settings)
      setSaved(true)
    } catch (error) {
      setSaveError(String(error))
    } finally {
      setSaving(false)
    }
  }
  const invalid = (field: FieldError['field']) => fieldError?.field === field

  /** 时长行：标签 | 秒数输入 | 换算 | 不限时（CLI / MCP 无不限时选项）。
   * 输入框的无障碍名沿用完整说法（「交互式终端时长上限（秒）」等）。 */
  const durationRow = (
    label: string,
    inputLabel: string,
    value: number | null,
    field: FieldError['field'],
    onValue: (raw: string) => void,
    unlimited?: { label: string; onToggle: (checked: boolean) => void },
  ) => {
    const isUnlimited = value === null
    return (
      <>
        <span className="ep-row-label">{label}</span>
        <span className="ep-duration-input">
          <input type="number" min={60} className="ep-input" disabled={isUnlimited}
            aria-label={inputLabel}
            value={isUnlimited || Number.isNaN(value) ? '' : (value as number)}
            aria-invalid={invalid(field)}
            aria-describedby={invalid(field) ? 'exec-policy-error' : undefined}
            onChange={e => onValue(e.target.value)} />
          <span className="ep-unit">秒</span>
          <span className="ep-human">{isUnlimited ? '' : humanDuration(value as number)}</span>
        </span>
        {unlimited ? (
          <label className="ep-inline-check">
            <input type="checkbox" checked={isUnlimited} aria-label={unlimited.label}
              onChange={e => unlimited.onToggle(e.target.checked)} />
            不限时
          </label>
        ) : <span />}
      </>
    )
  }

  const option = (
    checked: boolean,
    label: string,
    onChange: (checked: boolean) => void,
    hint: ReactNode,
  ) => (
    <div className="ep-option">
      <label className="ep-option-title">
        <input type="checkbox" checked={checked} onChange={e => onChange(e.target.checked)} />
        {label}
      </label>
      <p className="settings-hint">{hint}</p>
    </div>
  )

  return (
    <section className="exec-policy settings-page">
      <header className="ep-header">
        <p className="settings-hint">
          约束主控 agent（MCP）和命令行（CLI）发起的派发；桌面端派发不受影响。保存后只影响之后的派发，不会停止正在运行的执行。
        </p>
        <p className="settings-hint">
          文件：<code className="mono">{view.path}</code>
          {/* 注：本句避免出现「默认值」三字——与「恢复默认值」按钮共用 /默认值/ 查询会撞多匹配 */}
          {view.source === 'default' && '（当前为出厂默认，尚未保存过）'}
        </p>
      </header>
      {view.error && (
        <p className="error ep-callout danger" role="alert">
          策略文件无效：{view.error}。在修复前 CLI 和 MCP 派发已全部拒绝；下面已填入默认值，保存将用它覆盖文件。
        </p>
      )}
      {desktopView.warning && (
        <p className="warning ep-callout warn">
          桌面端设置文件（{desktopView.path}）无法读取：{desktopView.warning}——时长上限已回落默认值，保存将覆盖该文件。
        </p>
      )}

      <div className="settings-card">
        <h4>派发入口</h4>
        {option(policy.allowFromCli, '允许经 CLI 派发', checked => update({ allowFromCli: checked }),
          '也覆盖所有能执行 shell 的 agent（例如 Claude Code 的 Bash 工具）——只关 MCP 派发拦不住这类主控。')}
        {option(policy.allowFromMcp, '允许经 MCP 派发', checked => update({ allowFromMcp: checked }),
          '开启后，接入 omt mcp 的主控 agent 可在下面的并发与时长上限内启动 harness 进程。')}
        <p className="warning ep-callout warn">
          经 CLI / MCP 派发的 harness 一律无人值守运行（opencode <code>--auto</code>、omp <code>--approval-mode=yolo</code>；pi 本身没有审批层），没有桌面端派发弹窗那一步确认。
        </p>
        <div className="ep-divider" />
        {/* R27：终端主 agent 的派发授权——按会话身份识别（KTD6/KTD7），与上面的
            全局 MCP 开关相互独立 */}
        {option(desktop.terminalMasterDispatch, '允许内嵌终端主 agent 派发', checked => updateDesktop({ terminalMasterDispatch: checked }),
          <>只授权内嵌终端里的主 agent 会话（按会话身份识别），终端照常运行。与「允许经 MCP 派发」无关——那是全局开关，打开它会让其他 MCP 客户端也能发起无人值守的 exec。</>)}
      </div>

      <div className="settings-card">
        <h4>CLI / MCP 派发范围</h4>
        <div className="ep-grid">
          <span className="ep-row-label">允许的 harness</span>
          <span className="ep-harnesses" role="group" aria-label="允许的 harness">
            {HARNESS_IDS.map(id => (
              <label key={id} className="ep-inline-check">
                <input
                  type="checkbox"
                  aria-describedby={id === 'codex' ? 'codex-unattended-note' : undefined}
                  checked={policy.harnesses.includes(id)}
                  onChange={e => update({
                    harnesses: e.target.checked ? [...policy.harnesses, id] : policy.harnesses.filter(h => h !== id),
                  })}
                />
                {id}
              </label>
            ))}
          </span>
          <span />
          <label className="ep-row-label" htmlFor="exec-policy-max-concurrent">最大并发</label>
          <span>
            <input id="exec-policy-max-concurrent" type="number" min={1} max={32} className="ep-input"
              value={Number.isNaN(policy.maxConcurrent) ? '' : policy.maxConcurrent}
              aria-invalid={invalid('maxConcurrent')}
              aria-describedby={invalid('maxConcurrent') ? 'exec-policy-error' : undefined}
              onChange={e => update({ maxConcurrent: numberOrNaN(e.target.value) })} />
          </span>
          <span />
        </div>
        <p id="codex-unattended-note" className="settings-hint">{CODEX_UNATTENDED_NOTE}</p>
        {policy.harnesses.length === 0 && (
          <p className="warning ep-callout warn">一个 harness 都没选——所有 CLI / MCP 派发都会被拒绝。</p>
        )}
      </div>

      <div className="settings-card">
        <h4>时长上限</h4>
        <p className="settings-hint">按总运行时长计算，到期终止 exec。时长上限的修改只对之后新启动的 exec 生效。</p>
        <div className="ep-grid">
          {durationRow('交互式终端', '交互式终端时长上限（秒）', desktop.interactiveMaxDurationSec, 'interactiveMaxDurationSec',
            raw => updateDesktop({ interactiveMaxDurationSec: numberOrNaN(raw) }),
            { label: '交互式终端不限时', onToggle: checked => updateDesktop({ interactiveMaxDurationSec: checked ? null : UNLIMITED_OFF_DEFAULT }) })}
          {durationRow('桌面端派发', '桌面端派发时长上限（秒）', desktop.desktopMaxDurationSec, 'desktopMaxDurationSec',
            raw => updateDesktop({ desktopMaxDurationSec: numberOrNaN(raw) }),
            { label: '桌面端派发不限时', onToggle: checked => updateDesktop({ desktopMaxDurationSec: checked ? null : UNLIMITED_OFF_DEFAULT }) })}
          {durationRow('CLI / MCP 派发', 'CLI / MCP 最长时长（秒）', policy.maxDurationSec, 'maxDurationSec',
            raw => update({ maxDurationSec: numberOrNaN(raw) }))}
        </div>
      </div>

      <div className="ep-actions">
        <button className="chip primary" onClick={() => void save()} disabled={saving}>{saving ? '保存中…' : '保存'}</button>
        <button className="chip" onClick={() => { update(view.defaults); updateDesktop(desktopView.defaults) }} disabled={saving}>恢复默认值</button>
        <span role="status" aria-live="polite" className="ep-saved">{saved ? '已保存' : ''}</span>
      </div>
      {(fieldError || saveError) && (
        <p id="exec-policy-error" className="error ep-callout danger" role="alert">{fieldError?.text ?? saveError}</p>
      )}
    </section>
  )
}
