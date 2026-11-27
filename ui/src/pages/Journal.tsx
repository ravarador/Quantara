import { useParams } from 'react-router'

export function Journal() {
  const { day } = useParams()
  return <h1>Journal {day ?? 'today'}</h1>
}
