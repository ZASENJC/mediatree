#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    sdk::run_module(|platform| async move { playback::Playback::new(platform) })
}
