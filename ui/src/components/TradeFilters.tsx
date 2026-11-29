// The filters above the journal and the review: one row, dates first (Doc 4's from, to, strategy and symbol). They
// live in the page's address, so the journal and the review open on the same trades, and a filtered page can be
// bookmarked.
import { useState, type FormEvent } from 'react'
import { useSearchParams } from 'react-router'
import { FILTER_KEYS, filtersFrom, GROUP_BY, groupByFrom, type Filters } from '../trades'

export function TradeFilterForm({ withGroupBy = false }: { withGroupBy?: boolean }) {
  const [params, setParams] = useSearchParams()
  const applied = filtersFrom(params)
  const [draft, setDraft] = useState<Filters>(applied)
  const [groupBy, setGroupBy] = useState(groupByFrom(params))
  const [seen, setSeen] = useState(params.toString())
  // The address the form itself last sent. The router shows it a render or more later, so what is typed meanwhile
  // must not be reset to it.
  const [sent, setSent] = useState<string | null>(null)
  if (params.toString() !== seen) {
    setSeen(params.toString())
    setSent(null)
    // The address changed from outside the form (a link, the back button): show what it holds now.
    if (params.toString() !== sent) {
      setDraft(applied)
      setGroupBy(groupByFrom(params))
    }
  }

  const apply = (e: FormEvent) => {
    e.preventDefault()
    const next = new URLSearchParams()
    for (const k of FILTER_KEYS) {
      const v = draft[k].trim()
      if (v !== '') next.set(k, k === 'strategy' || k === 'symbol' ? v.toUpperCase() : v)
    }
    if (withGroupBy) next.set('groupBy', groupBy)
    go(next)
  }
  const clear = () => {
    const next = new URLSearchParams()
    if (withGroupBy) next.set('groupBy', groupBy)
    go(next)
  }
  // The form's own change of address: the fields show what it sent at once, and what is typed before the page
  // catches up stays typed.
  const go = (next: URLSearchParams) => {
    setSent(next.toString())
    setDraft(filtersFrom(next))
    setParams(next)
  }
  const field = (k: keyof Filters) => ({
    value: draft[k],
    onChange: (e: { target: { value: string } }) => setDraft({ ...draft, [k]: e.target.value }),
  })

  return (
    <form className="filters" aria-label="Filters" onSubmit={apply}>
      <label>
        Closed from
        <input type="date" name="from" {...field('from')} />
      </label>
      <label>
        to
        <input type="date" name="to" {...field('to')} />
      </label>
      <label>
        Strategy
        <input name="strategy" placeholder="Any, or ORB" autoCapitalize="characters" spellCheck={false} {...field('strategy')} />
      </label>
      <label>
        Stock
        <input name="symbol" placeholder="Any, or AAPL" autoCapitalize="characters" spellCheck={false} {...field('symbol')} />
      </label>
      {withGroupBy && (
        <label>
          Group by
          <select name="groupBy" value={groupBy} onChange={(e) => setGroupBy(e.target.value as typeof groupBy)}>
            {GROUP_BY.map((g) => (
              <option key={g.key} value={g.key}>
                {g.label}
              </option>
            ))}
          </select>
        </label>
      )}
      <div className="filter-buttons">
        <button type="submit">Show</button>
        <button type="button" onClick={clear}>
          Clear filters
        </button>
      </div>
    </form>
  )
}
