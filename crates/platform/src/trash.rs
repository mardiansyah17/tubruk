//! Recycle Bin (Windows) / Trash (macOS). An item stays on its own drive there, so putting a big folder in and
//! taking it out again are renames, not copies.
// ponytail: Linux has no implementation (`Unsupported`); the freedesktop.org trash spec can fill `imp::put`.

use std::io;
use std::path::{Path, PathBuf};

/// Name of the bin in texts shown to the user.
pub const NAME: &str = if cfg!(target_os = "macos") { "Trash" } else { "Recycle Bin" };

/// Move `path` to the bin. Returns where it lies there, for [`restore`]; `None` if the OS doesn't tell.
/// `ErrorKind::Unsupported`: there is no bin for this path (network and removable drives, item too big);
/// nothing was deleted then. Blocks; call it from a background thread.
pub fn put(path: &Path) -> io::Result<Option<PathBuf>> {
    imp::put(path)
}

/// Move `item` (from [`put`]) back to `path`, which must not exist.
pub fn restore(item: &Path, path: &Path) -> io::Result<()> {
    if path.symlink_metadata().is_ok() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} already exists", path.display())));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(item, path)?;
    if let Some(info) = info_file(item) {
        let _ = std::fs::remove_file(info);
    }
    Ok(())
}

/// Windows describes `$RABC123.txt` (the contents) in `$IABC123.txt` next to it: the entry shown in the Recycle Bin.
fn info_file(item: &Path) -> Option<PathBuf> {
    let id = item.file_name()?.to_str()?.strip_prefix("$R")?;
    Some(item.with_file_name(format!("$I{id}")))
}

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use windows::Win32::Foundation::E_ABORT;
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
    use windows::Win32::UI::Shell::{
        FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
        IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };
    use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, Result, implement};

    #[derive(Default)]
    struct Outcome {
        /// The shell was about to delete for good instead of recycling.
        refused: bool,
        error: Option<windows::core::Error>,
        deleted: bool,
        item: Option<PathBuf>,
    }

    pub(super) fn put(path: &Path) -> io::Result<Option<PathBuf>> {
        // The shell only takes absolute paths with backslashes.
        let path = std::path::absolute(path)?;
        // Shell operations want a single-threaded apartment; the caller's thread may be in another COM mode.
        let run = std::thread::Builder::new().name("recycle".into()).spawn(move || unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().map_err(io::Error::other)?;
            let result = recycle(&path);
            CoUninitialize();
            result
        })?;
        run.join().unwrap_or_else(|_| Err(io::Error::other("the shell operation failed")))
    }

    unsafe fn recycle(path: &Path) -> io::Result<Option<PathBuf>> {
        let outcome = Rc::new(RefCell::new(Outcome::default()));
        let run = || unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOFX_EARLYFAILURE | FOFX_RECYCLEONDELETE)?;
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
            let sink: IFileOperationProgressSink = Sink(outcome.clone()).into();
            op.DeleteItem(&item, &sink)?;
            op.PerformOperations()
        };
        let performed: Result<()> = run();
        let outcome = outcome.take();
        if outcome.refused {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "the Recycle Bin is not available for this item"));
        }
        if let Some(e) = outcome.error {
            return Err(io::Error::other(e.message()));
        }
        performed.map_err(|e| io::Error::other(e.message()))?;
        match outcome.deleted {
            true => Ok(outcome.item),
            false => Err(io::Error::other("the item could not be moved to the Recycle Bin")),
        }
    }

    #[implement(IFileOperationProgressSink)]
    struct Sink(Rc<RefCell<Outcome>>);

    impl IFileOperationProgressSink_Impl for Sink_Impl {
        fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> Result<()> {
            // Without this flag the item would be deleted for good, and without asking.
            if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
                self.0.borrow_mut().refused = true;
                return Err(E_ABORT.into());
            }
            Ok(())
        }

        fn PostDeleteItem(&self, _: u32, _: Ref<IShellItem>, result: HRESULT, created: Ref<IShellItem>) -> Result<()> {
            let mut outcome = self.0.borrow_mut();
            match result.ok() {
                Ok(()) => outcome.deleted = true,
                Err(e) => outcome.error = Some(e),
            }
            if let Some(item) = created.as_ref() {
                unsafe {
                    if let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                        outcome.item = name.to_string().ok().map(PathBuf::from);
                        CoTaskMemFree(Some(name.0 as _));
                    }
                }
            }
            Ok(())
        }

        fn StartOperations(&self) -> Result<()> {
            Ok(())
        }
        fn FinishOperations(&self, _: HRESULT) -> Result<()> {
            Ok(())
        }
        fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
            Ok(())
        }
        fn PostRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> {
            Ok(())
        }
        fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
            Ok(())
        }
        fn PostMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> {
            Ok(())
        }
        fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
            Ok(())
        }
        fn PostCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> {
            Ok(())
        }
        fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
            Ok(())
        }
        fn PostNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, _: HRESULT, _: Ref<IShellItem>) -> Result<()> {
            Ok(())
        }
        fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
            Ok(())
        }
        fn ResetTimer(&self) -> Result<()> {
            Ok(())
        }
        fn PauseTimer(&self) -> Result<()> {
            Ok(())
        }
        fn ResumeTimer(&self) -> Result<()> {
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{CStr, CString, OsStr, c_char};
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr;

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};

    pub(super) fn put(path: &Path) -> io::Result<Option<PathBuf>> {
        let c_path = CString::new(path.as_os_str().as_bytes())?;
        autoreleasepool(|_| unsafe {
            let url: Option<Retained<AnyObject>> = msg_send![
                class!(NSURL),
                fileURLWithFileSystemRepresentation: c_path.as_ptr(),
                isDirectory: path.is_dir(),
                relativeToURL: ptr::null_mut::<AnyObject>()
            ];
            let url = url.ok_or(io::ErrorKind::InvalidInput)?;
            let manager: Retained<AnyObject> = msg_send![class!(NSFileManager), defaultManager];
            // Both results are autoreleased, hence plain pointers.
            let mut item: *mut AnyObject = ptr::null_mut();
            let mut error: *mut AnyObject = ptr::null_mut();
            let done: Bool = msg_send![&*manager, trashItemAtURL: &*url, resultingItemURL: &mut item, error: &mut error];
            if !done.as_bool() {
                /// `NSFeatureUnsupportedError`: the volume has no Trash.
                const UNSUPPORTED: isize = 3328;
                let code: isize = if error.is_null() { 0 } else { msg_send![error, code] };
                return match code {
                    UNSUPPORTED => Err(io::Error::new(io::ErrorKind::Unsupported, "the Trash is not available for this item")),
                    _ => Err(io::Error::other(format!("the item could not be moved to the Trash (error {code})"))),
                };
            }
            if item.is_null() {
                return Ok(None);
            }
            let name: *const c_char = msg_send![item, fileSystemRepresentation];
            Ok((!name.is_null()).then(|| PathBuf::from(OsStr::from_bytes(CStr::from_ptr(name).to_bytes()))))
        })
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use std::io;
    use std::path::{Path, PathBuf};

    pub(super) fn put(_: &Path) -> io::Result<Option<PathBuf>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_file_sits_next_to_the_contents() {
        assert_eq!(info_file(Path::new("bin/$RAB12.txt")), Some(PathBuf::from("bin/$IAB12.txt")));
        assert_eq!(info_file(Path::new("bin/$RAB12")), Some(PathBuf::from("bin/$IAB12")));
        assert_eq!(info_file(Path::new(".Trash/notes.txt")), None);
    }

    /// Uses the real bin and leaves nothing in it. `TRASH_DIR=folder` tests another drive:
    /// `cargo test -p platform --features trash -- --ignored real_bin`
    #[test]
    #[ignore]
    fn real_bin_roundtrip() {
        let base = std::env::var_os("TRASH_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
        let root = base.join(format!("tubruk-trash-{}", std::process::id()));
        let folder = root.join("folder");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        for i in 0..2000 {
            std::fs::write(folder.join("sub").join(format!("{i}.txt")), "x").unwrap();
        }
        let start = std::time::Instant::now();
        let item = put(&folder).unwrap().expect("the bin tells where the item is");
        println!("put: {:?} → {}", start.elapsed(), item.display());
        assert!(!folder.exists() && item.exists());

        std::fs::create_dir(&folder).unwrap();
        assert_eq!(restore(&item, &folder).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        std::fs::remove_dir(&folder).unwrap();
        restore(&item, &folder).unwrap();
        assert_eq!(std::fs::read_dir(folder.join("sub")).unwrap().count(), 2000);
        assert!(!item.exists() && info_file(&item).is_none_or(|i| !i.exists()), "nothing stays in the bin");

        assert!(put(&root.join("missing")).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
