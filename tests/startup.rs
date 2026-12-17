use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn version_prints_the_banner_and_exits() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrumdb"))
        .arg("--version")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("FerrumDB should start");

    // Bound the wait even if a regression starts the long-running server.
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("--version did not exit within five seconds");
        }
        std::thread::park_timeout(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let expected = format!("FerrumDB v{}\n", env!("CARGO_PKG_VERSION"));

    assert!(output.status.success());
    assert_eq!(output.stdout.as_slice(), expected.as_bytes());
    assert!(output.stderr.is_empty());
}
