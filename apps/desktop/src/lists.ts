export type Playlist = { id: string; name: string; ids: number[] }
export type Collection = { playlists: Playlist[]; queue: number[] | null }
export const storageKey = 'libremusic.lists.v1'

function validIds(ids: unknown): ids is number[] {
  return Array.isArray(ids) && ids.every(Number.isSafeInteger) && new Set(ids).size === ids.length
}

export function readLists(value: string | null): Collection {
  if (value === null) return { playlists: [], queue: null }
  const data = JSON.parse(value)
  if (!Array.isArray(data?.playlists) || !data.playlists.every((p: Playlist) =>
    typeof p?.id === 'string' && typeof p.name === 'string' && validIds(p.ids)
  ) || !(data.queue === null || validIds(data.queue))) {
    throw new Error('Formato de listas desconocido')
  }
  return data
}

export function saveName(lists: Playlist[], id: string, input: string, trackId?: number) {
  const name = input.trim().normalize()
  if (!name || name.length > 80) throw new Error('Escribe un nombre de hasta 80 caracteres.')
  if (lists.some(p => p.id !== id && p.name.toLocaleLowerCase('es') === name.toLocaleLowerCase('es'))) {
    throw new Error('Ya existe una playlist con ese nombre.')
  }
  return lists.some(p => p.id === id)
    ? lists.map(p => p.id === id ? {...p,name} : p)
    : [...lists, {id,name,ids:trackId === undefined ? [] : [trackId]}]
}

export function move(ids: number[], id: number, offset: number) {
  const from = ids.indexOf(id)
  const to = from + offset
  if (from < 0 || to < 0 || to >= ids.length) return ids
  const result = [...ids]
  result.splice(from,1)
  result.splice(to,0,id)
  return result
}

export function enqueue(ids: number[], id: number, after?: number) {
  if (id === after) return ids
  const result = ids.filter(n => n !== id)
  const position = after === undefined ? result.length : result.indexOf(after)+1
  result.splice(position,0,id)
  return result
}
