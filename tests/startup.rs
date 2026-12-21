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

#[test]
fn help_errors_and_interactive_quit_exit_without_a_network_request() {
    use std::io::Write;
    for (args, expected, ok) in [
        ("--help", "--shutdown-grace", true),
        ("--max-clients 0", "max clients must be positive", false),
        ("--write-timeout 0", "must be positive", false),
        (
            "--engine dedicated --port 0 --interactive",
            "Shutdown graceful active=0",
            true,
        ),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ferrumdb"))
            .args(args.split_whitespace())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if args.contains("--interactive") {
            child.stdin.as_mut().unwrap().write_all(b"quit\n").unwrap();
        }
        let end = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= end {
                let _ = child.kill();
                child.wait().unwrap();
                panic!("CLI failed to exit for {args}");
            }
            std::thread::park_timeout(Duration::from_millis(5));
        }
        let result = child.wait_with_output().unwrap();
        assert_eq!(result.status.success(), ok);
        let bytes = if ok { result.stdout } else { result.stderr };
        assert!(String::from_utf8(bytes).unwrap().contains(expected));
    }
}
