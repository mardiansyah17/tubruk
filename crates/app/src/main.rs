// Release build without a console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::App;
use settings::Keybinding;

/// `crash.log` larger than this is emptied before the next report is written.
const CRASH_LOG_MAX: u64 = 1024 * 1024;

/// Unix seconds → `YYYY-MM-DD HH:MM:SS UTC` (civil_from_days algorithm, Gregorian calendar).
fn utc_datetime(secs: u64) -> String {
    let (days, rem) = ((secs / 86400) as i64, secs % 86400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC", rem / 3600, rem / 60 % 60, rem % 60)
}

fn crash_report(secs: u64, panic: &str, backtrace: &str) -> String {
    format!("=== {} · tubruk {}
{panic}
{backtrace}
", utc_datetime(secs), env!("CARGO_PKG_VERSION"))
}

/// Panics are also written to `log` (appended): release builds have no console, so
/// without this a crash leaves no trace.
fn log_panics(log: PathBuf) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let report = crash_report(secs, &info.to_string(), &backtrace);
        let fresh = std::fs::metadata(&log).is_ok_and(|m| m.len() > CRASH_LOG_MAX);
        let file = std::fs::OpenOptions::new().create(true).append(!fresh).write(true).truncate(fresh).open(&log);
        if let Ok(mut file) = file {
            let _ = file.write_all(report.as_bytes());
        }
        let payload = info.payload();
        let message = payload.downcast_ref::<&str>().copied().or_else(|| payload.downcast_ref::<String>().map(String::as_str));
        ui::crash_reports::record(&ui::crash_reports::Crash {
            kind: "panic",
            fatal: std::thread::current().name() == Some("main"),
            message: message.unwrap_or("panic without a message"),
            location: info.location().map(|l| l.to_string()),
            backtrace: &backtrace,
            secs,
        });
    }));
}

fn main() {
    // Run by git/ssh as askpass: forward the prompt to the editor that is running git.
    if let Some(code) = ui::askpass_main() {
        std::process::exit(code);
    }
    // Started by a crashing editor to send its report; before the crash hooks, so it never reports itself.
    if let Some(code) = ui::crash_reports::sender_main() {
        std::process::exit(code);
    }
    if let Some(dir) = platform::config_dir() {
        log_panics(dir.join("crash.log"));
        // Native crashes (C/C++, stack overflow) don't go through the panic hook: minidump + its own report.
        platform::crash::install(&dir, |secs, message| crash_report(secs, message, ""), |secs, message| {
            ui::crash_reports::record(&ui::crash_reports::Crash { kind: "native", fatal: true, message, location: None, backtrace: "", secs });
        });
    }
    // ThorVG worker (its crashes are recorded as above, the editor stays alive).
    if std::env::args().nth(1).as_deref() == Some("--lottie-worker") {
        platform::crash::quiet();
        std::process::exit(ui::lottie_worker_main());
    }
    ui::crash_reports::start();
    if let Ok(exe) = std::env::current_exe() {
        ui::set_lottie_worker(exe, &["--lottie-worker"]);
    }
    // macOS: opened from Finder/Dock → PATH from the login shell, so git/node/claude are found.
    platform::import_login_shell_path();
    // `tubruk [path...]`: files open as tabs, folders as the project. Arguments starting
    // with `-` (e.g. the `--` left over from `cargo run -- --`) aren't paths; there are no command line options yet.
    let paths: Vec<PathBuf> =
        std::env::args_os().skip(1).filter(|a| !a.to_string_lossy().starts_with('-')).map(PathBuf::from).collect();
    // Dynamic grammars: `grammars/` next to the exe or in `Contents/Resources` of the macOS bundle (shipped with
    // releases, and the output of `cargo grammars` during development), then `grammars/` in the config folder for
    // user-installed ones.
    let exe_dir = platform::resources_dir().map(|d| d.join("grammars"));
    let user_dir = platform::config_dir().map(|d| d.join("grammars"));
    syntax::set_grammar_dirs(exe_dir.into_iter().chain(user_dir).collect());

    // Without arguments: continue the last opened folder (unless it was closed via Close Folder).
    let paths = if paths.is_empty() { ui::folder_to_restore().into_iter().collect() } else { paths };

    // The platform is wrapped for `window.zoomLevel` (zooming the whole window, `platform::zoom`).
    let platform = platform::zoom::wrap(gpui_platform::current_platform(false));
    let app = gpui::Application::with_platform(platform).with_assets(ui::Assets);
    let requests = ui::SystemRequests::listen(&app);
    app.run(move |cx: &mut App| {
        let mut problems = Vec::new();
        let config = platform::config_dir().unwrap_or_default();

        // Bundled fonts first: the text system caches a family the first time it is used.
        if let Err(e) = cx.text_system().add_fonts(ui::bundled_fonts()) {
            problems.push(format!("Failed to load the bundled fonts: {e:#}"));
        }

        // Native macOS menu (Cmd+Q/H/M) first, so the default and user keymaps can override it.
        ui::install_app_menu(cx);
        ui::install_prompts(cx);
        // User keybindings are bound after the defaults so they win.
        let mut keys = ui::default_keybindings();
        match settings::load::<Vec<Keybinding>>(&config.join("keybindings.json")) {
            Ok(user) => keys.extend(user),
            Err(e) => problems.push(format!("{e:#}")),
        }
        let (bindings, unknown) = ui::gpui_keybindings(&keys, cx);
        cx.bind_keys(bindings);
        if !unknown.is_empty() {
            problems.push(format!("Unknown keybinding command: {}", unknown.join(", ")));
        }

        // Settings, extensions, and the theme are read by `open_window`; the app exits when the last window
        // is closed, except on macOS, where it stays in the Dock (GPUI's default behavior).
        ui::start_askpass(cx);
        // macOS: files or folders that launched the app from Finder replace the last folder.
        let (paths, requests) = requests.launch_paths(paths);
        ui::open_window(paths, problems, cx).expect("failed to open window");
        requests.serve(cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the OS text system: `cargo test -p app -- --ignored bundled_fonts`.
    #[test]
    #[ignore]
    fn bundled_fonts_resolve_in_the_os_text_system() {
        // Not headless: that has a no-op text system. No window is opened.
        let text = gpui_platform::current_platform(false).text_system();
        text.add_fonts(ui::bundled_fonts()).unwrap();
        let names = text.all_font_names();
        for family in ui::bundled_families() {
            assert!(names.iter().any(|n| n == family), "{family} is listed");
            let regular = gpui::font(family);
            let ids = [regular.clone(), regular.clone().bold(), regular.italic()].map(|f| text.font_id(&f).unwrap());
            assert!(ids[0] != ids[1] && ids[0] != ids[2], "{family} has its own bold and italic");
        }
    }

    #[test]
    fn formats_crash_reports_with_utc_dates() {
        assert_eq!(utc_datetime(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc_datetime(951_782_400 + 3661), "2000-02-29 01:01:01 UTC", "leap year divisible by 400");
        assert_eq!(utc_datetime(1_796_564_832), "2026-12-06 13:47:12 UTC");
        let report = crash_report(0, "panicked at a.rs:1:1:
boom", "0: main");
        assert!(report.starts_with("=== 1970-01-01 00:00:00 UTC · tubruk "));
        assert!(report.ends_with("boom
0: main
"));
    }
}
