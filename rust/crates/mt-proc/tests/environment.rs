use mt_proc::{run, Spec};

/// 改动进程环境，所以单独一个测试程序。
#[test]
fn internal_credentials_are_not_inherited() {
    std::env::set_var("MT_INTERNAL_TOKEN", "token");
    std::env::set_var("MT_INTERNAL_ROOT", "root");
    std::env::set_var("MT_PLAIN", "plain");
    let script = "echo \"[$MT_INTERNAL_TOKEN$MT_INTERNAL_ROOT] $MT_PLAIN $EXTRA\"";
    let output = run(Spec::new("sh", ["-c", script]).with_env("EXTRA", "extra")).unwrap();
    assert_eq!(output.stdout_text(), "[] plain extra\n");
}
