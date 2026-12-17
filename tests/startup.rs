use std::process::Command;

#[test]
fn prints_the_version_banner() {
    let output = Command::new(env!("CARGO_BIN_EXE_ferrumdb"))
        .output()
        .expect("FerrumDB should start");
    let expected = format!("FerrumDB v{}\n", env!("CARGO_PKG_VERSION"));

    assert!(output.status.success());
    assert_eq!(output.stdout.as_slice(), expected.as_bytes());
    assert!(output.stderr.is_empty());
}
