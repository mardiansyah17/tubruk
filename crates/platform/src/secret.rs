//! Small secrets (account tokens) in the OS credential store: Windows Credential Manager
//! (generic credential, target = the given name, visible in Control Panel) or the macOS login Keychain
//! (generic password, service = the given name, visible in Keychain Access).

use std::io;

#[cfg(windows)]
mod imp {
    use std::io;

    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW};
    use windows::core::{HSTRING, PWSTR};

    fn not_found(e: &windows::core::Error) -> bool {
        e.code() == ERROR_NOT_FOUND.to_hresult()
    }

    pub fn get(target: &str) -> io::Result<Option<String>> {
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `cred` is filled by Windows and freed by `CredFree` after the blob is copied.
        unsafe {
            match CredReadW(&HSTRING::from(target), CRED_TYPE_GENERIC, None, &mut cred) {
                Ok(()) => {}
                Err(e) if not_found(&e) => return Ok(None),
                Err(e) => return Err(io::Error::other(e)),
            }
            let c = &*cred;
            let blob = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec();
            CredFree(cred as *const _);
            String::from_utf8(blob).map(Some).map_err(io::Error::other)
        }
    }

    pub fn set(target: &str, value: &str) -> io::Result<()> {
        let mut name: Vec<u16> = target.encode_utf16().chain([0]).collect();
        let mut blob = value.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(name.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: all pointers in `cred` live until the call finishes.
        unsafe { CredWriteW(&cred, 0) }.map_err(io::Error::other)
    }

    pub fn delete(target: &str) -> io::Result<()> {
        // SAFETY: only the target string.
        match unsafe { CredDeleteW(&HSTRING::from(target), CRED_TYPE_GENERIC, None) } {
            Err(e) if !not_found(&e) => Err(io::Error::other(e)),
            _ => Ok(()),
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::io;

    use security_framework::base::Error;
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    const ACCOUNT: &str = "tubruk";
    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;

    fn found<T>(result: Result<T, Error>) -> io::Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(io::Error::other(e)),
        }
    }

    pub fn get(target: &str) -> io::Result<Option<String>> {
        found(get_generic_password(target, ACCOUNT))?.map(|b| String::from_utf8(b).map_err(io::Error::other)).transpose()
    }

    pub fn set(target: &str, value: &str) -> io::Result<()> {
        set_generic_password(target, ACCOUNT, value.as_bytes()).map_err(io::Error::other)
    }

    pub fn delete(target: &str) -> io::Result<()> {
        found(delete_generic_password(target, ACCOUNT)).map(drop)
    }
}

// ponytail: no secret storage on Linux yet; use Secret Service when porting.
#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use std::io;

    fn unsupported() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, "secure credential storage is not available on this OS yet")
    }

    pub fn get(_: &str) -> io::Result<Option<String>> {
        Ok(None)
    }

    pub fn set(_: &str, _: &str) -> io::Result<()> {
        Err(unsupported())
    }

    pub fn delete(_: &str) -> io::Result<()> {
        Ok(())
    }
}

/// The secret named `target`; `None` if there is none.
pub fn get(target: &str) -> io::Result<Option<String>> {
    imp::get(target)
}

/// Save (or overwrite) the secret `target`.
pub fn set(target: &str, value: &str) -> io::Result<()> {
    imp::set(target, value)
}

/// Delete the secret `target` (fine if it doesn't exist).
pub fn delete(target: &str) -> io::Result<()> {
    imp::delete(target)
}

#[cfg(test)]
mod tests {
    /// Writes to the real Credential Manager/Keychain: `cargo test -p platform --features secret -- --ignored secret`.
    #[test]
    #[ignore]
    fn secret_round_trip() {
        let target = "tubruk-test/secret-round-trip";
        super::set(target, "secret ✓").unwrap();
        assert_eq!(super::get(target).unwrap().as_deref(), Some("secret ✓"));
        super::delete(target).unwrap();
        assert_eq!(super::get(target).unwrap(), None);
        super::delete(target).unwrap();
    }
}
