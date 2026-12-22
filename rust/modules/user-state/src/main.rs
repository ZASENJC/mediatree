#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    sdk::run_module(|platform| async move { user_state::UserState::new(platform) })
}
