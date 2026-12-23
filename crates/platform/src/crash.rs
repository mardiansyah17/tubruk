//! Native crash trace: uncaught exceptions (access violations in C/C++ like ThorVG,
//! tree-sitter, or grammar DLLs, and stack overflows) don't go through Rust's panic hook, so without this
//! `crash.log` stays empty. On Windows: minidump `crash-<UTC time>.dmp` + one report in `crash.log`.
//!
//! ponytail: only exceptions that reach the unhandled exception filter. `__fastfail` (Rust abort,
//! C++ `std::terminate`/abort, /GS checks) and exceptions swallowed by someone else are not recorded here;
//! that needs a separate watchdog process (e.g. WER `LocalDumps` or crashpad).

use std::path::{Path, PathBuf};

/// Number of most recent dumps kept; older ones are deleted before a new dump is written.
const KEEP_DUMPS: usize = 3;

/// Builds a `crash.log` report from Unix seconds + message, provided by the app so the format matches
/// panic reports.
pub type Report = fn(u64, &str) -> String;

/// Called after the dump and `crash.log` are written, with Unix seconds and the crash description (without
/// the dump path).
pub type Recorded = fn(u64, &str);

/// Install the native crash recorder: dump to `dir`, report appended to `dir/crash.log`, then `recorded`.
/// Not available outside Windows yet (no-op).
pub fn install(dir: &Path, report: Report, recorded: Recorded) {
    imp::install(dir.to_path_buf(), report, recorded);
}

/// For windowless helper processes (Lottie workers): recording the crash above is enough, without
/// Windows' "stopped working" dialog popping up in front of the user.
pub fn quiet() {
    imp::quiet();
}

/// Dump name from UTC time; name order = time order.
fn dump_name(y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16) -> String {
    format!("crash-{y:04}-{mo:02}-{d:02}-{h:02}{mi:02}{s:02}.dmp")
}

/// Old dumps in `dir` that must be deleted so that `keep` remain after one new dump.
fn stale_dumps(dir: &Path, keep: usize) -> Vec<PathBuf> {
    let mut dumps: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("crash-") && n.ends_with(".dmp")))
        .collect();
    dumps.sort();
    let excess = (dumps.len() + 1).saturating_sub(keep);
    dumps.truncate(excess);
    dumps
}

/// Common names of frequently seen Windows exception codes.
fn exception_name(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "access violation",
        0xC000_00FD => "stack overflow",
        0xC000_0094 => "integer divide by zero",
        0xC000_001D => "illegal instruction",
        0xC000_0409 => "stack buffer overrun",
        0xC000_0374 => "heap corruption",
        0xE06D_7363 => "unhandled C++ exception",
        0x8000_0003 => "breakpoint",
        _ => "exception",
    }
}

/// Report contents: code + exception name, address and its module, then the dump path (or its error).
fn describe(code: u32, address: usize, module: Option<(&str, usize)>, access: Option<(usize, usize)>, dump: Result<&Path, &str>) -> String {
    let mut s = format!("native crash: {} (0x{code:08X}) at 0x{address:016X}", exception_name(code));
    if let Some((name, offset)) = module {
        s += &format!(" ({name}+0x{offset:X})");
    }
    if let Some((kind, target)) = access {
        let verb = match kind {
            0 => "reading",
            1 => "writing",
            _ => "executing",
        };
        s += &format!(", {verb} 0x{target:016X}");
    }
    match dump {
        Ok(path) => s + &format!("\nminidump: {}", path.display()),
        Err(e) => s + &format!("\nminidump failed: {e}"),
    }
}

#[cfg(windows)]
mod imp {
    use super::{KEEP_DUMPS, Recorded, Report, describe, dump_name, stale_dumps};
    use std::io::Write;
    use std::os::windows::io::AsRawHandle;
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
    use windows::Win32::System::Diagnostics::Debug::{
        EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MiniDumpNormal, MiniDumpWithIndirectlyReferencedMemory,
        MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules, MiniDumpWriteDump, SetUnhandledExceptionFilter,
    };
    use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
    use windows::Win32::System::SystemInformation::GetSystemTime;
    use windows::Win32::System::Threading::{CreateThread, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, INFINITE, THREAD_CREATION_FLAGS, WaitForSingleObject};
    use windows::core::PCWSTR;

    struct Config {
        dir: PathBuf,
        report: Report,
        recorded: Recorded,
    }

    static CONFIG: OnceLock<Config> = OnceLock::new();
    /// Only the first crash is recorded; later crashes (including on the recorder thread) are passed
    /// straight to Windows.
    static HANDLING: AtomicBool = AtomicBool::new(false);

    /// Crash data handed to the recorder thread; lives on the stack of the crashing thread, which
    /// waits until the recorder is done.
    struct Crash {
        pointers: *const EXCEPTION_POINTERS,
        thread: u32,
    }

    pub fn quiet() {
        use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode};
        unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX | SEM_FAILCRITICALERRORS) };
    }

    pub fn install(dir: PathBuf, report: Report, recorded: Recorded) {
        if CONFIG.set(Config { dir, report, recorded }).is_ok() {
            unsafe { SetUnhandledExceptionFilter(Some(filter)) };
        }
    }

    /// Runs on the crashing thread. On stack overflow, the remaining stack is only the guarantee from
    /// std's `SetThreadStackGuarantee` (std's vectored handler has already printed "has overflowed its
    /// stack" and then passes on to here), so the heavy work is moved to a new thread.
    unsafe extern "system" fn filter(pointers: *const EXCEPTION_POINTERS) -> i32 {
        if HANDLING.swap(true, Ordering::SeqCst) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let crash = Crash { pointers, thread: unsafe { GetCurrentThreadId() } };
        let param = &crash as *const Crash as *const core::ffi::c_void;
        if let Ok(thread) = unsafe { CreateThread(None, 0, Some(reporter), Some(param), THREAD_CREATION_FLAGS(0), None) } {
            unsafe {
                WaitForSingleObject(thread, INFINITE);
                let _ = CloseHandle(thread);
            }
        }
        // Still passed on to Windows: Event Log/WER records it and the process ends as usual.
        EXCEPTION_CONTINUE_SEARCH
    }

    unsafe extern "system" fn reporter(param: *mut core::ffi::c_void) -> u32 {
        let crash = unsafe { &*(param as *const Crash) };
        let Some(config) = CONFIG.get() else { return 0 };
        let _ = std::panic::catch_unwind(|| unsafe { record(config, crash) });
        0
    }

    unsafe fn record(config: &Config, crash: &Crash) {
        let _ = std::fs::create_dir_all(&config.dir);
        for old in stale_dumps(&config.dir, KEEP_DUMPS) {
            let _ = std::fs::remove_file(old);
        }
        let t = unsafe { GetSystemTime() };
        let path = config.dir.join(dump_name(t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond));
        let dump = write_dump(&path, crash);

        let record = unsafe { &*(*crash.pointers).ExceptionRecord };
        let address = record.ExceptionAddress as usize;
        let module = module_at(address);
        let access = (record.ExceptionCode.0 as u32 == 0xC000_0005 && record.NumberParameters >= 2).then(|| (record.ExceptionInformation[0], record.ExceptionInformation[1]));
        let text = describe(
            record.ExceptionCode.0 as u32,
            address,
            module.as_ref().map(|(name, offset)| (name.as_str(), *offset)),
            access,
            dump.as_ref().map(|()| path.as_path()).map_err(String::as_str),
        );
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let log = std::fs::OpenOptions::new().create(true).append(true).open(config.dir.join("crash.log"));
        if let Ok(mut log) = log {
            let _ = log.write_all((config.report)(secs, &text).as_bytes());
        }
        (config.recorded)(secs, text.lines().next().unwrap_or_default());
    }

    fn write_dump(path: &std::path::Path, crash: &Crash) -> Result<(), String> {
        let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        let info = MINIDUMP_EXCEPTION_INFORMATION { ThreadId: crash.thread, ExceptionPointers: crash.pointers as *mut _, ClientPointers: false.into() };
        // Stacks + info of all threads, memory pointed to by registers/stacks, unloaded modules:
        // enough for a backtrace without copying the whole heap (dump size is usually a few MB).
        let kind = MiniDumpNormal | MiniDumpWithThreadInfo | MiniDumpWithIndirectlyReferencedMemory | MiniDumpWithUnloadedModules;
        let written = unsafe { MiniDumpWriteDump(GetCurrentProcess(), GetCurrentProcessId(), HANDLE(file.as_raw_handle()), kind, Some(&info), None, None) };
        written.map_err(|e| {
            drop(file);
            let _ = std::fs::remove_file(path);
            e.message()
        })
    }

    /// File name of the module containing `address` and the offset within it.
    fn module_at(address: usize) -> Option<(String, usize)> {
        let mut module = HMODULE::default();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        unsafe { GetModuleHandleExW(flags, PCWSTR(address as *const u16), &mut module) }.ok()?;
        let mut buf = [0u16; 260];
        let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        let name = path.file_name()?.to_string_lossy().into_owned();
        Some((name, address.wrapping_sub(module.0 as usize)))
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn install(_dir: std::path::PathBuf, _report: super::Report, _recorded: super::Recorded) {}
    pub fn quiet() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_names_sort_by_time() {
        assert_eq!(dump_name(2026, 12, 3, 9, 5, 7), "crash-2026-12-03-090507.dmp");
        assert!(dump_name(2026, 12, 3, 9, 5, 7) < dump_name(2026, 12, 13, 0, 0, 0));
    }

    #[test]
    fn keeps_only_the_newest_dumps() {
        let dir = std::env::temp_dir().join(format!("tubruk-crash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["crash-2026-01-01-000000.dmp", "crash-2026-03-01-000000.dmp", "crash-2026-02-01-000000.dmp", "crash.log", "other.dmp"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        let names = |paths: Vec<PathBuf>| paths.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(stale_dumps(&dir, 3)), ["crash-2026-01-01-000000.dmp"], "three old + one new = keep the two newest");
        assert_eq!(names(stale_dumps(&dir, 1)).len(), 3);
        assert!(stale_dumps(&dir, 10).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn describes_access_violation() {
        let text = describe(0xC000_0005, 0x7FF6_0000_1234, Some(("thorvg.dll", 0x1234)), Some((1, 0)), Ok(Path::new("C:/x/crash-a.dmp")));
        assert_eq!(text, "native crash: access violation (0xC0000005) at 0x00007FF600001234 (thorvg.dll+0x1234), writing 0x0000000000000000\nminidump: C:/x/crash-a.dmp");
        let text = describe(0xC000_00FD, 1, None, None, Err("disk full"));
        assert_eq!(text, "native crash: stack overflow (0xC00000FD) at 0x0000000000000001\nminidump failed: disk full");
    }

    /// Real test: a child process (this test itself) installs the handler and then really crashes.
    /// `cargo test -p platform --features crash -- --ignored native_crash`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn native_crash_writes_dump_and_log() {
        if let Ok(kind) = std::env::var("TUBRUK_CRASH_CHILD") {
            use windows::Win32::System::Diagnostics::Debug::{SEM_NOGPFAULTERRORBOX, SetErrorMode};
            // No "has stopped working" dialog from WER.
            unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX) };
            let dir = PathBuf::from(std::env::var("TUBRUK_CRASH_DIR").unwrap());
            install(&dir, |secs, msg| format!("=== {secs}\n{msg}\n"), |_, _| {});
            if kind == "overflow" {
                #[allow(unconditional_recursion)]
                fn deep(n: u64) -> u64 {
                    let pad = std::hint::black_box([n; 64]);
                    deep(pad[n as usize % 64] + 1) + pad[0]
                }
                std::hint::black_box(deep(0));
            }
            unsafe { std::ptr::write_volatile(std::ptr::null_mut::<u32>(), 1) };
            unreachable!();
        }
        for (kind, code) in [("access", "0xC0000005"), ("overflow", "0xC00000FD")] {
            let dir = std::env::temp_dir().join(format!("tubruk-crash-real-{kind}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "crash::tests::native_crash_writes_dump_and_log", "--ignored", "--nocapture", "--test-threads=1"])
                .env("TUBRUK_CRASH_CHILD", kind)
                .env("TUBRUK_CRASH_DIR", &dir)
                .status()
                .unwrap();
            assert!(!status.success(), "{kind}: child must crash");
            let log = std::fs::read_to_string(dir.join("crash.log")).unwrap_or_default();
            assert!(log.contains(code) && log.contains("minidump: "), "{kind}: {log}");
            let dumps = stale_dumps(&dir, 0);
            assert_eq!(dumps.len(), 1, "{kind}");
            assert!(std::fs::metadata(&dumps[0]).unwrap().len() > 10_000, "{kind}: dump has content");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
