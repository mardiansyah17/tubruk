//! ThorVG worker as a real process: rendering through a pipe, a dead worker = an error (not a panic), then
//! a new worker is started for the next render.

use std::path::PathBuf;

/// A 10x10 red square on a 20x20 canvas (same as `SQUARE` in the unit test).
const SQUARE: &str = r#"{"v":"5.7.0","fr":10,"ip":0,"op":10,"w":20,"h":20,"layers":[{"ty":4,"ind":1,"ip":0,"op":10,"st":0,
    "ks":{"p":{"a":1,"k":[{"t":0,"s":[5,10],"o":{"x":0,"y":0},"i":{"x":1,"y":1}},{"t":10,"s":[15,10]}]}},
    "shapes":[{"ty":"gr","it":[{"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[10,10]},"r":{"a":0,"k":0}},
    {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}},{"ty":"tr","p":{"a":0,"k":[0,0]}}]}]}]}"#;

fn red_at_frame_zero(pixels: &[u8]) -> bool {
    pixels[(10 * 20 + 3) * 4..][..4] == [0, 0, 255, 255]
}

#[test]
fn worker_process_renders_and_recovers_from_a_crash() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_lottie-worker"));

    // A worker that dies in the middle of a render.
    lottie::set_worker(exe.clone(), &["--exit-on-render"]);
    let anim = lottie::Animation::from_json(SQUARE.as_bytes()).unwrap();
    let error = anim.render(0., 20, 20).unwrap_err();
    assert!(error.contains("stopped unexpectedly"), "{error}");

    // A new worker is started and loads its animation again.
    lottie::set_worker(exe, &[]);
    assert!(red_at_frame_zero(&anim.render(0., 20, 20).unwrap()));

    // Many frames at once from several threads (several workers), then the animation is dropped.
    let anim = std::sync::Arc::new(anim);
    std::thread::scope(|s| {
        for _ in 0..6 {
            let anim = anim.clone();
            s.spawn(move || {
                for _ in 0..5 {
                    assert!(red_at_frame_zero(&anim.render(0., 20, 20).unwrap()));
                }
            });
        }
    });
    drop(anim);
    let other = lottie::Animation::from_json(SQUARE.as_bytes()).unwrap();
    assert!(red_at_frame_zero(&other.render(0., 20, 20).unwrap()));
}
