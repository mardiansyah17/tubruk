//! Installing an update downloaded from GitHub Releases. Windows: the Inno Setup installer does everything.
//! macOS: the app inside `Tubruk.dmg` is copied next to the running bundle and checked while the app
//! keeps running ([`prepare_installer`]); a small shell script then swaps the two after the app has quit
//! and reopens it ([`run_installer`]).

pub use imp::{check_installable, installer_asset, prepare_installer, run_installer};

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::io;
    use std::path::{Path, PathBuf};

    /// Installer asset name in GitHub releases for this OS (created by `release.sh`), or `None` if there is
    /// nothing to update here: the updater is off.
    pub fn installer_asset() -> Option<&'static str> {
        cfg!(windows).then_some("tubruk-setup.exe")
    }

    /// Error (for the user) if an update can't be installed at the app's current location. Checked before downloading.
    pub fn check_installable() -> io::Result<()> {
        Ok(())
    }

    /// The slow part of installing `asset` (version `version`), done in the background while the app runs.
    /// Returns the path for [`run_installer`].
    pub fn prepare_installer(asset: &Path, _version: &str) -> io::Result<PathBuf> {
        Ok(asset.to_path_buf())
    }

    /// Run the prepared installer (Inno Setup): only a progress window, the running app is closed by
    /// the installer and reopened after it finishes.
    pub fn run_installer(path: &Path) -> io::Result<()> {
        std::process::Command::new(path).args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]).spawn().map(drop)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};

    /// Wait for the app (`$1`) to exit, then replace bundle `$2` with `$3`, keeping the old one at `$4` until
    /// the new one has been launched with `$5` (`open`). Any failure puts the old version back and opens it.
    /// An app that is still running after a minute is left alone.
    const SWAP: &str = r#"
n=0
while kill -0 "$1" 2>/dev/null; do
    n=$((n + 1))
    [ "$n" -gt 600 ] && echo "the app did not quit" && exit 1
    sleep 0.1
done
rm -rf "$4"
if mv "$2" "$4"; then
    if mv "$3" "$2" && "$5" "$2"; then
        rm -rf "$4"
        exit 0
    fi
    echo "update failed, restoring the previous version"
    [ -e "$2" ] && rm -rf "$2"
    mv "$4" "$2"
fi
"$5" "$2"
exit 1
"#;

    /// Asset name in GitHub releases (created by `release.sh`), or `None` outside a `.app` bundle
    /// (`cargo run`): there is nothing to replace, so the updater is off.
    pub fn installer_asset() -> Option<&'static str> {
        running_bundle().map(|_| "Tubruk.dmg")
    }

    /// Error (for the user) if an update can't be installed at the app's current location. Checked before downloading.
    pub fn check_installable() -> io::Result<()> {
        installable(&running_bundle().ok_or_else(no_bundle)?)
    }

    /// Copy the app out of the `asset` disk image to next to the running bundle and check it, while the app keeps
    /// running. Returns the copy, for [`run_installer`]. A valid copy left by an earlier run is reused.
    pub fn prepare_installer(asset: &Path, version: &str) -> io::Result<PathBuf> {
        prepare(&running_bundle().ok_or_else(no_bundle)?, asset, version)
    }

    /// Start the script that swaps in the `staged` bundle; the app must quit right after this.
    /// Its output goes to `tubruk-update.log` in the temp folder.
    pub fn run_installer(staged: &Path) -> io::Result<()> {
        let log = std::fs::File::create(std::env::temp_dir().join("tubruk-update.log"))?;
        swap_after_exit(std::process::id(), &running_bundle().ok_or_else(no_bundle)?, staged, "/usr/bin/open", log).map(drop)
    }

    fn no_bundle() -> io::Error {
        io::Error::other("Tubruk isn't running from an app bundle")
    }

    fn running_bundle() -> Option<PathBuf> {
        bundle_of(&std::env::current_exe().ok()?)
    }

    /// `X.app/Contents/MacOS/x` → `X.app`.
    fn bundle_of(exe: &Path) -> Option<PathBuf> {
        let resources = crate::bundle_resources(exe.parent()?)?;
        let bundle = resources.parent()?.parent()?;
        (bundle.extension()? == "app").then(|| bundle.to_path_buf())
    }

    /// Hidden sibling of `bundle` (same volume, so swapping is only a rename): `.Tubruk.app.new`.
    fn sibling(bundle: &Path, suffix: &str) -> PathBuf {
        let name = bundle.file_name().unwrap_or_default().to_string_lossy();
        bundle.with_file_name(format!(".{name}.{suffix}"))
    }

    fn installable(bundle: &Path) -> io::Result<()> {
        // Opened straight from the disk image or the Downloads folder: macOS runs a read-only copy elsewhere.
        let translocated = bundle.components().any(|c| c.as_os_str() == "AppTranslocation");
        let probe = sibling(bundle, "probe");
        if translocated || std::fs::create_dir(&probe).and_then(|_| std::fs::remove_dir(&probe)).is_err() {
            return Err(io::Error::other("Tubruk can't replace itself here. Move Tubruk.app to the Applications folder, then open it from there"));
        }
        Ok(())
    }

    /// Run a system tool; its stdout+stderr, or an error containing them.
    fn run(command: &mut Command) -> io::Result<String> {
        let output = command.stdin(Stdio::null()).output()?;
        let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            return Ok(text.trim().to_string());
        }
        let tool = Path::new(command.get_program()).file_name().unwrap_or_default().to_string_lossy();
        Err(io::Error::other(format!("{tool}: {}", text.trim())))
    }

    fn plist_value(bundle: &Path, key: &str) -> io::Result<String> {
        run(Command::new("/usr/libexec/PlistBuddy").arg("-c").arg(format!("Print :{key}")).arg(bundle.join("Contents/Info.plist")))
    }

    /// Developer team that signed `bundle`; `None` for ad-hoc signatures.
    fn team(bundle: &Path) -> io::Result<Option<String>> {
        let info = run(Command::new("/usr/bin/codesign").arg("-dv").arg(bundle))?;
        Ok(info.lines().find_map(|l| l.strip_prefix("TeamIdentifier=")).filter(|t| *t != "not set").map(String::from))
    }

    /// `staged` is an intact build of the same app as `current`, with version `version` and signed by the same team.
    /// ponytail: with ad-hoc signatures this only proves the bundle is intact, not who made it (that rests on
    /// HTTPS to GitHub); signing releases with a Developer ID makes the team check effective.
    fn verify(staged: &Path, current: &Path, version: &str) -> io::Result<()> {
        for (key, expected) in [("CFBundleIdentifier", plist_value(current, "CFBundleIdentifier")?), ("CFBundleShortVersionString", version.into())] {
            let found = plist_value(staged, key)?;
            if found != expected {
                return Err(io::Error::other(format!("unexpected {key} in the update: {found} instead of {expected}")));
            }
        }
        let mut check = Command::new("/usr/bin/codesign");
        check.args(["--verify", "--deep", "--strict"]);
        if let Some(team) = team(current)? {
            check.arg(format!("-R=anchor apple generic and certificate leaf[subject.OU] = \"{team}\""));
        }
        run(check.arg(staged)).map(drop)
    }

    fn prepare(bundle: &Path, asset: &Path, version: &str) -> io::Result<PathBuf> {
        installable(bundle)?;
        let staged = sibling(bundle, "new");
        if staged.exists() {
            if verify(&staged, bundle, version).is_ok() {
                return Ok(staged);
            }
            std::fs::remove_dir_all(&staged)?;
        }
        let mount = std::env::temp_dir().join(format!("tubruk-update-mount-{}", std::process::id()));
        std::fs::create_dir_all(&mount)?;
        run(Command::new("/usr/bin/hdiutil").args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"]).arg(&mount).arg(asset))?;
        let copied = run(Command::new("/usr/bin/ditto").arg(mount.join("Tubruk.app")).arg(&staged));
        // A leftover mount is harmless; it must not fail the update.
        let _ = run(Command::new("/usr/bin/hdiutil").args(["detach", "-force"]).arg(&mount));
        let _ = std::fs::remove_dir(&mount);
        copied.and_then(|_| verify(&staged, bundle, version)).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&staged);
        })?;
        Ok(staged)
    }

    /// Run [`SWAP`] in its own process group, so it outlives the app.
    fn swap_after_exit(pid: u32, bundle: &Path, staged: &Path, opener: &str, log: std::fs::File) -> io::Result<Child> {
        use std::os::unix::process::CommandExt;
        Command::new("/bin/sh")
            .args(["-c", SWAP, "tubruk-update", &pid.to_string()])
            .args([bundle, staged, &sibling(bundle, "old")])
            .arg(opener)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0)
            .spawn()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs;

        fn temp(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("tubruk-update-test-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            dir
        }

        /// Minimal ad-hoc signed bundle.
        fn bundle(path: &Path, version: &str) {
            fs::create_dir_all(path.join("Contents/MacOS")).unwrap();
            fs::copy("/usr/bin/true", path.join("Contents/MacOS/tubruk")).unwrap();
            let plist = include_str!("../../app/resources/Info.plist").replace("@VERSION@", version);
            fs::write(path.join("Contents/Info.plist"), plist).unwrap();
            run(Command::new("/usr/bin/codesign").args(["--force", "--sign", "-"]).arg(path)).unwrap();
        }

        fn version(bundle: &Path) -> String {
            plist_value(bundle, "CFBundleShortVersionString").unwrap()
        }

        #[test]
        fn finds_the_bundle_of_the_exe() {
            assert_eq!(bundle_of(Path::new("/A/Tubruk.app/Contents/MacOS/tubruk")), Some("/A/Tubruk.app".into()));
            assert_eq!(bundle_of(Path::new("/src/target/debug/tubruk")), None);
            assert!(installable(Path::new("/private/var/folders/x/AppTranslocation/1/d/Tubruk.app")).is_err());
        }

        #[test]
        fn prepares_from_disk_image_and_swaps() {
            let dir = temp("swap");
            let (app, source) = (dir.join("Tubruk.app"), dir.join("source"));
            bundle(&app, "0.1.0");
            bundle(&source.join("Tubruk.app"), "0.2.0");
            let dmg = dir.join("Tubruk.dmg");
            run(Command::new("/usr/bin/hdiutil").args(["create", "-quiet", "-srcfolder"]).arg(&source).arg(&dmg)).unwrap();

            assert!(prepare(&app, &dmg, "0.3.0").is_err(), "not the promised version");
            assert!(!sibling(&app, "new").exists(), "a rejected copy is removed");
            let staged = prepare(&app, &dmg, "0.2.0").unwrap();
            assert_eq!(prepare(&app, Path::new("/missing.dmg"), "0.2.0").unwrap(), staged, "a valid copy is reused");
            assert_eq!(version(&app), "0.1.0", "the running app is untouched until it quits");

            // Swapped only after the process has exited.
            let mut running = Command::new("/bin/sleep").arg("1").spawn().unwrap();
            let log = || fs::File::create(dir.join("log")).unwrap();
            let mut swap = swap_after_exit(running.id(), &app, &staged, "/usr/bin/true", log()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert_eq!(version(&app), "0.1.0");
            running.wait().unwrap();
            assert!(swap.wait().unwrap().success());
            assert_eq!(version(&app), "0.2.0");
            assert!(!staged.exists() && !sibling(&app, "old").exists());

            // The new version doesn't launch, or is missing: the old one comes back.
            bundle(&staged, "0.3.0");
            for _ in 0..2 {
                assert!(!swap_after_exit(running.id(), &app, &staged, "/usr/bin/false", log()).unwrap().wait().unwrap().success());
                assert_eq!(version(&app), "0.2.0");
                assert!(!staged.exists() && !sibling(&app, "old").exists());
            }
            fs::remove_dir_all(&dir).unwrap();
        }

        /// `DMG=dist/Tubruk.dmg VERSION=0.1.0 cargo test -p platform -- --ignored real_disk_image`
        #[test]
        #[ignore = "needs a disk image from release.sh"]
        fn real_disk_image() {
            let dmg = fs::canonicalize(Path::new("../..").join(std::env::var("DMG").unwrap())).unwrap();
            let dir = temp("real");
            let app = dir.join("Tubruk.app");
            bundle(&app, "0.0.1");
            let staged = prepare(&app, &dmg, &std::env::var("VERSION").unwrap()).unwrap();
            assert!(staged.join("Contents/Resources/node").is_dir());
            fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn rejects_modified_bundles() {
            let dir = temp("verify");
            let (app, staged) = (dir.join("Tubruk.app"), dir.join(".Tubruk.app.new"));
            bundle(&app, "0.1.0");
            bundle(&staged, "0.2.0");
            verify(&staged, &app, "0.2.0").unwrap();
            let plist = staged.join("Contents/Info.plist");
            fs::write(&plist, fs::read_to_string(&plist).unwrap().replace("developer-tools", "games")).unwrap();
            assert!(verify(&staged, &app, "0.2.0").is_err());
            fs::remove_dir_all(&dir).unwrap();
        }
    }
}
