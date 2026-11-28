// The `embed` fixture in the WebAssembly build: runs the statements of
// tests/embed_fixture.cypher and prints the checksum that
// `the_fixture_statements_give_the_pinned_vectors_through_json` in
// tests/embed.rs pins for native builds. The same checksum means the same
// 32-bit floats on both targets.
//
//   cargo build --release --target wasm32-unknown-unknown --lib
//   node bench/wasm/embed-check.mjs
import { readFileSync } from 'node:fs'

const root = new URL('../../', import.meta.url)
const bytes = readFileSync(new URL('target/wasm32-unknown-unknown/release/glider.wasm', root))
const { instance } = await WebAssembly.instantiate(bytes, {})
const e = instance.exports
const enc = new TextEncoder()
const dec = new TextDecoder()

function cstr(s) {
  const b = enc.encode(s)
  const p = e.glider_alloc(b.length + 1)
  const m = new Uint8Array(e.memory.buffer)
  m.set(b, p)
  m[p + b.length] = 0
  return [p, b.length + 1]
}
function take(p) {
  if (!p) return null
  const m = new Uint8Array(e.memory.buffer)
  let end = p
  while (m[end] !== 0) end++
  const s = dec.decode(m.subarray(p, end))
  e.glider_free(p)
  return s
}
function lastError() {
  const p = e.glider_last_error()
  if (!p) return 'unknown error'
  const m = new Uint8Array(e.memory.buffer)
  let end = p
  while (m[end] !== 0) end++
  return dec.decode(m.subarray(p, end))
}
const db = e.glider_open_memory()
function query(src) {
  const [p, n] = cstr(src)
  const out = take(e.glider_query_json(db, p))
  e.glider_dealloc(p, n)
  if (out === null) throw new Error(`${src}: ${lastError()}`)
  return JSON.parse(out)
}

const text = readFileSync(new URL('tests/embed_fixture.cypher', root), 'utf8')
for (const line of text.split('\n')) if (line.trim()) query(line)

const nodes = query('MATCH (n) RETURN id(n) AS i ORDER BY i').rows.map((r) => r[0])
const edges = query('MATCH ()-[r]->() RETURN id(r) AS i ORDER BY i').rows.map((r) => r[0])
let h = 0xcbf29ce484222325n
const eat = (b) => {
  for (const x of b) {
    h ^= BigInt(x)
    h = (h * 0x100000001b3n) & 0xffffffffffffffffn
  }
}
const ids = (l) => `ids: [${l.join(', ')}]`
for (const [space, targets] of [
  ['s0', ids(nodes)], ['s1', ids(nodes)], ['s2', ids(nodes)], ['s3', ids(nodes)],
  ['s4', "keys: ['k=0', 'k=1', 'k=2', 'k=3']"], ['s5', "keys: ['graph']"], ['s6', ids(edges)],
]) {
  // The last row is the end row of an answer (glider::ext::slices).
  for (const row of query(`CALL vector.get(space: '${space}', ${targets})`).rows.slice(0, -1)) {
    eat(enc.encode(String(row[0])))
    for (const x of row[4] ?? []) eat(new Uint8Array(new Float32Array([x]).buffer))
  }
}
console.log(`fixture checksum ${h.toString(16).padStart(16, '0')}`)
