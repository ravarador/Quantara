// The audit page (Doc 10, 10.4): the audit log newest first, a page at a time, the hash at any row number to compare
// with the 5:00 PM summary's anchor, and the chain check on demand. The log is one chain for all three environments.
import { useState, type FormEvent } from 'react'
import { useInfiniteQuery, useMutation } from '@tanstack/react-query'
import type { AuditEntry, AuditPage, AuditVerdict } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { ProblemNote } from '../components/Problem'
import { ENV_NAME } from '../env'
import { codeWords, detailPairs, keyWords } from '../audit'
import { shortHash, when } from '../format'
import { useEnv, usePageTitle } from '../page'

export const AUDIT_PAGE_SIZE = 50

function Verdict({ v }: { v: AuditVerdict }) {
  if (v.firstBadSeq === null)
    return (
      <p className="verdict verdict-good" role="status">
        The chain checks out: {v.rowsChecked} {v.rowsChecked === 1 ? 'row' : 'rows'}, newest hash {v.lastHash === null ? 'none (the log is empty)' : shortHash(v.lastHash)}
        , checked {when(v.checkedUtc)}.
      </p>
    )
  return (
    <p className="verdict verdict-bad" role="alert">
      Row {v.firstBadSeq} has been changed since it was written: its hashes don't match. Don't trust rows from {v.firstBadSeq}{' '}
      on, and see Doc 10, 10.4. Checked {when(v.checkedUtc)}.
    </p>
  )
}

function Row({ r, bad }: { r: AuditEntry; bad: boolean }) {
  return (
    <tr data-testid={`audit-row-${r.seq}`} className={bad ? 'row-bad' : undefined}>
      <th scope="row" className="number">
        {r.seq}
      </th>
      <td>{when(r.occurredUtc)}</td>
      <td>{codeWords(r.actor)}</td>
      <td>
        <Code code={r.action} />
      </td>
      <td>{r.env === null ? 'All' : ENV_NAME[r.env]}</td>
      <td>{r.entityType === null ? '' : keyWords(r.entityType)}</td>
      <td className="details">
        <Details details={r.details} />
      </td>
      <td className="hash" title={r.rowHash}>
        <code>{shortHash(r.rowHash)}</code>
      </td>
    </tr>
  )
}

/** A code in words, with the code as stored under it, as the logs and the 5:00 PM summary spell it. */
function Code({ code }: { code: string }) {
  const words = codeWords(code)
  if (words === code) return <>{code}</>
  return (
    <>
      <span className="said">{words}</span>
      <code className="code">{code}</code>
    </>
  )
}

/** A row's details as "what: value" pairs, with the JSON as stored a click away. */
function Details({ details }: { details: string | null }) {
  if (details === null) return null
  const pairs = detailPairs(details)
  if (pairs === null) return <span className="raw">{details}</span>
  return (
    <>
      {pairs.length > 0 && (
        <dl className="pairs">
          {pairs.map((p, i) => (
            <div key={i}>
              <dt>{p.key}</dt>
              <dd>{p.value}</dd>
            </div>
          ))}
        </dl>
      )}
      <details className="raw-json">
        <summary>As stored</summary>
        <code>{details}</code>
      </details>
    </>
  )
}

export function Audit() {
  const env = useEnv()
  usePageTitle(env, 'Audit')
  const api = useApi()
  // The row the list starts from: null for the newest, otherwise the row someone asked to see.
  const [from, setFrom] = useState<number | null>(null)
  const [rowText, setRowText] = useState('')
  const log = useInfiniteQuery({
    queryKey: ['audit', from],
    initialPageParam: from === null ? null : String(from + 1),
    queryFn: ({ pageParam }) =>
      api.get<AuditPage>(`/api/v1/audit?limit=${AUDIT_PAGE_SIZE}${pageParam === null ? '' : `&before=${pageParam}`}`),
    getNextPageParam: (last: AuditPage): string | null => last.nextCursor,
  })
  const check = useMutation({ mutationFn: () => api.post<AuditVerdict>('/api/v1/audit/verify') })
  const bad = check.data?.firstBadSeq ?? null
  const rows = log.data?.pages.flatMap((p) => p.rows) ?? []

  function goTo(e: FormEvent) {
    e.preventDefault()
    const n = Number(rowText)
    if (Number.isInteger(n) && n >= 1) setFrom(n)
  }

  return (
    <section>
      <h1>Audit log</h1>
      <p className="quiet">
        One log for all three environments, newest first. Each hash shows its first 16 digits, as the 5:00 PM summary
        does; point at one for all of it.
      </p>
      <div className="toolbar">
        <button type="button" onClick={() => check.mutate()} disabled={check.isPending}>
          {check.isPending ? 'Checking…' : 'Check the chain'}
        </button>
        <form onSubmit={goTo} aria-label="Go to a row">
          <label>
            Row number
            <input inputMode="numeric" pattern="[0-9]*" value={rowText} onChange={(e) => setRowText(e.target.value)} />
          </label>
          <button type="submit">Show</button>
        </form>
        {from !== null && (
          <button type="button" onClick={() => setFrom(null)}>
            Back to the newest
          </button>
        )}
      </div>
      {check.isError && <ProblemNote error={check.error} />}
      {check.data !== undefined && <Verdict v={check.data} />}
      {log.isPending ? (
        <p className="quiet">Loading…</p>
      ) : log.isError && rows.length === 0 ? (
        <ProblemNote error={log.error} />
      ) : rows.length === 0 ? (
        <p>{from === null ? 'The audit log is empty.' : `There's no row ${from} or older.`}</p>
      ) : (
        <>
          <table className="grid audit">
            <thead>
              <tr>
                <th scope="col" className="number">
                  Row
                </th>
                <th scope="col">When</th>
                <th scope="col">Actor</th>
                <th scope="col">Action</th>
                <th scope="col">Environment</th>
                <th scope="col">Entity</th>
                <th scope="col">Details</th>
                <th scope="col">Hash</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <Row key={r.seq} r={r} bad={bad !== null && r.seq >= bad} />
              ))}
            </tbody>
          </table>
          {log.isFetchNextPageError && <ProblemNote error={log.error} />}
          {log.hasNextPage && (
            <button type="button" onClick={() => void log.fetchNextPage()} disabled={log.isFetchingNextPage}>
              {log.isFetchingNextPage ? 'Loading…' : 'Show older'}
            </button>
          )}
        </>
      )}
    </section>
  )
}
