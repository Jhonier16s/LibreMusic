import { useEffect, useState } from 'react'
import { Channel, invoke } from '@tauri-apps/api/core'

export type FileResult = { id: string; name: string; peer: string; size: number }
export const states = {
  pending: 'Solicitando', queued: 'En cola', downloading: 'Descargando',
  verifying: 'Verificando FLAC', ready: 'En tu biblioteca', failed: 'No se pudo importar',
}
export type Transfer = Omit<FileResult, 'peer'> & {
  temporary: boolean
  state: keyof typeof states; received: number; track_id: number | null; message: string | null
}

export function useTransfers(refresh: () => void) {
  const [jobs, setJobs] = useState<Transfer[]>([])
  const [connected, setConnected] = useState(true)
  useEffect(() => {
    let disposed = false
    let retry: number | undefined
    const imported = new Set<string>()
    function connect() {
      const updates = new Channel<Transfer[]>()
      updates.onmessage = items => {
        if (disposed) return
        setConnected(true)
        setJobs(items)
        const ready = items.filter(t => !t.temporary && t.state === 'ready' && !imported.has(t.id))
        if (ready.length) {
          ready.forEach(t => imported.add(t.id))
          refresh()
        }
      }
      void invoke('remote_events', { updates }).catch(() => {}).finally(() => {
        if (disposed) return
        setConnected(false)
        retry = window.setTimeout(connect, 4000)
      })
    }
    connect()
    return () => { disposed = true; clearTimeout(retry) }
  }, [])
  return { jobs, connected }
}
