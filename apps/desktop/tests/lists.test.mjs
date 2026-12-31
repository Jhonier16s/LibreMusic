import { test } from 'node:test'
import assert from 'node:assert/strict'
import { enqueue, move, readLists, saveName } from '../src/features/library/lists.ts'

test('crear, renombrar y recargar conserva canciones y orden', () => {
  const first = saveName([], 'a', '  Costa ', 5)
  const playlists = saveName(first, 'a', 'Mar')
  assert.equal(first[0].name,'Costa')
  const state = readLists(JSON.stringify({playlists,queue:[5,2]}))
  assert.deepEqual(state, {playlists:[{id:'a',name:'Mar',ids:[5]}],queue:[5,2]})
  assert.throws(()=>saveName(playlists, 'b', ' mar '))
  assert.throws(()=>saveName(playlists, 'b', ' '))
})
test('cola vacía explícita no se confunde con el primer arranque', () => {
  assert.equal(readLists(null).queue,null)
  assert.deepEqual(readLists('{"queue":[],"playlists":[]}').queue,[])
  assert.throws(()=>readLists('{"queue":[1,1],"playlists":[]}'))
  assert.throws(()=>readLists('invalid'))
})
test('mover y reproducir después no duplican ni mutan la lista original', () => {
  const ids = [1,2,3]
  assert.deepEqual(move(ids,1,-1),ids)
  assert.deepEqual(move(ids,3,-1),[1,3,2])
  assert.deepEqual(enqueue(ids,1,2),[2,1,3])
  assert.deepEqual(enqueue(ids,4),[1,2,3,4])
  assert.deepEqual(enqueue(ids,2,2),ids)
  assert.deepEqual(ids,[1,2,3])
})
