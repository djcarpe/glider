// The statements of context-script.json run in glider's wasm32 build, with
// no wrapper: every result's JSON, in order (an error as `ERROR: <message>`,
// `CALL context.index()` as `indexed`, since its message says how long it
// took), digested (FNV-1a, 64 bits), must equal the digest the native build
// gives (tests/context_pinned.rs, pinned in both): the calls of
// context.retrieve that ask for nothing G15 added give the bytes they gave
// before it, in wasm too.
//
//   cargo build --release --target wasm32-unknown-unknown --lib
//   node bench/wasm/context-check.mjs target/wasm32-unknown-unknown/release/glider.wasm
import { readFileSync } from 'node:fs'

const PINNED = '11000b3cd4ff4fcf'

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
let errors = 0
for (const q of JSON.parse(readFileSync(new URL('./context-script.json', import.meta.url)))) {
  const [p, n] = cstr(q)
  const r = ex.glider_query(db, p)
  ex.glider_dealloc(p, n)
  if (!r) {
    out += 'ERROR: ' + read(ex.glider_last_error()) + '\n'
    errors++
    continue
  }
  const s = read(r)
  ex.glider_free(r)
  out += (q === 'CALL context.index()' ? 'indexed' : s) + '\n'
}
let h = 0xcbf29ce484222325n
for (const b of new TextEncoder().encode(out)) {
  h ^= BigInt(b)
  h = (h * 0x100000001b3n) & 0xffffffffffffffffn
}
const got = h.toString(16).padStart(16, '0')
console.log(`context script: ${out.split('\n').length - 1} results, ${errors} errors, digest ${got}`)
if (got !== PINNED) {
  console.error(`expected ${PINNED} (tests/context_pinned.rs)`)
  process.exit(1)
}
