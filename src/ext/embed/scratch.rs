//! A run's working state: beside the database, never in it.
//!
//! What a run needs between two records it handles (the iterates and
//! partial sums of `fastrp` and `propagate`, the sets an update works
//! over, the keys a pool wrote, the run's own cursor) is scratch: losing it
//! loses work and nothing else. So it is not logged, not replicated, not
//! checkpointed into the database file and does not move the revision. It
//! lives in a directory of its own, `run-<token>`, under `<db>-tmp/embed/`
//! for a database file (the directory the engine's spill files use) or
//! under `glider-embed-<pid>/` in the system temp directory for a graph in
//! memory; where there is no filesystem (WebAssembly) it is held in memory
//! and refused past `algorithm_memory()`.
//!
//! **Files.** Rows (`w0`..`w3`) are fixed-size records at `id * len`; sets
//! (`a`, `s`, `e`) one byte per id (0: absent, d + 1: present at distance
//! d), so both are read and written in place and walked in id order; key
//! sets (`k`, `t`) and the run record are small files read whole. Reads and
//! writes go through a page cache bounded by half of `algorithm_memory()`;
//! dirty pages are written back when the cache is full and at the end of
//! every call. Nothing is synced: a run never outlives the graph object
//! that started it.
//!
//! **Who may read it.** A token is live while the graph object that made
//! it is: the process keeps a map from live tokens to the graph's
//! process-unique id ([`Graph::telemetry_id`]). Another graph object (a
//! reopened file, a replica, a restored copy, a new process after a crash)
//! finds the run's token in the database but not live for it, and the run
//! must start again. A graph object's runs' scratch is removed when it is
//! dropped (`Graph`'s `Drop` calls [`graph_dropped`]), and the process's
//! directory with it when empty. Leftovers are removed when a run starts:
//! under a database file every directory not live for this graph object
//! (the database's lock gives one writer); in the system temp directory
//! only this process's own directories that are not live. Nothing ever
//! removes another process's scratch: no proof that a process is gone
//! holds across pid namespaces, mounts and machines, so what a killed
//! process left stays until an application clears it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Mutex;

use crate::graph::{Error, Graph, Result};

const PAGE: usize = 1 << 16;
/// The largest id the scratch files hold (an offset must fit).
const MAX_ID: u64 = 1 << 40;

fn live() -> &'static Mutex<BTreeMap<String, u64>> {
    static LIVE: std::sync::OnceLock<Mutex<BTreeMap<String, u64>>> = std::sync::OnceLock::new();
    LIVE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn mem() -> &'static Mutex<HashMap<String, MemRun>> {
    static MEM: std::sync::OnceLock<Mutex<HashMap<String, MemRun>>> = std::sync::OnceLock::new();
    MEM.get_or_init(|| Mutex::new(HashMap::new()))
}

thread_local! {
    /// Tests only: fail the n-th write of this thread from now (1: the
    /// next), counting every write a run makes, beside the database and
    /// in it.
    static FAIL_AFTER: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    static WRITES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

thread_local! {
    static PAGES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Hold at most `n` pages of each scratch file in memory on this thread
/// (`None`: what the budget allows), so that tests reach write-backs in
/// the middle of a call. For tests.
#[doc(hidden)]
pub fn scratch_pages(n: Option<usize>) {
    PAGES.with(|p| p.set(n));
}

/// Make the `n`-th write of an embed run on this thread from now fail
/// (`None`: none). For tests: every write passes through [`fail_point`].
#[doc(hidden)]
pub fn fail_write_after(n: Option<u64>) {
    FAIL_AFTER.with(|f| f.set(n));
}

/// Writes of embed runs counted on this thread so far. For tests.
#[doc(hidden)]
pub fn writes_counted() -> u64 {
    WRITES.with(|w| w.get())
}

/// Every write a run makes, to its scratch or to the database, passes
/// here first.
pub(crate) fn fail_point() -> Result<()> {
    WRITES.with(|w| w.set(w.get() + 1));
    let fail = FAIL_AFTER.with(|f| match f.get() {
        Some(1) => {
            f.set(None);
            true
        }
        Some(n) => {
            f.set(Some(n - 1));
            false
        }
        None => false,
    });
    if fail {
        return Err(Error::Msg("a write failed (a test's failure point)".into()));
    }
    Ok(())
}

/// The graph object `id` is going: remove the scratch of its runs, which
/// nothing can carry on after it.
pub(crate) fn graph_dropped(id: u64) {
    super::forget_graph(id);
    let tokens: Vec<String> = {
        let mut lv = live().lock().unwrap_or_else(|e| e.into_inner());
        let mine: Vec<String> = lv
            .iter()
            .filter(|(_, &o)| o == id)
            .map(|(t, _)| t.clone())
            .collect();
        for t in &mine {
            lv.remove(t);
        }
        mine
    };
    if tokens.is_empty() {
        return;
    }
    let mut m = mem().lock().unwrap_or_else(|e| e.into_inner());
    for t in &tokens {
        m.remove(t);
    }
    drop(m);
    let mut dirs = DIRS.lock().unwrap_or_else(|e| e.into_inner());
    for t in &tokens {
        if let Some(d) = dirs.remove(t) {
            let _ = std::fs::remove_dir_all(&d);
            if let Some(parent) = d.parent() {
                // Empty only: never anything that is not a run's.
                let _ = std::fs::remove_dir(parent);
            }
        }
    }
}

/// Where each live run's directory is, to remove it with its graph.
static DIRS: Mutex<BTreeMap<String, PathBuf>> = Mutex::new(BTreeMap::new());

#[derive(Default)]
struct MemRun {
    cells: BTreeMap<(u8, u64), Vec<u8>>,
    keys: BTreeMap<u8, BTreeSet<Vec<u8>>>,
    run: Option<Vec<u8>>,
    bytes: u64,
}

fn io(e: std::io::Error) -> Error {
    Error::Io(e)
}

fn base(g: &Graph) -> PathBuf {
    if g.path().is_some() {
        g.temp_dir().join("embed")
    } else {
        crate::ooc::system_temp_dir().join(format!("glider-embed-{}", crate::ooc::pid()))
    }
}

fn check_id(id: u64) -> Result<()> {
    if id >= MAX_ID {
        return Err(Error::Msg(format!(
            "id {id} is past what embed's working files hold (2^40); such ids are not supported"
        )));
    }
    Ok(())
}

/// A file read and written through a page cache (CLOCK replacement).
struct Paged {
    file: std::fs::File,
    len: u64,
    index: HashMap<u64, usize>,
    pages: Vec<(u64, Vec<u8>, bool, bool)>,
    hand: usize,
    cap: usize,
    /// Pages changed since the last write-back.
    dirty: usize,
    /// Whether a changed page may be written back before the call ends
    /// (only once the run is marked busy: see `Scratch`).
    may_write_back: bool,
}

/// What a page cache answers when it must write a changed page back in the
/// middle of a call and has not been allowed to.
const NEEDS_BUSY: &str = "\0embed: the run must be marked busy first";

impl Paged {
    fn open(path: &PathBuf, cap: usize) -> Result<Paged> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(io)?;
        let len = file.metadata().map_err(io)?.len();
        Ok(Paged {
            file,
            len,
            index: HashMap::new(),
            pages: Vec::new(),
            hand: 0,
            cap: cap.max(1),
            dirty: 0,
            may_write_back: false,
        })
    }

    fn page(&mut self, no: u64) -> Result<usize> {
        if let Some(&i) = self.index.get(&no) {
            self.pages[i].3 = true;
            return Ok(i);
        }
        let mut data = vec![0u8; PAGE];
        let at = no * PAGE as u64;
        if at < self.len {
            self.file.seek(SeekFrom::Start(at)).map_err(io)?;
            let want = ((self.len - at) as usize).min(PAGE);
            self.file.read_exact(&mut data[..want]).map_err(io)?;
        }
        let i = if self.pages.len() < self.cap {
            self.pages.push((no, data, false, true));
            self.pages.len() - 1
        } else {
            loop {
                let h = self.hand;
                self.hand = (self.hand + 1) % self.pages.len();
                if self.pages[h].3 {
                    self.pages[h].3 = false;
                    continue;
                }
                if self.pages[h].2 && !self.may_write_back {
                    return Err(Error::Msg(NEEDS_BUSY.into()));
                }
                self.write_back(h)?;
                self.index.remove(&self.pages[h].0);
                self.pages[h] = (no, data, false, true);
                break h;
            }
        };
        self.index.insert(no, i);
        Ok(i)
    }

    fn write_back(&mut self, i: usize) -> Result<()> {
        if !self.pages[i].2 {
            return Ok(());
        }
        let at = self.pages[i].0 * PAGE as u64;
        self.file.seek(SeekFrom::Start(at)).map_err(io)?;
        self.file.write_all(&self.pages[i].1).map_err(io)?;
        self.pages[i].2 = false;
        self.dirty -= 1;
        self.len = self.len.max(at + PAGE as u64);
        Ok(())
    }

    fn read(&mut self, mut off: u64, out: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < out.len() {
            let i = self.page(off / PAGE as u64)?;
            let o = (off % PAGE as u64) as usize;
            let n = (PAGE - o).min(out.len() - done);
            out[done..done + n].copy_from_slice(&self.pages[i].1[o..o + n]);
            done += n;
            off += n as u64;
        }
        Ok(())
    }

    fn write(&mut self, mut off: u64, data: &[u8]) -> Result<()> {
        let mut done = 0;
        while done < data.len() {
            let i = self.page(off / PAGE as u64)?;
            let o = (off % PAGE as u64) as usize;
            let n = (PAGE - o).min(data.len() - done);
            self.pages[i].1[o..o + n].copy_from_slice(&data[done..done + n]);
            if !self.pages[i].2 {
                self.pages[i].2 = true;
                self.dirty += 1;
            }
            done += n;
            off += n as u64;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        for i in 0..self.pages.len() {
            self.write_back(i)?;
        }
        Ok(())
    }
}

enum Store {
    Dir {
        dir: PathBuf,
        files: BTreeMap<u8, Paged>,
        keys: BTreeMap<u8, (BTreeSet<Vec<u8>>, bool)>,
        cap: usize,
    },
    Mem {
        cap: u64,
    },
}

/// One run's working state, open for one call.
pub(super) struct Scratch {
    pub token: String,
    store: Store,
    /// The run record marked busy, written before this call first changes
    /// its scratch files (a changed page written back in the middle of the
    /// call, or the end-of-call write-back): until then nothing beside the
    /// database has changed, and a call that fails leaves the run as it
    /// was, to be carried on from the same cursor.
    busy: Option<Vec<u8>>,
    /// A memory run's writes in this call, applied when it ends.
    over: BTreeMap<(u8, u64), Vec<u8>>,
    over_keys: BTreeMap<u8, BTreeSet<Vec<u8>>>,
}

fn files_busy(files: &BTreeMap<u8, Paged>) -> bool {
    files.values().any(|f| f.may_write_back)
}

fn read_keys(path: &PathBuf) -> Result<BTreeSet<Vec<u8>>> {
    let mut out = BTreeSet::new();
    let b = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(io(e)),
    };
    let mut at = 0;
    while at + 4 <= b.len() {
        let n = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        at += 4;
        let Some(k) = b.get(at..at + n) else { break };
        out.insert(k.to_vec());
        at += n;
    }
    Ok(out)
}

impl Scratch {
    /// A new run's state, with a new token live for this graph; leftovers
    /// of runs that are not live are removed first.
    pub fn create(g: &Graph, referenced: &BTreeSet<String>) -> Result<Scratch> {
        Scratch::leftovers(g, referenced);
        let mut r = [0u8; 8];
        crate::telemetry::random_bytes(&mut r);
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let token = format!(
            "{:x}-{:x}-{:x}-{:016x}",
            crate::ooc::pid(),
            g.telemetry_id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            u64::from_le_bytes(r)
        );
        // Live before its directory exists, so that another graph's
        // cleanup never takes it for a leftover.
        live()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), g.telemetry_id());
        let dir = base(g).join(format!("run-{token}"));
        let store = match std::fs::create_dir_all(&dir) {
            Ok(()) => {
                DIRS.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(token.clone(), dir.clone());
                Store::Dir {
                    dir,
                    files: BTreeMap::new(),
                    keys: BTreeMap::new(),
                    cap: Scratch::cap_pages(g),
                }
            }
            Err(_) => {
                mem()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(token.clone(), MemRun::default());
                Store::Mem {
                    cap: g.algorithm_memory(),
                }
            }
        };
        Ok(Scratch {
            token,
            store,
            busy: None,
            over: BTreeMap::new(),
            over_keys: BTreeMap::new(),
        })
    }

    fn cap_pages(g: &Graph) -> usize {
        if let Some(n) = PAGES.with(|p| p.get()) {
            return n.max(1);
        }
        // Half the algorithm memory, shared by the files a run opens.
        ((g.algorithm_memory() / 2) as usize / PAGE / 8).max(16)
    }

    /// The state of a run whose token the database holds, when it is live
    /// for this graph; otherwise why it is not.
    pub fn open(g: &Graph, token: &str) -> std::result::Result<Scratch, String> {
        let owner = live()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(token)
            .copied();
        if owner != Some(g.telemetry_id()) {
            return Err(
                "its working state belongs to a graph object that is gone (the database was reopened, restored, copied or replicated, or the process restarted)".into(),
            );
        }
        if mem()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(token)
        {
            return Ok(Scratch {
                token: token.into(),
                store: Store::Mem {
                    cap: g.algorithm_memory(),
                },
                busy: None,
                over: BTreeMap::new(),
                over_keys: BTreeMap::new(),
            });
        }
        let dir = base(g).join(format!("run-{token}"));
        if !dir.is_dir() {
            return Err("its working state is gone".into());
        }
        Ok(Scratch {
            token: token.into(),
            store: Store::Dir {
                dir,
                files: BTreeMap::new(),
                keys: BTreeMap::new(),
                cap: Scratch::cap_pages(g),
            },
            busy: None,
            over: BTreeMap::new(),
            over_keys: BTreeMap::new(),
        })
    }

    /// Remove a run's state, unless it is live for another graph object
    /// (a replica or a copy names the run of the graph it came from, whose
    /// state is that graph's to keep).
    pub fn remove(g: &Graph, token: &str) {
        {
            let mut lv = live().lock().unwrap_or_else(|e| e.into_inner());
            match lv.get(token) {
                Some(&owner) if owner != g.telemetry_id() => return,
                _ => {
                    lv.remove(token);
                }
            }
        }
        mem()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token);
        DIRS.lock().unwrap_or_else(|e| e.into_inner()).remove(token);
        let b = base(g);
        let _ = std::fs::remove_dir_all(b.join(format!("run-{token}")));
        // The run directory's parent goes too once it is empty (and only
        // then: `remove_dir` removes nothing else).
        let _ = std::fs::remove_dir(&b);
    }

    /// Remove the directories of runs that cannot be carried on: not live
    /// (for this graph, under a database file; at all, in the shared
    /// system temp directory), or live for this graph and no longer named
    /// by the database (a run whose first call was rolled back).
    fn leftovers(g: &Graph, referenced: &BTreeSet<String>) {
        let Ok(list) = std::fs::read_dir(base(g)) else {
            return;
        };
        // Held for the whole walk: a run made meanwhile by another graph
        // is entered as live before its directory exists, so it cannot be
        // taken for a leftover between the walk's look and its removal.
        let lv = live().lock().unwrap_or_else(|e| e.into_inner());
        let mine = g.path().is_some();
        for e in list.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(token) = name.strip_prefix("run-") else {
                continue;
            };
            let keep = match lv.get(token) {
                Some(&owner) if owner == g.telemetry_id() => referenced.contains(token),
                Some(_) => !mine,
                None => false,
            };
            if !keep {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }

    /// Have the run record `run` (marked busy) written before this call's
    /// first write to scratch.
    pub fn arm(&mut self, run: Vec<u8>) {
        self.busy = Some(run);
    }

    fn before_write(&mut self) -> Result<()> {
        if let Some(b) = self.busy.take() {
            self.save_run(&b)?;
        }
        Ok(())
    }

    /// Write the run record alone.
    pub fn save_run(&mut self, run: &[u8]) -> Result<()> {
        fail_point()?;
        match &self.store {
            Store::Dir { dir, .. } => std::fs::write(dir.join("run"), run).map_err(io),
            Store::Mem { .. } => self.mem_do(|m| m.run = Some(run.to_vec())),
        }
    }

    /// Run `op` on a scratch file; when its cache must write a changed page
    /// back in the middle of the call, mark the run busy first (a call
    /// that fails after that loses the run, as a crash does), allow it
    /// for every file, and run `op` again.
    fn on_file<T>(&mut self, tag: u8, mut op: impl FnMut(&mut Paged) -> Result<T>) -> Result<T> {
        match op(self.file(tag)?) {
            Err(Error::Msg(m)) if m == NEEDS_BUSY => {
                self.before_write()?;
                if let Store::Dir { files, .. } = &mut self.store {
                    for f in files.values_mut() {
                        f.may_write_back = true;
                    }
                }
                op(self.file(tag)?)
            }
            r => r,
        }
    }

    /// Whether this call's changes fill most of a file's page cache, so
    /// that the call should end its piece before a changed page has to be
    /// written back (which would mark the run busy).
    pub fn nearly_full(&self) -> bool {
        match &self.store {
            Store::Dir { files, .. } => files
                .values()
                .any(|f| f.cap >= 8 && !f.may_write_back && f.dirty * 4 >= f.cap * 3),
            Store::Mem { .. } => false,
        }
    }

    fn file(&mut self, tag: u8) -> Result<&mut Paged> {
        let Store::Dir {
            dir, files, cap, ..
        } = &mut self.store
        else {
            unreachable!("files of a memory run")
        };
        let busy = files_busy(files);
        if let std::collections::btree_map::Entry::Vacant(e) = files.entry(tag) {
            let mut p = Paged::open(&dir.join(format!("{}", tag as char)), *cap)?;
            // A file opened after the run was marked busy may write back.
            p.may_write_back = busy;
            e.insert(p);
        }
        Ok(files.get_mut(&tag).unwrap())
    }

    fn mem_do<T>(&self, f: impl FnOnce(&mut MemRun) -> T) -> Result<T> {
        let mut m = mem().lock().unwrap_or_else(|e| e.into_inner());
        let run = m.get_mut(&self.token).ok_or_else(|| {
            Error::Msg(
                "this run's working state is gone; call again without after: to start the run again".into(),
            )
        })?;
        Ok(f(run))
    }

    fn mem_put(&mut self, tag: u8, id: u64, v: Vec<u8>) -> Result<()> {
        let Store::Mem { cap } = self.store else {
            unreachable!()
        };
        let pending = (self.over.len() as u64) * (v.len() as u64 + 32);
        self.over.insert((tag, id), v);
        let over = self.mem_do(|m| m.bytes + pending > cap)?;
        if over {
            return Err(Error::Msg(format!(
                "this run's working state needs more than the algorithm memory ({cap} bytes), and there is no filesystem to keep it in; give a smaller graph, fewer dimensions or more memory"
            )));
        }
        Ok(())
    }

    /// Row `id` of slot `slot` (`out.len()` 32-bit floats); zeros when it
    /// was never written.
    /// A memory run's cell: this call's write, else the run's.
    fn mem_get(&self, tag: u8, id: u64) -> Result<Option<Vec<u8>>> {
        if let Some(v) = self.over.get(&(tag, id)) {
            return Ok(Some(v.clone()));
        }
        self.mem_do(|m| m.cells.get(&(tag, id)).cloned())
    }

    /// Row `id` of slot `slot` (`out.len()` 32-bit floats); zeros when it
    /// was never written.
    pub fn row_get(&mut self, slot: u8, id: u64, out: &mut [f64]) -> Result<()> {
        check_id(id)?;
        let len = out.len() * 4;
        let mut b = vec![0u8; len];
        match self.store {
            Store::Dir { .. } => self.on_file(b'0' + slot, |f| f.read(id * len as u64, &mut b))?,
            Store::Mem { .. } => {
                if let Some(v) = self.mem_get(b'0' + slot, id)? {
                    b = v;
                }
            }
        }
        super::unpack32(&b, out);
        Ok(())
    }

    pub fn row_put(&mut self, slot: u8, id: u64, v: &[f64]) -> Result<()> {
        check_id(id)?;
        fail_point()?;
        let b = super::pack32(v);
        match self.store {
            Store::Dir { .. } => self.on_file(b'0' + slot, |f| f.write(id * b.len() as u64, &b)),
            Store::Mem { .. } => self.mem_put(b'0' + slot, id, b),
        }
    }

    /// Cell `id` of file `tag`, `out.len()` bytes; zeros when it was never
    /// written. Fixed-size raw cells (`embed.wl`'s colours).
    pub fn cell_get(&mut self, tag: u8, id: u64, out: &mut [u8]) -> Result<()> {
        check_id(id)?;
        let len = out.len();
        match self.store {
            Store::Dir { .. } => self.on_file(tag, |f| f.read(id * len as u64, out))?,
            Store::Mem { .. } => match self.mem_get(tag, id)? {
                Some(v) if v.len() == len => out.copy_from_slice(&v),
                _ => out.iter_mut().for_each(|b| *b = 0),
            },
        }
        Ok(())
    }

    pub fn cell_put(&mut self, tag: u8, id: u64, v: &[u8]) -> Result<()> {
        check_id(id)?;
        fail_point()?;
        match self.store {
            Store::Dir { .. } => self.on_file(tag, |f| f.write(id * v.len() as u64, v)),
            Store::Mem { .. } => self.mem_put(tag, id, v.to_vec()),
        }
    }

    /// The distance of `id` in set `tag`, if it is there.
    pub fn set_get(&mut self, tag: u8, id: u64) -> Result<Option<u8>> {
        check_id(id)?;
        let mut b = [0u8];
        match self.store {
            Store::Dir { .. } => self.on_file(tag, |f| f.read(id, &mut b))?,
            Store::Mem { .. } => {
                if let Some(v) = self.mem_get(tag, id)? {
                    b[0] = v[0];
                }
            }
        }
        Ok(b[0].checked_sub(1))
    }

    pub fn set_put(&mut self, tag: u8, id: u64, dist: u8) -> Result<()> {
        check_id(id)?;
        fail_point()?;
        let v = dist.saturating_add(1);
        match self.store {
            Store::Dir { .. } => self.on_file(tag, |f| f.write(id, &[v])),
            Store::Mem { .. } => self.mem_put(tag, id, vec![v]),
        }
    }

    /// Up to `n` members of set `tag` after `after`, ascending, with their
    /// distances. A long walk over absent ids looks at the statement's
    /// budget every page.
    pub fn set_scan(&mut self, tag: u8, after: Option<u64>, n: usize) -> Result<Vec<(u64, u8)>> {
        let start = after.map_or(0, |a| a + 1);
        let mut out = Vec::new();
        match self.store {
            Store::Dir { .. } => {
                let end = {
                    let f = self.file(tag)?;
                    f.len.max(
                        f.index
                            .keys()
                            .map(|p| (p + 1) * PAGE as u64)
                            .max()
                            .unwrap_or(0),
                    )
                };
                let mut at = start;
                let mut buf = vec![0u8; PAGE];
                while at < end && out.len() < n {
                    if crate::meter::poll() {
                        return crate::meter::check().map(|_| out);
                    }
                    let take = ((end - at) as usize).min(PAGE - (at % PAGE as u64) as usize);
                    self.on_file(tag, |f| f.read(at, &mut buf[..take]))?;
                    for (i, &b) in buf[..take].iter().enumerate() {
                        if b != 0 {
                            out.push((at + i as u64, b - 1));
                            if out.len() == n {
                                break;
                            }
                        }
                    }
                    at += take as u64;
                }
            }
            Store::Mem { .. } => {
                // The run's cells and this call's, this call's winning.
                let mut merged: BTreeMap<u64, u8> = self.mem_do(|m| {
                    m.cells
                        .range((tag, start)..(tag + 1, 0))
                        .take(n)
                        .map(|(&(_, id), v)| (id, v[0]))
                        .collect()
                })?;
                for (&(_, id), v) in self.over.range((tag, start)..(tag + 1, 0)).take(n) {
                    merged.insert(id, v[0]);
                }
                out = merged
                    .into_iter()
                    .filter(|(_, v)| *v != 0)
                    .take(n)
                    .map(|(id, v)| (id, v - 1))
                    .collect();
            }
        }
        Ok(out)
    }

    fn keys(&mut self, tag: u8) -> Result<&mut (BTreeSet<Vec<u8>>, bool)> {
        let Store::Dir { dir, keys, .. } = &mut self.store else {
            unreachable!()
        };
        if let std::collections::btree_map::Entry::Vacant(e) = keys.entry(tag) {
            e.insert((read_keys(&dir.join(format!("{}", tag as char)))?, false));
        }
        Ok(keys.get_mut(&tag).unwrap())
    }

    pub fn key_has(&mut self, tag: u8, k: &[u8]) -> Result<bool> {
        match self.store {
            Store::Dir { .. } => Ok(self.keys(tag)?.0.contains(k)),
            Store::Mem { .. } => {
                if self.over_keys.get(&tag).is_some_and(|s| s.contains(k)) {
                    return Ok(true);
                }
                self.mem_do(|m| m.keys.get(&tag).is_some_and(|s| s.contains(k)))
            }
        }
    }

    pub fn key_put(&mut self, tag: u8, k: &[u8]) -> Result<()> {
        fail_point()?;
        match self.store {
            Store::Dir { .. } => {
                let e = self.keys(tag)?;
                if e.0.insert(k.to_vec()) {
                    e.1 = true;
                }
                Ok(())
            }
            Store::Mem { .. } => {
                self.over_keys.entry(tag).or_default().insert(k.to_vec());
                Ok(())
            }
        }
    }

    /// Up to `n` keys of `tag` after `after`, ascending.
    pub fn key_scan(&mut self, tag: u8, after: Option<&[u8]>, n: usize) -> Result<Vec<Vec<u8>>> {
        let pick = |s: &BTreeSet<Vec<u8>>| -> Vec<Vec<u8>> {
            match after {
                None => s.iter().take(n).cloned().collect(),
                Some(a) => s
                    .range::<[u8], _>((std::ops::Bound::Excluded(a), std::ops::Bound::Unbounded))
                    .take(n)
                    .cloned()
                    .collect(),
            }
        };
        match self.store {
            Store::Dir { .. } => Ok(pick(&self.keys(tag)?.0)),
            Store::Mem { .. } => {
                let mut all: BTreeSet<Vec<u8>> = self
                    .mem_do(|m| m.keys.get(&tag).map(pick).unwrap_or_default())?
                    .into_iter()
                    .collect();
                if let Some(o) = self.over_keys.get(&tag) {
                    all.extend(pick(o));
                }
                Ok(all.into_iter().take(n).collect())
            }
        }
    }

    pub fn run_get(&mut self) -> Result<Option<Vec<u8>>> {
        match &self.store {
            Store::Dir { dir, .. } => match std::fs::read(dir.join("run")) {
                Ok(b) => Ok(Some(b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(io(e)),
            },
            Store::Mem { .. } => self.mem_do(|m| m.run.clone()),
        }
    }

    /// Write back everything this call changed, and the run record last:
    /// the run is marked busy first, so that a failure in the middle of the
    /// write-back leaves it to start again rather than half written.
    pub fn flush(&mut self, run: &[u8]) -> Result<()> {
        fail_point()?;
        self.before_write()?;
        match &mut self.store {
            Store::Dir {
                dir, files, keys, ..
            } => {
                for f in files.values_mut() {
                    f.flush()?;
                }
                for (tag, (set, dirty)) in keys.iter_mut() {
                    if !*dirty {
                        continue;
                    }
                    let mut b = Vec::new();
                    for k in set.iter() {
                        b.extend_from_slice(&(k.len() as u32).to_be_bytes());
                        b.extend_from_slice(k);
                    }
                    std::fs::write(dir.join(format!("{}", *tag as char)), b).map_err(io)?;
                    *dirty = false;
                }
                std::fs::write(dir.join("run"), run).map_err(io)
            }
            Store::Mem { .. } => {
                let over = std::mem::take(&mut self.over);
                let over_keys = std::mem::take(&mut self.over_keys);
                self.mem_do(|m| {
                    for (k, v) in over {
                        let n = v.len() as u64 + 32;
                        if m.cells.insert(k, v).is_none() {
                            m.bytes += n;
                        }
                    }
                    for (t, set) in over_keys {
                        m.keys.entry(t).or_default().extend(set);
                    }
                    m.run = Some(run.to_vec());
                })
            }
        }
    }
}
