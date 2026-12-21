//! Plays a real file with the OS player: `VIDEO=path/to/file.mp4 cargo test -p platform --features video --test video`.
//! Without `VIDEO` it does nothing. Has its own `main` because AVPlayer (macOS) needs the main thread's run loop,
//! which the editor runs but the standard test harness doesn't.

use std::time::Duration;

use platform::video::Player;

fn main() {
    let Some(path) = std::env::var_os("VIDEO") else {
        return println!("skipped: set VIDEO=path to a video or audio file");
    };
    let test = std::thread::spawn(move || plays_a_real_file(path.as_ref()));
    while !test.is_finished() {
        run_main_loop(Duration::from_millis(50));
    }
    if test.join().is_err() {
        std::process::exit(1);
    }
    println!("ok");
}

fn plays_a_real_file(path: &std::path::Path) {
    let player = Player::open(path);
    player.set_muted(true);
    player.play();
    let mut frames = 0;
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(10));
        if let Some(frame) = player.take_frame() {
            assert_eq!(frame.bgra.len(), (frame.width * frame.height * 4) as usize);
            if frames == 0 {
                println!("first frame: {}x{}", frame.width, frame.height);
            }
            frames += 1;
        }
    }
    let status = player.status();
    println!("{status:?} frames: {frames}");
    assert_eq!(status.error, None);
    assert!(status.duration.is_some());
    assert!(status.position > Duration::ZERO);
    assert!(status.video.is_none() || frames > 0);

    // Finished playing = no longer `playing`.
    let wait_for = |what: &str, ok: &dyn Fn(&platform::video::Status) -> bool| {
        let found = (0..300).map(|_| { std::thread::sleep(Duration::from_millis(10)); player.status() }).find(|s| ok(s));
        found.unwrap_or_else(|| panic!("{what} within 3 seconds: {:?}", player.status()))
    };
    let duration = status.duration.unwrap();
    player.seek(duration.saturating_sub(Duration::from_millis(300)));
    player.play();
    let ended = wait_for("file ends", &|s| s.ended);
    assert!(!ended.playing, "a finished file is not considered playing: {ended:?}");

    // Play after the end starts over; pause holds the position.
    player.play();
    wait_for("starts over", &|s| s.playing && !s.ended && s.position < duration / 2);
    player.pause();
    wait_for("pauses", &|s| !s.playing);
    player.seek(Duration::from_millis(500));
    wait_for("seeks while paused", &|s| !s.playing && s.position == Duration::from_millis(500));
    if status.video.is_some() {
        player.take_frame();
        player.seek(Duration::from_millis(1000));
        assert!((0..200).any(|_| { std::thread::sleep(Duration::from_millis(10)); player.take_frame().is_some() }), "seeking while paused shows the new frame");
    }
}

#[cfg(target_os = "macos")]
fn run_main_loop(time: Duration) {
    use std::ffi::c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8) -> i32;
    }
    // SAFETY: called on the main thread with a constant mode. Without sources the loop returns immediately.
    unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, time.as_secs_f64(), 0) };
    std::thread::sleep(Duration::from_millis(1));
}

#[cfg(not(target_os = "macos"))]
fn run_main_loop(time: Duration) {
    std::thread::sleep(time);
}
