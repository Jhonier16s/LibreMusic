import { useEffect, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { Disc3 } from 'lucide-react'
import type { Track } from './track'

const demo = (t: Track) => t.title === 'Orillas de luz' && t.artist === 'LibreMusic'

export function Art({track}: {track: Track}) {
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
