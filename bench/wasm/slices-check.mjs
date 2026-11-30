// The statements of slices-script.json run in glider's wasm32 build, with
// no wrapper: every result's JSON, in order, digested (FNV-1a, 64 bits),
// must equal the digest the native build gives (tests/slices_script.rs,
// pinned in both). Answers in slices name the state they read and seal
// their cursors with digests; this shows those are the same bytes in wasm.
//
//   cargo build --release --target wasm32-unknown-unknown --lib
//   node bench/wasm/slices-check.mjs target/wasm32-unknown-unknown/release/glider.wasm
import { readFileSync } from 'node:fs'

const PINNED = '198604b7cde3c85c'

const bytes = readFileSync(process.argv[2] ?? new URL('../../target/wasm32-unknown-unknown/release/glider.wasm', import.meta.url))
const { instance } = await WebAssembly.instantiate(bytes, {})
const ex = instance.exports
const mem = () => new Uint8Array(ex.memory.buffer)
const cstr = (s) => {
  const b = new TextEncoder().encode(s + '\0')
  const p = ex.glider_alloc(b.length)
  mem().set(b, p)
  return [p, b.length]
}
const read = (p) => {
  const m = mem()
  let e = p
  while (m[e]) e++
  return new TextDecoder().decode(m.subarray(p, e))
}
const db = ex.glider_open_memory()
let out = ''
const run = (q) => {
  const [p, n] = cstr(q)
  const r = ex.glider_query(db, p)
  ex.glider_dealloc(p, n)
  if (!r) throw new Error(q + ': ' + read(ex.glider_last_error()))
  const s = read(r)
  ex.glider_free(r)
  out += s + '\n'
  return JSON.parse(s)
}
const next = (r) => JSON.parse(r.rows[r.rows.length - 1].at(-1)).next
for (const q of JSON.parse(readFileSync(new URL('./slices-script.json', import.meta.url)))) {
  if (!q.startsWith('SLICES ')) { run(q); continue }
  // every slice; the second inside a transaction whose write is rolled back
  const call = q.slice(7)
  let after = null
  for (let i = 0; i < 100; i++) {
    if (i === 1) { run('BEGIN'); run('MATCH (s:S) WHERE s.i = 1 SET s.v = 2') }
    const r = run(call.replace('{after}', after === null ? '' : `, after: '${after}'`))
    if (i === 1) run('ROLLBACK')
    after = next(r)
    if (after === null) break
  }
}
let h = 0xcbf29ce484222325n
for (const b of new TextEncoder().encode(out)) {
  h ^= BigInt(b)
  h = (h * 0x100000001b3n) & 0xffffffffffffffffn
}
const got = h.toString(16).padStart(16, '0')
console.log(`slices script: ${out.split('\n').length - 1} results, digest ${got}`)
if (got !== PINNED) {
  console.error(`expected ${PINNED} (tests/slices_script.rs)`)
  process.exit(1)
}
