//! README“怎样写一个模块”的完整示例，测试在 `tests/labels.rs`。

pub mod labels;

pub fn main() -> std::process::ExitCode {
    sdk::run_module(|platform| async move { labels::Labels::new(platform) })
}
