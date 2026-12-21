//! ThorVG in a worker process (`tubruk.exe --lottie-worker`): a C++ crash in ThorVG only kills
//! that worker, the editor gets an error and a new worker is started when needed again. Several
//! workers render frames concurrently; inside each worker ThorVG stays single-threaded (`on_engine`).
//!
//! Protocol over the worker's stdin/stdout, little-endian numbers, `bytes` = u32 length + contents:
//! - `LOAD` id:u64 folder:bytes json:bytes → reply
//! - `RENDER` id:u64 frame:f32 width:u32 height:u32 → reply (BGRA pixels)
//! - `FREE` id:u64 → no reply
//!
//! Reply: status u8 (0 = success, 1 = error) + bytes (contents, or a UTF-8 error message).
//! The worker exits when stdin is closed, so it dies together with the editor.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};

use super::Player;

const LOAD: u8 = 1;
const RENDER: u8 = 2;
const FREE: u8 = 3;

const CRASHED: &str = "The Lottie renderer stopped unexpectedly. The editor is unaffected; reopen the file to try again.";

/// Worker program + arguments; `None` = ThorVG runs in this process (unit tests).
static COMMAND: Mutex<Option<(PathBuf, Vec<String>)>> = Mutex::new(None);

/// Runs ThorVG in the process `exe args..` (which calls [`worker_main`]). Workers already
/// running are kept; new ones use this command.
pub fn set_worker(exe: PathBuf, args: &[&str]) {
    *lock(&COMMAND) = Some((exe, args.iter().map(|a| a.to_string()).collect()));
}

pub(crate) fn enabled() -> bool {
    lock(&COMMAND).is_some()
}

/// Maximum number of workers: one core is left for the UI, at most 4.
pub fn workers() -> usize {
    if !enabled() {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1)).clamp(1, 4)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Editor side

/// Editor-owned animation rendered by workers. Each worker loads its JSON the first time it's
/// asked to render this animation.
pub(crate) struct Remote {
    id: u64,
    json: Vec<u8>,
    folder: String,
}

struct Pool {
    idle: Vec<Worker>,
    /// Live workers, including those currently borrowed.
    total: usize,
    /// Animations that still exist; the rest are dropped from a worker when that worker is idle.
    alive: HashSet<u64>,
}

static POOL: LazyLock<Mutex<Pool>> = LazyLock::new(|| Mutex::new(Pool { idle: Vec::new(), total: 0, alive: HashSet::new() }));
static RETURNED: Condvar = Condvar::new();

impl Remote {
    pub(crate) fn new(json: Vec<u8>, folder: Option<String>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        lock(&POOL).alive.insert(id);
        Self { id, json, folder: folder.unwrap_or_default() }
    }

    pub(crate) fn render(&self, frame: f32, width: u32, height: u32) -> Result<Vec<u8>, String> {
        let mut worker = acquire()?;
        let result = worker.render(self, frame, width, height);
        let alive = result.is_ok();
        release(worker, alive);
        result.unwrap_or_else(|_| Err(CRASHED.into()))
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let mut pool = lock(&POOL);
        pool.alive.remove(&self.id);
        // A borrowed worker drops it when returned (`release`).
        for worker in &mut pool.idle {
            worker.free_dead(&HashSet::from([self.id]));
        }
    }
}

/// Borrows an idle worker, starts a new one if not full, or waits.
fn acquire() -> Result<Worker, String> {
    let mut pool = lock(&POOL);
    loop {
        if let Some(worker) = pool.idle.pop() {
            return Ok(worker);
        }
        if pool.total < workers() {
            pool.total += 1;
            drop(pool);
            return Worker::spawn().inspect_err(|_| {
                lock(&POOL).total -= 1;
                RETURNED.notify_one();
            });
        }
        pool = RETURNED.wait(pool).unwrap_or_else(|e| e.into_inner());
    }
}

/// Returns a worker; dead ones (`alive` false) are dropped and replaced when needed again.
fn release(mut worker: Worker, alive: bool) {
    let mut pool = lock(&POOL);
    if alive {
        let dead: HashSet<u64> = worker.loaded.difference(&pool.alive).copied().collect();
        worker.free_dead(&dead);
        pool.idle.push(worker);
    } else {
        pool.total -= 1;
    }
    drop(pool);
    RETURNED.notify_one();
}

struct Worker {
    child: Child,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    loaded: HashSet<u64>,
}

impl Worker {
    fn spawn() -> Result<Self, String> {
        let (exe, args) = lock(&COMMAND).clone().ok_or("No Lottie renderer configured")?;
        let mut child = platform::background_command(&exe.to_string_lossy())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Cannot start the Lottie renderer: {e}"))?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else { return Err("Cannot start the Lottie renderer".into()) };
        Ok(Self { child, stdin: BufWriter::new(stdin), stdout: BufReader::with_capacity(1 << 20, stdout), loaded: HashSet::new() })
    }

    /// I/O error = worker dead; `Ok(Err(..))` = ThorVG refused, the worker stays alive.
    fn render(&mut self, anim: &Remote, frame: f32, width: u32, height: u32) -> io::Result<Result<Vec<u8>, String>> {
        if !self.loaded.contains(&anim.id) {
            write_load(&mut self.stdin, anim.id, anim.folder.as_bytes(), &anim.json)?;
            self.stdin.flush()?;
            if let Err(e) = read_reply(&mut self.stdout)? {
                return Ok(Err(e));
            }
            self.loaded.insert(anim.id);
        }
        write_render(&mut self.stdin, anim.id, frame, width, height)?;
        self.stdin.flush()?;
        read_reply(&mut self.stdout)
    }

    /// Drops animations `ids` from this worker. Write errors are ignored: a dead worker is detected on
    /// the next request.
    fn free_dead(&mut self, ids: &HashSet<u64>) {
        for id in ids {
            if self.loaded.remove(id) {
                let _ = self.stdin.write_all(&[FREE]).and_then(|()| self.stdin.write_all(&id.to_le_bytes()));
            }
        }
        let _ = self.stdin.flush();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_bytes(w: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    w.write_all(&(bytes.len() as u32).to_le_bytes())?;
    w.write_all(bytes)
}

fn write_load(w: &mut impl Write, id: u64, folder: &[u8], json: &[u8]) -> io::Result<()> {
    w.write_all(&[LOAD])?;
    w.write_all(&id.to_le_bytes())?;
    write_bytes(w, folder)?;
    write_bytes(w, json)
}

fn write_render(w: &mut impl Write, id: u64, frame: f32, width: u32, height: u32) -> io::Result<()> {
    w.write_all(&[RENDER])?;
    w.write_all(&id.to_le_bytes())?;
    w.write_all(&frame.to_le_bytes())?;
    w.write_all(&width.to_le_bytes())?;
    w.write_all(&height.to_le_bytes())
}

fn read_array<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    r.read_exact(&mut b)?;
    Ok(b)
}

fn read_bytes(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let len = u32::from_le_bytes(read_array(r)?) as usize;
    let mut out = vec![0; len];
    r.read_exact(&mut out)?;
    Ok(out)
}

fn read_reply(r: &mut impl Read) -> io::Result<Result<Vec<u8>, String>> {
    let [status] = read_array(r)?;
    let body = read_bytes(r)?;
    match status {
        0 => Ok(Ok(body)),
        1 => Ok(Err(String::from_utf8_lossy(&body).into_owned())),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

fn write_reply(w: &mut impl Write, reply: Result<&[u8], &str>) -> io::Result<()> {
    match reply {
        Ok(body) => w.write_all(&[0]).and_then(|()| write_bytes(w, body)),
        Err(e) => w.write_all(&[1]).and_then(|()| write_bytes(w, e.as_bytes())),
    }?;
    w.flush()
}

// ---------------------------------------------------------------------------------------------
// Worker side

/// Body of the worker process: serves requests from stdin until it's closed. Process exit code.
pub fn worker_main() -> i32 {
    // `--exit-on-render`: die in the middle of a render, to test editor recovery.
    let exit_on_render = std::env::args().any(|a| a == "--exit-on-render");
    match serve(io::stdin().lock(), BufWriter::new(io::stdout().lock()), exit_on_render) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

// ponytail: the worker's stdout is used by the protocol; if ThorVG ever prints logs to stdout
// (`THORVG_LOG_ENABLED`, currently off), replies get corrupted and the worker is considered dead. Upgrade: a
// separate pipe for the protocol.
fn serve(mut input: impl Read, mut output: impl Write, exit_on_render: bool) -> io::Result<()> {
    let mut players: HashMap<u64, std::sync::Mutex<Player>> = HashMap::new();
    loop {
        let tag = match read_array::<1>(&mut input) {
            Ok([tag]) => tag,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        };
        let id = u64::from_le_bytes(read_array(&mut input)?);
        match tag {
            LOAD => {
                let folder = String::from_utf8_lossy(&read_bytes(&mut input)?).into_owned();
                let json = read_bytes(&mut input)?;
                match Player::load(&json, (!folder.is_empty()).then_some(folder.as_str())) {
                    Ok(player) => {
                        players.insert(id, std::sync::Mutex::new(player));
                        write_reply(&mut output, Ok(&[]))?;
                    }
                    Err(e) => write_reply(&mut output, Err(&e))?,
                }
            }
            RENDER => {
                let frame = f32::from_le_bytes(read_array(&mut input)?);
                let width = u32::from_le_bytes(read_array(&mut input)?);
                let height = u32::from_le_bytes(read_array(&mut input)?);
                if exit_on_render {
                    std::process::exit(3);
                }
                let pixels = players.get(&id).and_then(|p| Player::render(p, frame, width, height, <[u8]>::to_vec));
                write_reply(&mut output, pixels.as_deref().ok_or(super::RENDER_FAILED))?;
            }
            FREE => {
                players.remove(&id);
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_round_trip() {
        let mut input = Vec::new();
        write_load(&mut input, 7, b"", crate::tests::SQUARE.as_bytes()).unwrap();
        write_render(&mut input, 7, 0., 20, 20).unwrap();
        write_load(&mut input, 8, b"", b"{}").unwrap();
        input.extend([FREE]);
        input.extend(7u64.to_le_bytes());
        write_render(&mut input, 7, 0., 20, 20).unwrap();
        let mut output = Vec::new();
        serve(input.as_slice(), &mut output, false).unwrap();

        let mut replies = output.as_slice();
        assert_eq!(read_reply(&mut replies).unwrap(), Ok(vec![]));
        let pixels = read_reply(&mut replies).unwrap().unwrap();
        assert_eq!(pixels.len(), 20 * 20 * 4);
        assert_eq!(pixels[(10 * 20 + 3) * 4..][..4], [0, 0, 255, 255], "red square at frame 0");
        assert!(read_reply(&mut replies).unwrap().is_err(), "JSON rejected by ThorVG = error, worker stays alive");
        assert_eq!(read_reply(&mut replies).unwrap(), Err(crate::RENDER_FAILED.to_string()), "after FREE the animation is gone");
        assert!(replies.is_empty());
    }

    #[test]
    fn truncated_reply_means_dead_worker() {
        let mut reply = Vec::new();
        write_reply(&mut reply, Ok(&[1, 2, 3, 4])).unwrap();
        assert!(read_reply(&mut &reply[..reply.len() - 1]).is_err());
        assert!(read_reply(&mut &[9u8, 0, 0, 0, 0][..]).is_err(), "unknown status");
    }
}
