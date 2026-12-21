//! Standalone ThorVG worker, for real-process tests (`tests/worker.rs`).

fn main() {
    std::process::exit(lottie::worker_main());
}
