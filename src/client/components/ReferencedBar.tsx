/**
 * ReferencedBar: the input-dock strip listing tickets currently referenced
 * (via @) in the draft, with FULL titles — the textarea chip cell is a
 * fixed-width non-interactive overlay, so this bar is where referenced
 * tickets are fully visible and clickable (TICKET-0005). The list derives
 * from the owner-supplied occurrence table, so deleting a chip or
 * submitting the draft updates it automatically.
 */
import { useEffect } from 'react'
import type { DocData, NodeSummary } from '../store.ts'
import { OMT_REF_SOURCE, parseTicketRef } from '../trigger/source.ts'
import type { Selector } from './Drawer.tsx'
import { STATUS_KEY, type Translate } from '../locales.ts'
import { PriorityIcon } from './PriorityIcon.tsx'
import css from './ReferencedBar.module.css'

/** Structural subset of the InputZone owner's input snapshot. */
interface InputSnapshotLike {
  readonly occurrences?: readonly { source: string; ref: string; label: string }[]
}

export interface ReferencedBarProps {
  /** Owner share (InputZone): input carries the live occurrence table. */
  readonly input?: InputSnapshotLike
  /** Framework session-scope prop. */
  readonly sessionId?: string
  readonly useSummaries: Selector<Record<string, NodeSummary>>
  readonly ensureSummaries: (sessionId: string, refs: readonly string[]) => void
  readonly select: (id: string, sessionId?: string, scope?: DocData['scope'], expectedHomeId?: string) => void
  /** Framework-injected translate seat (registration declares locale: NS). */
  readonly t: Translate
}

const TYPE_BADGE: Record<NodeSummary['type'], string> = {
  epic: 'E',
  story: 'S',
  substory: 'SS',
  ticket: 'T',
  subticket: 'ST',
}

/** Dedup ticket refs from the occurrence table (order preserved). */
export function ticketRefs(input: InputSnapshotLike | undefined): string[] {
  const refs: string[] = []
  for (const occurrence of input?.occurrences ?? []) {
    if (occurrence.source === OMT_REF_SOURCE && !refs.includes(occurrence.ref)) refs.push(occurrence.ref)
  }
  return refs
}

export function ReferencedBar(props: ReferencedBarProps) {
  const t = props.t
  const refs = ticketRefs(props.input)
  const summaries = props.useSummaries(snapshot => snapshot)
  const sessionId = props.sessionId
  const ensureSummaries = props.ensureSummaries
  const missingKey = refs.filter(ref => summaries[ref] === undefined && parseTicketRef(ref).homeId !== '').join(',')

  useEffect(() => {
    if (sessionId !== undefined && missingKey !== '') {
      void ensureSummaries(sessionId, missingKey.split(','))
    }
  }, [sessionId, missingKey, ensureSummaries])

  if (refs.length === 0) return null
  return (
    <div className={css.strip} aria-label={t('refs.aria')}>
      <span className={css.label}>{t('refs.label')}</span>
      {refs.map(ref => {
        const { id, homeId } = parseTicketRef(ref)
        const summary = summaries[ref]
        const unverified = homeId === '' || (homeId === undefined && summary === undefined)
        return (
          <button
            key={ref}
            type="button"
            className={css.item}
            title={unverified ? t('serialize.unverified', { ref: id })
              : summary !== undefined
                ? t('node.titleWithStatus', { id: summary.id, title: summary.title, status: t(STATUS_KEY[summary.status]) })
                : id}
            disabled={unverified}
            onClick={() => props.select(id, sessionId, undefined, homeId)}
          >
            {summary !== undefined && (
              <span className={`omt-badge omt-type-${summary.type}`}>{TYPE_BADGE[summary.type]}</span>
            )}
            {summary !== undefined && <PriorityIcon priority={summary.priority} t={t} />}
            <span className={css.title}>{summary !== undefined ? `${summary.id} ${summary.title}` : id}</span>
            {summary !== undefined && (
              <span className={`omt-dot ${summary.archived ? 'omt-status-archived' : `omt-status-${summary.status}`}`} />
            )}
          </button>
        )
      })}
    </div>
  )
}
