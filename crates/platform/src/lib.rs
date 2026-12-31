//! The only place for OS-specific code. Other crates call functions here,
//! instead of their own `cfg(windows)`.
//!
//! File dialogs and windows use GPUI APIs that are already cross-platform, so they aren't here.

#[cfg(feature = "lifecycle")]
pub mod app_lifecycle;
#[cfg(feature = "audio")]
pub mod audio;
#[cfg(feature = "crash")]
pub mod crash;
#[cfg(all(windows, feature = "zoom"))]
mod cursor;
#[cfg(feature = "image")]
pub mod image;
#[cfg(feature = "media")]
pub mod media;
#[cfg(feature = "overlay")]
pub mod overlay;
#[cfg(feature = "secret")]
pub mod secret;
#[cfg(feature = "trash")]
pub mod trash;
pub mod update;
#[cfg(feature = "video")]
pub mod video;
#[cfg(feature = "zoom")]
pub mod zoom;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const APP_DIR_NAME: &str = "tubruk";
/// Config folder name before the app was renamed to Tubruk; moved once to [`APP_DIR_NAME`].
const OLD_APP_DIR_NAME: &str = "code-editor";

/// User configuration folder (settings.json, keybindings.json, themes/, servers/, ...).
/// The old folder (`code-editor`) is moved here on the first call.
pub fn config_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| config_base().map(|base| migrate_dir(&base.join(OLD_APP_DIR_NAME), base.join(APP_DIR_NAME)))).clone()
}

/// `new`, after `old` has been moved there if `new` doesn't exist yet. If moving fails (e.g. a file
/// inside it is still open in an old version), `old` keeps being used so settings aren't lost; retried
/// on the next start.
fn migrate_dir(old: &Path, new: PathBuf) -> PathBuf {
    if !new.exists() && old.is_dir() && std::fs::rename(old, &new).is_err() {
        return old.to_path_buf();
    }
    new
}

/// The OS's parent config folder (`%APPDATA%`, `~/Library/Application Support`, `~/.config`).
fn config_base() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base
}

/// Default shell for the integrated terminal.
pub fn default_shell() -> String {
    #[cfg(windows)]
    return "powershell.exe".to_string();
    #[cfg(not(windows))]
    return std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
}

/// Folder of the data shipped with releases (Node.js, grammars): `Contents/Resources` if the exe is in a
/// macOS `.app` bundle (Apple wants `Contents/MacOS` to hold only code), otherwise the exe's folder.
pub fn resources_dir() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    Some(bundle_resources(&exe_dir).unwrap_or(exe_dir))
}

/// `X.app/Contents/MacOS` → `X.app/Contents/Resources`.
fn bundle_resources(exe_dir: &Path) -> Option<PathBuf> {
    let contents = exe_dir.parent()?;
    (exe_dir.file_name()? == "MacOS" && contents.file_name()? == "Contents").then(|| contents.join("Resources"))
}

/// macOS: an app opened from Finder/Dock only gets the system PATH (`/usr/bin:/bin:...`), so
/// `node`, `claude`, `cargo`, and Homebrew tools aren't found. PATH is taken from the user's login shell
/// (`-l -i`: `.zprofile` and `.zshrc`). Called at the very start of `main`, before any other thread exists.
/// Does nothing on other OSes or when launched from a terminal (`TERM` is set, PATH is already
/// complete).
///
/// An interactive shell takes ±0.6 s (more with zsh plugins), so the result is stored in
/// `<config>/login-path`: later starts use the stored value right away, and the shell runs
/// on a background thread only to refresh it.
// ponytail: a PATH change in the shell rc only takes effect on the second start after it. If it must be
// immediate, the new PATH has to be passed to every child process (shared env, not `set_var`).
pub fn import_login_shell_path() {
    if !MACOS || std::env::var_os("TERM").is_some() {
        return;
    }
    let cache = config_dir().map(|d| d.join("login-path"));
    let cached = cache.as_ref().and_then(|c| std::fs::read_to_string(c).ok()).filter(|p| !p.is_empty());
    match cached {
        Some(path) => {
            // SAFETY: called at the start of `main`, no other thread reads the environment yet.
            unsafe { std::env::set_var("PATH", &path) };
            std::thread::spawn(move || {
                if let (Some(fresh), Some(cache)) = (login_shell_path(), cache)
                    && fresh != path
                {
                    let _ = write_atomic(&cache, fresh.as_bytes());
                }
            });
        }
        None => {
            if let Some(fresh) = login_shell_path() {
                if let Some(cache) = &cache {
                    let _ = write_atomic(cache, fresh.as_bytes());
                }
                // SAFETY: as above, there is no background thread in this branch.
                unsafe { std::env::set_var("PATH", fresh) };
            }
        }
    }
}

/// PATH according to the user's interactive login shell, or `None` if the shell fails / takes over 5 s.
fn login_shell_path() -> Option<String> {
    const MARK: &str = "__TUBRUK_PATH__";
    let mut child = std::process::Command::new(default_shell())
        .args(["-l", "-i", "-c", &format!("printf '{MARK}%s{MARK}' \"$PATH\"")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    // A shell waiting for something in its rc must not hold up the app's launch.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while matches!(child.try_wait(), Ok(None)) {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let output = child.wait_with_output().ok()?;
    between_marks(&String::from_utf8_lossy(&output.stdout), MARK).map(str::to_string)
}

/// Text between two `mark`s (interactive shell output may start with an rc greeting/warning).
fn between_marks<'a>(text: &'a str, mark: &str) -> Option<&'a str> {
    let rest = &text[text.find(mark)? + mark.len()..];
    Some(&rest[..rest.find(mark)?]).filter(|s| !s.is_empty())
}

/// Running on macOS: Cmd keymap, ⌘ shortcut labels, Cmd+C/V in the terminal.
pub const MACOS: bool = cfg!(target_os = "macos");

/// The OS file manager's name in UI text ("Reveal in ...").
pub const FILE_MANAGER: &str = if MACOS { "Finder" } else { "File Explorer" };

/// Per-OS settings key suffix like VS Code (`terminal.integrated.defaultProfile.windows`).
pub const SETTINGS_OS: &str = if cfg!(windows) {
    "windows"
} else if cfg!(target_os = "macos") {
    "osx"
} else {
    "linux"
};

/// A shell that can be chosen as a terminal profile.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellProfile {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
}

impl ShellProfile {
    fn new(name: &str, program: impl Into<String>, args: &[&str]) -> Self {
        Self { name: name.into(), program: program.into(), args: args.iter().map(|a| a.to_string()).collect() }
    }
}

/// Installed shells. Detected once per process.
/// ponytail: shells installed while the app is running only show up after the app is reopened.
pub fn shell_profiles() -> &'static [ShellProfile] {
    static PROFILES: std::sync::OnceLock<Vec<ShellProfile>> = std::sync::OnceLock::new();
    PROFILES.get_or_init(detect_shells)
}

#[cfg(windows)]
fn detect_shells() -> Vec<ShellProfile> {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut out = Vec::new();
    if let Some(pwsh) = find_program("pwsh") {
        out.push(ShellProfile::new("PowerShell", pwsh.to_string_lossy(), &[]));
    }
    out.push(ShellProfile::new(if out.is_empty() { "PowerShell" } else { "Windows PowerShell" }, "powershell.exe", &[]));
    // Git Bash: common install locations, or next to git.exe from PATH (`Git\cmd\git.exe`).
    let from_git = find_program("git").and_then(|g| Some(g.parent()?.parent()?.to_path_buf()));
    let bash = [env("ProgramFiles"), env("ProgramFiles(x86)"), env("LOCALAPPDATA").map(|p| p.join("Programs")), None]
        .into_iter()
        .flatten()
        .map(|p| p.join("Git"))
        .chain(from_git)
        .map(|git| git.join("bin").join("bash.exe"))
        .find(|b| b.is_file());
    if let Some(bash) = bash {
        out.push(ShellProfile::new("Git Bash", bash.to_string_lossy(), &["--login", "-i"]));
    }
    out.push(ShellProfile::new("Command Prompt", "cmd.exe", &[]));
    let wsl = env("SystemRoot").map(|r| r.join("System32").join("wsl.exe")).filter(|p| p.is_file());
    if let Some(wsl) = wsl {
        let distros = background_command(&wsl.to_string_lossy()).args(["-l", "-q"]).output();
        for distro in distros.ok().filter(|o| o.status.success()).map(|o| wsl_distros(&o.stdout)).unwrap_or_default() {
            out.push(ShellProfile::new(&format!("{distro} (WSL)"), wsl.to_string_lossy(), &["-d", &distro]));
        }
    }
    out
}

/// Distro names from `wsl.exe -l -q` output (UTF-16LE); Docker's internal distros are skipped.
#[cfg_attr(not(windows), allow(dead_code))]
fn wsl_distros(stdout: &[u8]) -> Vec<String> {
    let units: Vec<u16> = stdout.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
    String::from_utf16_lossy(&units)
        .lines()
        .map(|l| l.trim_matches(['\u{feff}', '\0', ' ', '\r']).to_string())
        .filter(|l| !l.is_empty() && !l.starts_with("docker-desktop"))
        .collect()
}

#[cfg(not(windows))]
fn detect_shells() -> Vec<ShellProfile> {
    let mut out: Vec<ShellProfile> = Vec::new();
    let listed = std::fs::read_to_string("/etc/shells").unwrap_or_default();
    let shells = std::iter::once(default_shell()).chain(listed.lines().map(str::trim).filter(|l| l.starts_with('/')).map(String::from));
    for path in shells.filter(|p| Path::new(p).is_file()) {
        let name = Path::new(&path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
        if !out.iter().any(|p| p.name == name) {
            out.push(ShellProfile::new(&name, path, &[]));
        }
    }
    out
}

/// Background process (e.g. a language server) without a console window. On Windows a program name without
/// an extension is looked up in PATH with the PATHEXT extensions (via [`find_program`]), so npm `.cmd`
/// shims are found too (`Command::new` itself only tries `.exe`).
pub fn background_command(program: &str) -> std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = std::process::Command::new(find_program(program).unwrap_or_else(|| program.into()));
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    // A program on PATH is left to the OS; only one found nowhere but in `install_dirs` needs its full path.
    #[cfg(not(windows))]
    {
        let installed = find_program(program).filter(|p| install_dirs().iter().any(|d| p.parent() == Some(d)));
        std::process::Command::new(installed.unwrap_or_else(|| program.into()))
    }
}

/// Give `child` `grace` time to exit on its own (e.g. after `shutdown`/`exit`), then
/// force it to stop. Runs on its own thread, doesn't block the caller.
pub fn reap(mut child: std::process::Child, grace: std::time::Duration) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + grace;
        while std::time::Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
    })
}

/// Location of the program [`background_command`] will run: a path pointing to a file, or
/// a name looked up in PATH. On Windows names without an extension are only matched with PATHEXT
/// extensions (files without an extension can't be run there), and a program missing from this process's PATH is
/// looked up in the PATH saved in the registry: one installed after the editor (or the terminal it was started from)
/// was opened is only there. Last come the folders in [`install_dirs`].
pub fn find_program(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 {
        return p.is_file().then(|| p.to_path_buf());
    }
    let in_path = |path: std::ffi::OsString| find_program_in(&std::env::split_paths(&path).collect::<Vec<_>>(), program);
    std::env::var_os("PATH").and_then(in_path).or_else(|| saved_paths().into_iter().find_map(in_path)).or_else(|| find_program_in(&install_dirs(), program))
}

/// Folders the official installers of the agent CLIs put their program in, and on macOS Homebrew's. They don't all add it
/// to PATH, and on macOS a PATH changed in a shell profile only reaches the editor after a restart.
fn install_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::home_dir().map(|h| h.join(".local").join("bin")).into_iter().collect();
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|_| cfg!(windows)).map(PathBuf::from) {
        dirs.push(local.join("Programs").join("OpenAI").join("Codex").join("bin"));
        dirs.push(local.join("agy").join("bin"));
    }
    if MACOS {
        // Apple Silicon, Intel.
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    dirs
}

/// Shell line that downloads and runs the install script published at `url` + `.ps1` (Windows) or `.sh`. On Windows it
/// works in every terminal profile (PowerShell, Command Prompt, Git Bash).
pub fn install_script_line(url: &str) -> String {
    script_line(url, cfg!(windows))
}

fn script_line(url: &str, windows: bool) -> String {
    match windows {
        true => format!("powershell.exe -ExecutionPolicy ByPass -c \"irm {url}.ps1 | iex\""),
        false => format!("curl -fsSL {url}.sh | bash"),
    }
}

/// Shell line that runs the program at `path` in any terminal profile. The full path because a terminal may not have the
/// program on its PATH yet, and because PowerShell would pick npm's `.ps1` shim, which its default policy blocks.
// ponytail: `$` in the path is still expanded by the shell around it on Windows.
pub fn program_line(path: &Path, args: &str) -> String {
    quoted_line(&path.to_string_lossy(), args, cfg!(windows))
}

fn quoted_line(path: &str, args: &str, windows: bool) -> String {
    match windows {
        true => format!("powershell.exe -c \"& '{}' {args}\"", path.replace('\'', "''")),
        false => format!("'{}' {args}", path.replace('\'', r"'\''")),
    }
}

/// The user and machine PATH as saved in the registry, with `%VARIABLES%` expanded.
#[cfg(windows)]
fn saved_paths() -> Vec<std::ffi::OsString> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(key: isize, subkey: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut u16, size: *mut u32) -> i32;
    }
    const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
    /// `RRF_RT_REG_SZ`; `REG_EXPAND_SZ` values are expanded into it.
    const STRING: u32 = 2;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let read = |key: isize, subkey: &str| {
        // The longest value an environment variable can have.
        let mut data = vec![0u16; 32_768];
        let mut size = (data.len() * 2) as u32;
        let (subkey, value) = (wide(subkey), wide("Path"));
        // SAFETY: both names end in NUL, and `size` is the size of `data` in bytes.
        let status = unsafe { RegGetValueW(key, subkey.as_ptr(), value.as_ptr(), STRING, std::ptr::null_mut(), data.as_mut_ptr(), &mut size) };
        let end = data.iter().position(|c| *c == 0).unwrap_or(data.len());
        (status == 0 && end > 0).then(|| std::ffi::OsString::from_wide(&data[..end]))
    };
    let machine = read(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment");
    read(HKEY_CURRENT_USER, "Environment").into_iter().chain(machine).collect()
}

#[cfg(not(windows))]
fn saved_paths() -> Vec<std::ffi::OsString> {
    Vec::new()
}

/// Program named `program` in one of `dirs`, with the extension rules of [`find_program`].
pub fn find_program_in(dirs: &[PathBuf], program: &str) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) && Path::new(program).extension().is_none() {
        let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        exts.split(';').filter(|e| !e.is_empty()).map(|e| format!("{program}{e}")).collect()
    } else {
        vec![program.to_string()]
    };
    dirs.iter().find_map(|dir| names.iter().map(|n| dir.join(n)).find(|f| f.is_file()))
}

/// Python interpreter inside the virtual environment `dir` (`Scripts\python.exe` on Windows,
/// `bin/python` elsewhere); `None` if `dir` isn't a venv (no `pyvenv.cfg`).
pub fn venv_python(dir: &Path) -> Option<PathBuf> {
    let python = if cfg!(windows) { dir.join("Scripts").join("python.exe") } else { dir.join("bin").join("python") };
    (dir.join("pyvenv.cfg").is_file() && python.is_file()).then_some(python)
}

/// Contents of `url` (GET, following redirects) via the OS's built-in `curl`.
pub fn http_get(url: &str) -> io::Result<Vec<u8>> {
    let output = background_command(&system_tool("curl")).args(["-fsSL", "--retry", "2", url]).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!("download failed: {}", String::from_utf8_lossy(&output.stderr).trim())));
    }
    Ok(output.stdout)
}

/// HTTP `method` request to `url` via the OS's built-in `curl`: (status, response body). Headers and
/// body are sent as curl config over stdin, so tokens in headers aren't visible in the process
/// argument list. 4xx/5xx statuses aren't errors; only a failed connection is an error.
pub fn http_request(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> io::Result<(u16, Vec<u8>)> {
    use std::io::Write;
    let mut child = background_command(&system_tool("curl"))
        .args(["-sSL", "--max-time", "30", "-K", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let config = curl_config(method, url, headers, body);
    child.stdin.take().ok_or_else(|| io::Error::other("curl stdin"))?.write_all(config.as_bytes())?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!("request failed: {}", String::from_utf8_lossy(&output.stderr).trim())));
    }
    let mut out = output.stdout;
    // The last line of `write-out` = the status code.
    let split = out.iter().rposition(|&b| b == b'\n').ok_or_else(|| io::Error::other("no status from curl"))?;
    let status = String::from_utf8_lossy(&out[split + 1..]).trim().parse().map_err(|_| io::Error::other("bad status from curl"))?;
    out.truncate(split);
    Ok((status, out))
}

/// curl config (`-K -`) for [`http_request`]: values quoted, `\` and `"` escaped.
fn curl_config(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> String {
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r"));
    let mut config = format!("url = {}\nrequest = {}\nwrite-out = \"\\n%{{http_code}}\"\n", quote(url), quote(method));
    for (name, value) in headers {
        config += &format!("header = {}\n", quote(&format!("{name}: {value}")));
    }
    if let Some(body) = body {
        config += &format!("data-binary = {}\n", quote(body));
    }
    config
}

/// Create a new executable for downloads that carry no Unix permissions.
pub fn create_executable(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o755);
    }
    options.write(true).create_new(true).open(path)
}

/// Extract an archive (`.zip`, `.tar.gz`, `.tar.xz`) into folder `dest` via the OS's built-in `tar`.
/// ponytail: GNU tar on Linux doesn't open `.zip`; use `unzip` there when porting to Linux.
pub fn extract(archive: &Path, dest: &Path) -> io::Result<()> {
    let output = background_command(&system_tool("tar")).arg("-xf").arg(archive).arg("-C").arg(dest).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!("extract failed: {}", String::from_utf8_lossy(&output.stderr).trim())));
    }
    Ok(())
}

/// Show `path` (file or folder) selected in the OS file manager: Explorer, Finder,
/// or its parent folder via `xdg-open`.
pub fn reveal_in_file_manager(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer needs `/select,"path"` whole in a single argument and only understands `\` (with
        // `/` it opens the Documents folder); its exit code is 1 even on success.
        let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from);
        let path = path.display().to_string().replace('/', "\\");
        std::process::Command::new(root.join("explorer.exe")).raw_arg(format!("/select,\"{path}\"")).spawn().map(drop)
    }
    #[cfg(target_os = "macos")]
    return std::process::Command::new("open").arg("-R").arg(path).spawn().map(drop);
    #[cfg(not(any(windows, target_os = "macos")))]
    return std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn().map(drop);
}

/// OS built-in program. On Windows taken from System32 so it isn't confused with other versions
/// on PATH (e.g. Git Bash's GNU tar, which doesn't open zips and reads `C:` as a host).
fn system_tool(name: &str) -> String {
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        let exe = PathBuf::from(root).join("System32").join(format!("{name}.exe"));
        if exe.is_file() {
            return exe.to_string_lossy().into_owned();
        }
    }
    name.to_string()
}

/// The OS's default monospace font for the editor.
pub fn default_monospace_font() -> &'static str {
    if cfg!(windows) {
        "Consolas"
    } else if cfg!(target_os = "macos") {
        "Menlo"
    } else {
        "DejaVu Sans Mono"
    }
}

/// The OS's default sans-serif font for the UI (tabs, sidebar, status bar).
pub fn default_ui_font() -> &'static str {
    if cfg!(windows) {
        "Segoe UI"
    } else if cfg!(target_os = "macos") {
        ".SystemUIFont"
    } else {
        "Noto Sans"
    }
}

/// How the window titlebar is drawn.
#[derive(Clone, Copy, Debug)]
pub struct TitleBarStyle {
    /// The system titlebar is hidden and the app draws its own titlebar.
    pub custom: bool,
    /// The app also draws the minimize/maximize/close buttons (Windows). On macOS the
    /// traffic light buttons still belong to the system.
    pub draws_window_controls: bool,
    /// Empty space on the left of the titlebar for system buttons (px).
    pub left_inset: f32,
}

pub fn title_bar_style() -> TitleBarStyle {
    if cfg!(windows) {
        TitleBarStyle { custom: true, draws_window_controls: true, left_inset: 0. }
    } else if cfg!(target_os = "macos") {
        TitleBarStyle { custom: true, draws_window_controls: false, left_inset: 72. }
    } else {
        // ponytail: Linux uses system decorations; a custom titlebar needs client-side
        // decorations (`WindowOptions::window_decorations`) and our own buttons.
        TitleBarStyle { custom: false, draws_window_controls: false, left_inset: 0. }
    }
}

/// Write a file via a temporary file then rename, so the old file isn't corrupted
/// if the process dies mid-write. `rename` overwrites the destination file on all supported
/// OSes (on Windows via MoveFileExW + REPLACE_EXISTING).
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let name = path.file_name().ok_or_else(|| io::Error::other("path has no file name"))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// OS name and version for bug reports, e.g. `Windows 11 (10.0.26300)`. Runs an OS tool; without its answer
/// only the OS name.
pub fn os_description() -> String {
    #[cfg(windows)]
    {
        let output = background_command(&system_tool("cmd")).args(["/d", "/c", "ver"]).output();
        windows_name(&output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default())
    }
    #[cfg(not(windows))]
    {
        let version = background_command("sw_vers").arg("-productVersion").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        let name = if MACOS { "macOS" } else { std::env::consts::OS };
        format!("{name} {}", version.unwrap_or_default()).trim_end().to_string()
    }
}

/// `Windows 11 (10.0.26300)` from the output of `ver`; the words around the version are localized. Windows 11
/// still calls itself 10.0, only the build number tells them apart.
#[cfg(windows)]
fn windows_name(ver: &str) -> String {
    let version = ver.split(|c: char| !(c.is_ascii_digit() || c == '.')).find(|v| v.split('.').count() >= 3);
    let Some(version) = version else { return "Windows".into() };
    let build = version.split('.').nth(2).and_then(|b| b.parse::<u32>().ok()).unwrap_or(0);
    format!("Windows {} ({version})", if build >= 22000 { "11" } else { "10" })
}

/// Current offset of local time from UTC, in seconds (WIB = 25200).
pub fn utc_offset_seconds() -> i64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct TimeZoneInformation {
            bias: i32,
            standard_name: [u16; 32],
            standard_date: [u16; 8],
            standard_bias: i32,
            daylight_name: [u16; 32],
            daylight_date: [u16; 8],
            daylight_bias: i32,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetTimeZoneInformation(info: *mut TimeZoneInformation) -> u32;
        }
        let mut tz = TimeZoneInformation { bias: 0, standard_name: [0; 32], standard_date: [0; 8], standard_bias: 0, daylight_name: [0; 32], daylight_date: [0; 8], daylight_bias: 0 };
        // SAFETY: `tz` has the same size and layout as TIME_ZONE_INFORMATION.
        let id = unsafe { GetTimeZoneInformation(&mut tz) };
        // Bias in minutes with the opposite sign (UTC = local + bias); 1 = standard, 2 = DST.
        let bias = tz.bias + match id {
            1 => tz.standard_bias,
            2 => tz.daylight_bias,
            _ => 0,
        };
        -(bias as i64) * 60
    }
    #[cfg(unix)]
    {
        // `localtime_r` reads the time zone once and caches it; cheap to call while
        // rendering (it used to be `date +%z` = one new process, ±3 ms, per call).
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as libc::time_t;
        // SAFETY: `tm` is fully filled in by `localtime_r` on success (not null).
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { libc::localtime_r(&now, &mut tm) }.is_null() {
            return 0;
        }
        tm.tm_gmtoff as i64
    }
    #[cfg(not(any(windows, unix)))]
    return 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn saved_path_is_read_and_expanded() {
        // The machine PATH always contains `%SystemRoot%\system32`.
        let dirs: Vec<PathBuf> = saved_paths().iter().flat_map(std::env::split_paths).collect();
        assert!(find_program_in(&dirs, "cmd").is_some(), "{dirs:?}");
    }

    #[test]
    fn curl_config_quotes_values() {
        let config = curl_config("POST", "https://x/a", &[("Authorization", "Bearer t\"k")], Some(r#"{"a":"b\\c"}"#));
        assert_eq!(
            config,
            "url = \"https://x/a\"\nrequest = \"POST\"\nwrite-out = \"\\n%{http_code}\"\nheader = \"Authorization: Bearer t\\\"k\"\ndata-binary = \"{\\\"a\\\":\\\"b\\\\\\\\c\\\"}\"\n"
        );
    }

    #[test]
    fn bundle_resources_only_inside_app_bundle() {
        assert_eq!(bundle_resources(Path::new("/Applications/Tubruk.app/Contents/MacOS")), Some(PathBuf::from("/Applications/Tubruk.app/Contents/Resources")));
        assert_eq!(bundle_resources(Path::new("/x/target/release")), None);
        assert_eq!(bundle_resources(Path::new("/x/MacOS")), None);
    }

    #[test]
    fn login_path_between_marks() {
        assert_eq!(between_marks("Welcome\nMMa:/bMM", "MM"), Some("a:/b"));
        assert_eq!(between_marks("MMMM", "MM"), None);
        assert_eq!(between_marks("no marks", "MM"), None);
    }

    #[test]
    fn reap_kills_process_that_keeps_running() {
        // A shell with stdin open waits for input forever: it must be killed after a delay.
        let child = background_command(&default_shell()).stdin(std::process::Stdio::piped()).spawn().unwrap();
        let start = std::time::Instant::now();
        reap(child, std::time::Duration::from_millis(200)).join().unwrap();
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn utc_offset_in_range_and_matches_date() {
        let offset = utc_offset_seconds();
        assert!(offset.abs() <= 14 * 3600 && offset % 900 == 0, "{offset}");
        // Compare with `date +%z` (`+0700` / `-0330`) on Unix.
        if cfg!(unix) {
            let out = std::process::Command::new("date").arg("+%z").output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            let (sign, h, m) = (if text.starts_with('-') { -1 } else { 1 }, &text[1..3], &text[3..5]);
            assert_eq!(offset, sign * (h.parse::<i64>().unwrap() * 3600 + m.parse::<i64>().unwrap() * 60));
        }
    }

    #[test]
    fn venv_python_needs_pyvenv_cfg() {
        let dir = std::env::temp_dir().join(format!("platform-venv-{}", std::process::id()));
        let python = if cfg!(windows) { dir.join("Scripts").join("python.exe") } else { dir.join("bin").join("python") };
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(&python, "").unwrap();
        assert_eq!(venv_python(&dir), None, "no pyvenv.cfg means not a venv");
        std::fs::write(dir.join("pyvenv.cfg"), "home = x").unwrap();
        assert_eq!(venv_python(&dir), Some(python));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_atomic_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!("platform-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, "old").unwrap();
        write_atomic(&file, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "the temporary file must be gone");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn downloaded_executable_has_owner_execute_permission() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("platform-executable-{}", std::process::id()));
        let file = create_executable(&path).unwrap();
        assert_ne!(file.metadata().unwrap().permissions().mode() & 0o100, 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn extracts_tar_gz() {
        let dir = std::env::temp_dir().join(format!("platform-extract-{}", std::process::id()));
        let (src, dest) = (dir.join("src"), dir.join("dest"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(src.join("a.txt"), "content").unwrap();
        let archive = dir.join("a.tar.gz");
        let status = background_command(&system_tool("tar")).arg("-czf").arg(&archive).arg("-C").arg(&src).arg("a.txt").status().unwrap();
        assert!(status.success());
        extract(&archive, &dest).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("a.txt")).unwrap(), "content");
        assert!(extract(&dir.join("missing.zip"), &dest).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_wsl_distro_list() {
        let utf16: Vec<u8> = "Ubuntu\r\n\r\ndocker-desktop\r\nDebian\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(wsl_distros(&utf16), ["Ubuntu", "Debian"]);
    }

    #[test]
    fn old_config_dir_is_moved_once() {
        let root = std::env::temp_dir().join(format!("platform-migrate-{}", std::process::id()));
        let (old, new) = (root.join(OLD_APP_DIR_NAME), root.join(APP_DIR_NAME));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("settings.json"), "{}").unwrap();
        assert_eq!(migrate_dir(&old, new.clone()), new);
        assert!(new.join("settings.json").is_file() && !old.exists(), "old contents moved");
        std::fs::create_dir_all(&old).unwrap();
        assert_eq!(migrate_dir(&old, new.clone()), new, "an existing new folder isn't overwritten");
        assert!(old.exists());
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(migrate_dir(&old, new.clone()), new, "without an old folder: the new folder");
    }

    #[cfg(windows)]
    #[test]
    fn windows_name_from_ver() {
        assert_eq!(windows_name("\r\nMicrosoft Windows [Version 10.0.26300.1]\r\n"), "Windows 11 (10.0.26300.1)");
        assert_eq!(windows_name("Microsoft Windows [Versi 10.0.19045]"), "Windows 10 (10.0.19045)");
        assert_eq!(windows_name(""), "Windows");
        assert!(os_description().starts_with("Windows 1"));
    }

    #[test]
    fn install_script_runs_in_the_shell_of_each_os() {
        assert_eq!(script_line("https://x.dev/install", true), r#"powershell.exe -ExecutionPolicy ByPass -c "irm https://x.dev/install.ps1 | iex""#);
        assert_eq!(script_line("https://x.dev/install", false), "curl -fsSL https://x.dev/install.sh | bash");
        assert_eq!(quoted_line(r"C:\Users\O'Neil B\codex.cmd", "update", true), r#"powershell.exe -c "& 'C:\Users\O''Neil B\codex.cmd' update""#);
        assert_eq!(quoted_line("/Users/o'neil/.local/bin/claude", "update", false), r"'/Users/o'\''neil/.local/bin/claude' update");
    }

    #[test]
    fn dirs_are_resolved() {
        assert!(config_base().is_some());
        assert!(!default_shell().is_empty());
        assert_eq!(background_command("nonexistent-program").get_program(), "nonexistent-program");
        let exe = std::env::current_exe().unwrap();
        assert_eq!(find_program(&exe.to_string_lossy()), Some(exe.clone()), "full path");
        assert_eq!(find_program("nonexistent-program"), None);
        assert!(install_dirs().iter().any(|d| d.ends_with(".local/bin")), "Claude Code is not put on PATH by its installer");
        assert!(!shell_profiles().is_empty(), "at least the default shell is detected");
        let t = title_bar_style();
        assert!(t.custom || !t.draws_window_controls, "window buttons are only drawn in a custom titlebar");
    }
}
