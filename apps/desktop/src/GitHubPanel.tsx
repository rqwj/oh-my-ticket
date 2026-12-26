import { useEffect, useRef, useState } from 'react'
import {
  createGitHubDesk,
  sections,
  type GitHubButton,
  type GitHubCall,
  type Section,
} from '../../desktop-shared/github'
import { githubOperator } from './bridge'
import type { HomeInfo } from './types'
import './github.css'

interface Props {
  home: HomeInfo
  selectedId?: string
  openAt?: Section
  onChanged: () => void
  openTicket: (nodeId: string) => void
  call?: GitHubCall
}

export function GitHubPanel(props: Props) {
  return <Workspace key={props.home.homeId} {...props} />
}

function Workspace(props: Props) {
  const latest = useRef(props)
  latest.current = props
  const [desk] = useState(() =>
    createGitHubDesk({
      home: props.home,
      selectedId: props.selectedId,
      openAt: props.openAt,
      call: props.call ?? githubOperator,
      openTicket: (id) => latest.current.openTicket(id),
      onChanged: () => latest.current.onChanged(),
    }),
  )
  const [view, setView] = useState(desk.read)
  const start = useRef<HTMLDivElement>(null)
  useEffect(() => desk.connect(setView), [desk])
  useEffect(() => {
    const pane = start.current?.closest('.center-pane')
    if (pane) pane.scrollTop = 0
  }, [view.formKey, view.error])

  function actions(items: GitHubButton[]) {
    return (
      items.length > 0 && (
        <div className="gh-actions">
          {items.map((item) => (
            <button
              key={item.label}
              disabled={view.busy}
              className={'chip ' + (item.tone ?? '')}
              onClick={() => void item.run()}
            >
              {item.label}
            </button>
          ))}
        </div>
      )
    )
  }

  return (
    <div className="gh-desk" ref={start} aria-busy={view.busy}>
      <nav aria-label="GitHub 项目导航" className="gh-nav">
        {(Object.keys(sections) as Section[]).map((key) => (
          <button
            className={'chip ' + (key === view.tab ? 'active' : '')}
            key={key}
            aria-pressed={key === view.tab}
            onClick={() => desk.select(key)}
          >
            {sections[key]}
          </button>
        ))}
        <button className="gh-refresh" disabled={view.busy} onClick={() => void desk.reload()}>
          刷新本地记录
        </button>
      </nav>
      <header>
        <h2>{view.title}</h2>
        <p>{view.hint}</p>
      </header>
      {view.error && (
        <p className="gh-error" role="alert">
          {view.error}
        </p>
      )}
      {view.message && (
        <p className="gh-notice" role="status">
          {view.message}
        </p>
      )}
      {view.fields && (
        <fieldset className="gh-fields" key={view.formKey} disabled={view.busy}>
          {view.fields.map((f) => (
            <label key={f.key}>
              <span>{f.label}</span>
              {f.multi ? (
                <textarea
                  defaultValue={f.value}
                  rows={3}
                  placeholder={f.hint}
                  onChange={(e) => desk.set(f.key, e.target.value)}
                  spellCheck={false}
                />
              ) : (
                <input
                  defaultValue={f.value}
                  placeholder={f.hint}
                  onChange={(e) => desk.set(f.key, e.target.value)}
                  spellCheck={false}
                  autoComplete="off"
                />
              )}
            </label>
          ))}
        </fieldset>
      )}
      {view.fields && actions(view.actions)}
      {view.busy && (
        <p className="gh-notice" role="status">
          正在处理…
        </p>
      )}
      {view.rows.map((r, i) => (
        <section className={'gh-row ' + (r.tone ?? '')} key={i}>
          <div>
            <h3>{r.title}</h3>
            {r.info && <p>{r.info}</p>}
            {r.text && <pre>{r.text}</pre>}
          </div>
          {r.actions && actions(r.actions)}
        </section>
      ))}
      {!view.fields && actions(view.actions)}
    </div>
  )
}
