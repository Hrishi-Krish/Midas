import { useEffect, useState } from 'react'

type Row = { id: number; title: string }

// {{title}}
export function {{name}}() {
  const [rows, setRows] = useState<Row[] | null>(null)
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    fetch('/api/{{module}}')
      .then((r) => r.json())
      .then((d) => setRows(d.rows))
      .catch(() => setFailed(true))
  }, [])
  if (failed) return <p>This could not be loaded. Try again.</p>
  if (!rows) return <p>Loading…</p>
  if (!rows.length) return <p>Nothing here yet.</p>
  return (
    <ul>
      {rows.map((r) => (
        <li key={r.id}>{r.title}</li>
      ))}
    </ul>
  )
}
