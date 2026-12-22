//! README 里的代码必须与能编译、有测试的示例逐字相同。

#[test]
fn code_blocks_come_from_the_example() {
    let sources = [
        include_str!("../examples/labels/main.rs"),
        include_str!("../examples/labels/labels.rs"),
        include_str!("../examples/labels/module.json"),
        include_str!("labels.rs"),
    ];
    let blocks: Vec<&str> = include_str!("../README.md")
        .split("```")
        .skip(1)
        .step_by(2)
        .collect();
    assert_eq!(blocks.len(), 7);
    for block in blocks {
        let (_language, code) = block.split_once('\n').expect("a fenced block");
        assert!(
            sources.iter().any(|source| source.contains(code)),
            "not in the example:\n{code}"
        );
    }
}
