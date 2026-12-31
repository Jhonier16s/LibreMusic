import { useEffect, useMemo, useRef, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { invoke } from '@tauri-apps/api/core'
import { useVirtualizer } from '@tanstack/react-virtual'
import {
  AudioLines, Clock3, Disc3, Heart, House, ListMusic, Mic2, Music2, Pause, Play,
  RefreshCw, Repeat, Repeat1, Search, Shuffle, SkipBack, SkipForward, Volume2, VolumeX, X,
  ArrowDown, ArrowUp, Ellipsis, ListPlus, Pencil, Plus, Trash2, ListEnd, Download, Globe
} from 'lucide-react'
import { enqueue, move, readLists, saveName, storageKey, type Collection } from './lists'
import { Remote, useTransfers, type Transfer } from './Remote'
import './style.css'

type Track = {
  id: number; title: string; artist: string; album: string; album_id: number
  duration_secs: number; bit_depth: number; sample_rate: number
}
type Snapshot = { state: string; position: number; error: string | null; duration?: number }
const pages = { Inicio: House, Canciones: Music2, Álbumes: Disc3, Artistas: Mic2, Favoritos: Heart, Playlists: ListMusic, Cola: ListEnd, Descargas: Download }
type Page = keyof typeof pages
const time = (s: number) => `${Math.floor(s/60)}:${String(Math.floor(s%60)).padStart(2,'0')}`
const quality = (t: Track) => `FLAC · ${t.bit_depth} bits / ${(t.sample_rate/1000).toLocaleString('es')} kHz`
const demo = (t: Track) => t.title === 'Orillas de luz' && t.artist === 'LibreMusic'
const key = 'libremusic.favorites'

function Art({track}: {track: Track}) {
  const [src, setSrc] = useState('')
  useEffect(() => {
    let active = true, url = ''
    setSrc('')
    invoke<ArrayBuffer>('cover', {id: track.album_id}).then(data => {
      if (active) {
        url = URL.createObjectURL(new Blob([data],{type:'image/webp'}))
        setSrc(url)
      }
    }).catch(() => {})
    return () => { active = false; if (url) URL.revokeObjectURL(url) }
  }, [track.album_id])
  return src || demo(track) ? <img alt="" src={src || '/orillas.webp'}/> : <span className="placeholder"><Disc3/></span>
}

function App() {
  const [tracks, setTracks] = useState<Track[]>([])
  const [page, setPage] = useState<Page>('Inicio')
  const [query,setQuery] = useState('')
  const [network,setNetwork] = useState(false)
  const [group,setGroup] = useState('')
  const [busy,setBusy] = useState(true)
  const [error,setError] = useState('')
  const [favorites,setFavorites] = useState<number[]>(() => {
    try {
      const parsed = JSON.parse(localStorage.getItem(key) || '[]')
      return Array.isArray(parsed) && parsed.every(Number.isSafeInteger) ? parsed : []
    } catch { return [] }
  })
  const [current,setCurrent] = useState<Track>()
  const [collection,setCollection] = useState<Collection | null>(() => {
    try { return readLists(localStorage.getItem(storageKey)) } catch { return null }
  })
  const playlists = collection?.playlists ?? []
  const [selected,setSelected] = useState('')
  const [mode,setMode] = useState<'create'|'rename'|'delete'|'actions'|'clear'>('actions')
  const [target,setTarget] = useState<Track>()
  const [name,setName] = useState('')
  const [problem,setProblem] = useState('')
  const dialog = useRef<HTMLDialogElement>(null)
  useEffect(() => {
    if (mode==='create' || mode==='rename') dialog.current?.querySelector('input')?.focus()
  }, [mode])
  const [snapshot,setSnapshot] = useState<Snapshot>({state:'Stopped',position:0,error:null})
  const [volume,setVolume] = useState(1)
  const [repeat,setRepeat] = useState(0)
  const [shuffle,setShuffle] = useState(false)
  const [seek,setSeek] = useState<number>()
  const [muted,setMuted] = useState(false)
  const scroll = useRef<HTMLDivElement>(null)
  const search = useRef<HTMLInputElement>(null)
  const generation = useRef(0)
  const polling = useRef(false)
  const playing = ['Playing','Buffering'].includes(snapshot.state)
  const index = useMemo(()=>new Map(tracks.map(t=>[t.id,t])),[tracks])
  const resolve = (ids: number[]) => ids.map(id=>index.get(id)).filter((t): t is Track=>!!t)
  const list = useMemo(()=>collection?.queue ? resolve(collection.queue) : tracks,[collection?.queue,tracks])
  const featured = current ?? list[0] ?? tracks[0]
  const term = network ? '' : query.trim().toLocaleLowerCase()
  const remoteView = network ? 'results' : !term && page==='Descargas' ? 'downloads' : null
  const inQueue = !term && page==='Cola'
  const inLists = !term && page==='Playlists'
  const playlist = inLists ? playlists.find(p=>p.id===selected) : undefined
  const groupBy = (t: Track) => page === 'Álbumes' ? t.album : t.artist
  const grouped = !term && ['Álbumes','Artistas'].includes(page)
  const rows = term ? tracks.filter(t => `${t.title} ${t.artist} ${t.album}`.toLocaleLowerCase().includes(term))
    : page === 'Favoritos' ? tracks.filter(t => favorites.includes(t.id))
    : playlist ? resolve(playlist.ids)
    : inQueue ? list : grouped && group ? tracks.filter(t => groupBy(t) === group) : tracks
  const virtual = useVirtualizer({count:rows.length, getScrollElement:()=>scroll.current, estimateSize:()=>66, overscan:6})
  const home = !term && page === 'Inicio'

  async function load(scan = false) {
    setBusy(true)
    setError('')
    try { setTracks(await invoke<Track[]>('library',{scan})) }
    catch (e) { setError(String(e)) }
    finally { setBusy(false) }
  }
  useEffect(() => { void load() }, [])
  const transfers = useTransfers(()=>void load())
  const [pendingListen, setPendingListen] = useState<string>()
  const [listening, setListening] = useState<Transfer>()
  useEffect(()=>{
    const job = transfers.jobs.find(t=>t.id===pendingListen && t.temporary)
    if (!job) return
    if (job.state==='failed') setPendingListen(undefined)
    if (job.state!=='ready') return
    setPendingListen(undefined)
    setCurrent(undefined); setSeek(undefined); setError('')
    setListening(job)
    setSnapshot({state:'Buffering',position:0,error:null})
    void command('listen',job.id)
  },[pendingListen, transfers.jobs])
  useEffect(()=>{
    if (!listening) return
    return ()=>{void invoke('release_listen',{id:listening.id}).catch(e=>setError(String(e)))}
  },[listening])
  function endListen() {
    setSnapshot({state:'Stopped',position:0,error:null})
    setListening(undefined); setSeek(undefined); void command('stop')
  }
  useEffect(() => { scroll.current?.scrollTo(0,0) },[query,page,group,selected])
  function navigate(p: Page) { setPage(p); setNetwork(false); setQuery(''); setGroup(''); setSelected('') }
  function save(changes: Partial<Collection>) {
    if (!collection) { setError('No se pudieron leer tus listas locales. No se sobrescribieron.'); return false }
    const next = {...collection,...changes}
    try { localStorage.setItem(storageKey,JSON.stringify(next)) }
    catch { setProblem('No se pudo guardar. Comprueba el espacio disponible.'); setError('No se pudo guardar la lista.'); return false }
    setCollection(next)
    dialog.current?.close()
    return true
  }
  function open(action: typeof mode, track?: Track) {
    setProblem(''); setTarget(track); setMode(action)
    setName(action==='rename' && playlist ? playlist.name : '')
    dialog.current?.showModal()
  }
  function submitName() {
    const id = mode==='rename' && playlist ? playlist.id : crypto.randomUUID()
    try {
      if (save({playlists:saveName(playlists,id,name,target?.id)})) {
        navigate('Playlists'); setSelected(id)
      }
    } catch(e) { setProblem((e as Error).message) }
  }
  function editPlaylist(id:string, ids:number[]) {
    return save({playlists:playlists.map(p=>p.id===id?{...p,ids}:p)})
  }
  function editQueue(queue:number[]) {
    if (!save({queue})) return
    if (current && !queue.includes(current.id)) {
      setCurrent(undefined); setSeek(undefined); void command('stop')
    }
  }
  function editRows(ids:number[]) {
    if (playlist) editPlaylist(playlist.id,ids)
    else editQueue(ids)
  }
  function like(id: number) {
    const next = favorites.includes(id) ? favorites.filter(n=>n!==id) : [...favorites,id]
    localStorage.setItem(key,JSON.stringify(next))
    setFavorites(next)
  }
  async function command(op:string,value?:number|string) {
    const token = op === 'status' ? generation.current : ++generation.current
    try {
      const result = await invoke<Snapshot>('player',{cmd:{op,value}})
      if (token === generation.current) {
        setSnapshot(result)
        if (result.error) setError(result.error)
      }
    } catch(e) {
      if (token !== generation.current) return
      setError(String(e))
      if (op==='listen') endListen()
    }
  }
  function play(t: Track, order = list) {
    setPendingListen(undefined); setListening(undefined)
    setCurrent(t); setSeek(undefined); setError('')
    if (order!==list || !list.length || collection?.queue===null)
      save({queue:(order.length?order:tracks).map(track=>track.id)})
    void command('play',t.id)
  }
  function toggle() {
    if (playing) void command('pause')
    else if (snapshot.state === 'Paused') void command('resume')
    else if (!listening && featured) play(featured)
  }
  function skip(step:number, auto=false) {
    if (!featured || !list.length) return
    const i = list.findIndex(t=>t.id===featured.id)
    if (auto && repeat===2) return play(featured)
    if (auto && !repeat && i===list.length-1) return
    const offset = shuffle && list.length>1 ? 1+Math.floor(Math.random()*(list.length-1)) : step
    play(list[(i+offset+list.length)%list.length])
  }
  useEffect(() => {
    if (listening && ['Finished','Failed'].includes(snapshot.state)) { endListen(); return }
    if (snapshot.state === 'Finished') { skip(1,true); return }
    if (!playing) return
    const timer = window.setInterval(async () => {
      if (polling.current) return
      polling.current = true
      try { await command('status') } finally { polling.current = false }
    },300)
    return () => clearInterval(timer)
  },[snapshot.state,current,listening])
  useEffect(() => {
    const keydown = (e:KeyboardEvent) => {
      if (e.ctrlKey && e.key==='f') { e.preventDefault(); search.current?.focus() }
      if (e.code==='Space' && e.target===document.body) { e.preventDefault(); toggle() }
    }
    window.addEventListener('keydown',keydown)
    return ()=>window.removeEventListener('keydown',keydown)
  })
  function favorite(t: Track) {
    const liked = favorites.includes(t.id)
    return <button title={liked?'Quitar de favoritos':'Añadir a favoritos'} aria-pressed={liked}
      onClick={()=>like(t.id)}><Heart fill={liked?'currentColor':'none'}/></button>
  }
  const position = seek ?? snapshot.position
  const duration = (listening ? snapshot.duration : featured?.duration_secs) || 0
  const level = muted ? 0 : volume
  const ids = playlist?.ids ?? list.map(t=>t.id)
  const queueIds = list.map(t=>t.id)
  const editable = !!playlist || inQueue
  return <div className="shell">
    <aside className="flex flex-col">
      <div className="brand"><AudioLines size={31}/>LibreMusic</div>
      <nav>{(Object.keys(pages) as Page[]).map(p=>{
        const Icon = pages[p]
        return <button key={p} aria-current={!network && !term && page===p?'page':undefined} onClick={()=>navigate(p)}><Icon/>{p}</button>
      })}</nav>
      <button className="scan" disabled={busy} onClick={()=>load(true)}><RefreshCw className={busy?'animate-spin':''}/>{busy?'Leyendo…':'Actualizar biblioteca'}</button>
    </aside>
    <main>
      <header className="flex items-center justify-between gap-5">
        <label className="search"><Search/><input ref={search} aria-label="Buscar" form={network?'remote-form':undefined} maxLength={120} placeholder={network?'Buscar FLAC en Soulseek':'Buscar canciones, álbumes o artistas'} value={query} onChange={e=>setQuery(e.target.value)}/>
          {query ? <button title="Borrar búsqueda" onClick={()=>setQuery('')}><X/></button>:<kbd>Ctrl F</kbd>}</label>
        <button className="network" aria-pressed={network} onClick={()=>{setNetwork(!network);search.current?.focus()}}><Globe/>{network?'Mi biblioteca':'Buscar en red'}</button>
      </header>
      {error && <div role="alert">{error}<button title="Cerrar" onClick={()=>setError('')}><X/></button></div>}
      <Remote view={remoteView} query={query} transfers={transfers} showDownloads={()=>navigate('Descargas')}
        listen={setPendingListen} listening={listening?.id}
        play={id=>{
          const song=index.get(id)
          if (!song) return setError('Pista no disponible. Actualiza la biblioteca.')
          play(song,tracks);navigate('Inicio')
        }}/>
      {!remoteView && <>
      {home && !listening && featured && <section className="feature">
        <h1>{featured.title}</h1>
        <p>{featured.artist} · {featured.album}</p>
        <div className="flex items-center gap-4">
          <button className="primary" onClick={toggle}>{playing?<Pause/>:<Play/>}{playing?'Pausar':snapshot.state==='Paused'?'Continuar':'Reproducir'}</button>
          {favorite(featured)}
        </div>
      </section>}
      <h2><span className="truncate">{term?'Resultados':home?'Tu biblioteca':playlist?.name || group || page}</span>
        {inLists && !playlist && <button onClick={()=>open('create')}><Plus/>Nueva playlist</button>}
        {playlist && <div className="tools">
          <button onClick={()=>setSelected('')}>Ver todas</button>
          <button title="Renombrar playlist" onClick={()=>open('rename')}><Pencil/></button>
          <button title="Eliminar playlist" onClick={()=>open('delete')}><Trash2/></button>
        </div>}
        {inQueue && !!list.length && <button onClick={()=>open('clear')}>Vaciar cola</button>}
        {group && !term && <button onClick={()=>setGroup('')}>Ver {page.toLowerCase()}</button>}
      </h2>
      {editable && !!rows.length && <div className="tools list-tools">
        <button className="primary" onClick={()=>play(rows[0],rows)}><Play/>Reproducir lista</button>
        <span>{rows.length} {rows.length===1?'canción':'canciones'} · {time(rows.reduce((s,t)=>s+t.duration_secs,0))}</span>
      </div>}
      {inLists && !playlist ? <div className="playlists">
        {!playlists.length && <p className="empty">Crea tu primera playlist y añade canciones desde el menú de cada pista.</p>}
        {playlists.map(p=>{
          const songs = resolve(p.ids)
          return <button key={p.id} className="name" onClick={()=>setSelected(p.id)}>
            {songs.length?<Art track={songs[0]}/>:<span className="placeholder"><ListMusic/></span>}
            <span><strong>{p.name}</strong>{songs.length} {songs.length===1?'canción':'canciones'}</span>
          </button>
        })}
      </div>
      : !rows.length ? <div className="empty">{busy?'Leyendo biblioteca…':!tracks.length?'Añade archivos FLAC a data/music y pulsa «Actualizar biblioteca».':term?'No encontramos coincidencias.':editable?'Abre el menú de una canción para añadirla aquí.':'Pulsa el corazón de una canción para guardarla aquí.'}
        {editable && <button className="block mt-4 text-white" onClick={()=>navigate('Canciones')}>Ver canciones</button>}</div>
      : grouped && !group ? <div className="groups">{[...new Map(rows.map(t=>[groupBy(t),t])).values()].map(t=>
          <button key={groupBy(t)} onClick={()=>setGroup(groupBy(t))}><Art track={t}/><strong>{groupBy(t)}</strong>{page==='Álbumes'&&t.artist}</button>)}</div>
      : <>
        <div className="line headings"><span>#</span><span>Título</span><span>Álbum</span><span>{editable?'Orden':'Calidad'}</span><Clock3 size={16}/></div>
        <div className="scroll" ref={scroll}>
          <div style={{height: virtual.getTotalSize(), position:'relative'}}>
            {virtual.getVirtualItems().map(item=>{
              const t=rows[item.index], active=t.id===current?.id
              return <div key={t.id} className={'line song'+(active?' active':'')} style={{top:item.start}}>
                <span>{active && playing?<AudioLines size={18}/>:item.index+1}</span>
                <button className="name" onClick={()=>active && (playing || snapshot.state==='Paused')?toggle():play(t,rows)}>
                  <Art track={t}/><span><strong>{t.title}</strong>{t.artist}</span>
                </button>
                <span>{t.album}</span>
                {editable?<div className="tools">
                  <button title="Subir" disabled={!item.index} onClick={()=>editRows(move(ids,t.id,-1))}><ArrowUp/></button>
                  <button title="Bajar" disabled={item.index===rows.length-1} onClick={()=>editRows(move(ids,t.id,1))}><ArrowDown/></button>
                  <button title={playlist?'Quitar de la playlist':active?'Quitar de la cola y detener':'Quitar de la cola'}
                    onClick={()=>editRows(ids.filter(id=>id!==t.id))}><X/></button>
                </div>:<span>{quality(t)}</span>}
                <span>{time(t.duration_secs)}</span>{favorite(t)}
                <button title={`Opciones de ${t.title}`} onClick={()=>open('actions',t)}><Ellipsis/></button>
              </div>
            })}
          </div>
        </div>
      </>}
      </>}
    </main>
    <dialog ref={dialog} aria-labelledby="dialog-name" onClose={()=>setTarget(undefined)}>
      <h2 id="dialog-name"><span className="truncate">{mode==='actions'?target?.title:mode==='create'?'Nueva playlist':mode==='rename'?'Renombrar playlist':mode==='clear'?'¿Vaciar la cola?':'¿Eliminar la playlist?'}</span>
        <button title="Cerrar" onClick={()=>dialog.current?.close()}><X/></button>
      </h2>
      {mode==='actions' && target && <div className="choices">
        {current && current.id!==target.id && <button onClick={()=>editQueue(enqueue(queueIds,target.id,current.id))}><ListPlus/>Reproducir después</button>}
        <button disabled={current?.id===target.id || queueIds.at(-1)===target.id}
          onClick={()=>editQueue(enqueue(queueIds,target.id))}><ListEnd/>{queueIds.includes(target.id)?queueIds.at(-1)===target.id?'Ya está al final de la cola':'Mover al final de la cola':'Añadir a la cola'}</button>
        <p>Añadir a una playlist</p>
        <button onClick={()=>open('create',target)}><Plus/>Nueva playlist</button>
        {playlists.map(p=><button key={p.id} disabled={p.ids.includes(target.id)}
          onClick={()=>editPlaylist(p.id,[...p.ids,target.id])}><ListMusic/><span className="truncate">{p.name}</span>{p.ids.includes(target.id)&&' · Añadida'}</button>)}
      </div>}
      {(mode==='create' || mode==='rename') && <form onSubmit={e=>{e.preventDefault();submitName()}}>
        <input key={mode} aria-label="Nombre de la playlist" required maxLength={80}
          placeholder="Nombre de la playlist" value={name} onChange={e=>setName(e.target.value)}/>
        <button className="primary" disabled={!name.trim()}>{mode==='rename'?'Guardar':target?'Crear y añadir':'Crear playlist'}</button>
      </form>}
      {(mode==='delete' || mode==='clear') && <>
        <p>{mode==='clear'?'Se detendrá la reproducción.':`Se eliminará «${playlist?.name}».`} Los archivos de música se conservarán.</p>
        <button className="danger" onClick={()=>{
          if (mode==='clear') editQueue([])
          else if (save({playlists:playlists.filter(p=>p.id!==selected)})) setSelected('')
        }}>{mode==='clear'?'Vaciar cola':'Eliminar playlist'}</button>
      </>}
      {problem && <p role="alert">{problem}</p>}
    </dialog>
    <footer>
      <div className="name">{listening
        ? <><Globe/><span><strong>{listening.name}</strong>Escucha temporal</span><button title="Terminar escucha" aria-label="Terminar escucha" onClick={endListen}><X/></button></>
        : featured && <><Art track={featured}/><span><strong>{featured.title}</strong>{featured.artist}</span>{favorite(featured)}</>}</div>
      <div>
        <div className="transport">
          <button title="Aleatorio" aria-pressed={shuffle} onClick={()=>setShuffle(!shuffle)}><Shuffle/></button>
          <button title="Anterior" disabled={!featured} onClick={()=>skip(-1)}><SkipBack/></button>
          <button className="primary round" title={playing?'Pausar':'Reproducir'} disabled={!featured && !listening} onClick={toggle}>{playing?<Pause/>:<Play/>}</button>
          <button title="Siguiente" disabled={!featured} onClick={()=>skip(1)}><SkipForward/></button>
          <button title={['Sin repetición','Repetir cola','Repetir pista'][repeat]} aria-pressed={repeat!==0} onClick={()=>setRepeat((repeat+1)%3)}>{repeat===2?<Repeat1/>:<Repeat/>}</button>
        </div>
        <div className="timeline">{time(position)}
          <input type="range" aria-label="Posición" disabled={(!current && !listening) || !duration || snapshot.state==='Finished'} min="0" max={duration} step="0.1" value={position}
            onChange={e=>setSeek(+e.target.value)} onPointerCancel={()=>setSeek(undefined)}
            onPointerUp={e=>{void command('seek',+e.currentTarget.value);setSeek(undefined)}}
            onKeyUp={e=>{void command('seek',+e.currentTarget.value);setSeek(undefined)}}/>
          {time(duration)}</div>
      </div>
      <div className="flex items-center justify-end gap-2">
        <button title="Ver cola" onClick={()=>navigate('Cola')}><ListMusic/></button>
        <button title={muted?'Activar sonido':'Silenciar'} onClick={()=>{setMuted(!muted);void command('volume',muted?volume:0)}}>{level?<Volume2/>:<VolumeX/>}</button>
        <input aria-label="Volumen" type="range" min="0" max="1" step="0.01" value={level} onChange={e=>{setVolume(+e.target.value);setMuted(false);void command('volume',+e.target.value)}}/>
      </div>
    </footer>
  </div>
}

createRoot(document.getElementById('root')!).render(<App/>)
