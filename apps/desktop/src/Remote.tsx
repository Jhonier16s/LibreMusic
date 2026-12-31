import { useEffect, useRef, useState } from 'react'
import { Channel, invoke } from '@tauri-apps/api/core'
import { Download, Globe, Music2, Play, Search, X } from 'lucide-react'

type FileResult = { id: string; name: string; peer: string; size: number }
const states = {
  pending: 'Solicitando', queued: 'En cola', downloading: 'Descargando',
  verifying: 'Verificando FLAC', ready: 'En tu biblioteca', failed: 'No se pudo importar',
}
type Transfer = Omit<FileResult, 'peer'> & {
  state: keyof typeof states; received: number; track_id: number | null; message: string | null
}
const size = (n: number) => `${(n / 1048576).toLocaleString('es', {maximumFractionDigits: 1})} MB`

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
        const ready = items.filter(t => t.state === 'ready' && !imported.has(t.id))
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

export function Remote({ view, query, transfers, showDownloads, play }: {
  view: 'results' | 'downloads' | null
  query: string
  transfers: ReturnType<typeof useTransfers>
  showDownloads: () => void
  play: (id: number) => void
}) {
  const { jobs, connected } = transfers
  const [files, setFiles] = useState<FileResult[]>([])
  const [term, setTerm] = useState('')
  const [busy, setBusy] = useState(false)
  const [sending, setSending] = useState(false)
  const [error, setError] = useState('')
  const [chosen, setChosen] = useState<FileResult>()
  const consent = useRef<HTMLDialogElement>(null)

  async function search() {
    if (busy || query.trim().length < 3) return
    setBusy(true); setFiles([]); setError(''); setTerm(query.trim())
    try { setFiles(await invoke<FileResult[]>('remote_search', {q: query.trim()})) }
    catch (e) { setError(String(e)) }
    finally { setBusy(false) }
  }

  async function download() {
    if (!chosen || sending) return
    setSending(true); setError('')
    try {
      await invoke('remote_download', {request: {id: chosen.id, authorized: true}})
      showDownloads()
    } catch (e) { setError(String(e)) }
    finally { consent.current?.close(); setSending(false) }
  }

  if (!view) return null
  if (view === 'downloads') return <>
    <h2>Descargas</h2>
    {!connected && <p role="status">Reconectando con el servidor local…</p>}
    {!jobs.length && <p className="empty">Aquí verás el progreso de los FLAC que descargues desde «Buscar en red».</p>}
    <div className="remote-list">{jobs.map(t => {
      const percent = Math.floor(100*t.received/t.size)
      const active = !['ready','failed'].includes(t.state)
      return <div className="transfer" key={t.id}>
        <Music2/>
        <div><strong title={t.name}>{t.name}</strong>
          <span>{t.message || states[t.state]} · {size(t.size)} {active && ` · ${percent}%`}</span>
          {active && <progress aria-label={t.name} max={t.size} value={t.received}/>}
        </div>
        {t.state==='ready' && t.track_id && <button className="primary" onClick={()=>play(t.track_id!)}><Play/>Reproducir</button>}
      </div>
    })}</div>
  </>
  return <>
    <h2>Buscar en red</h2>
    <form id="remote-form" className="remote-form" onSubmit={e=>{e.preventDefault();void search()}}>
      <p>Escribe al menos tres caracteres. Solo se envía la consulta a Soulseek cuando pulsas Buscar.</p>
      <button className="primary" disabled={busy || query.trim().length<3}><Search/>{busy?'Buscando…':'Buscar FLAC'}</button>
    </form>
    {error ? <div role="alert">{error}</div>
      : busy ? <p role="status">Esperando respuestas de la red…</p>
      : term && <p className="remote-count">{files.length ? `${files.length} resultados` : 'No encontramos archivos FLAC'} para «{term}»</p>}
    <div className="remote-list">{files.map(file => {
      const job = jobs.find(t=>t.id===file.id)
      return <div key={file.id} className="transfer">
        <Globe/>
        <div><strong title={file.name}>{file.name}</strong><span>{file.peer} · {size(file.size)}</span></div>
        {job ? <button onClick={showDownloads}>{states[job.state]}</button> :
          <button onClick={()=>{setChosen(file); consent.current?.showModal()}}><Download/>Descargar</button>}
      </div>
    })}</div>
    <dialog ref={consent} aria-labelledby="confirm-title" onCancel={e=>{if(sending)e.preventDefault()}}>
      <h2 id="confirm-title">Descargar FLAC<button title="Cancelar" disabled={sending} onClick={()=>consent.current?.close()}><X/></button></h2>
      <p>{chosen?.name}</p>
      <p className="my-4">Confirma que tienes permiso para descargar este archivo. Podrás reproducirlo cuando termine la verificación.</p>
      <button className="primary" disabled={sending} onClick={download}>{sending?'Solicitando…':'Tengo permiso, descargar'}</button>
    </dialog>
  </>
}
