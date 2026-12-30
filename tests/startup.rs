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

#[test]
fn health_check_and_bind_address() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    let health = |address: &str| {
        Command::new(env!("CARGO_BIN_EXE_ferrumdb"))
            .args(["--health-check", address])
            .output()
            .unwrap()
    };

    for bind in ["127.0.0.1", "127.0.0.2"] {
        // Other loopback addresses need an interface alias on macOS.
        if cfg!(target_os = "macos") && bind != "127.0.0.1" {
            continue;
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_ferrumdb"))
            .args(["--bind", bind, "--port", "0", "--interactive"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        lines.next().unwrap().unwrap();
        let banner = lines.next().unwrap().unwrap();
        let address = banner.strip_prefix("Listening on ").unwrap();
        assert!(address.starts_with(&format!("{bind}:")), "{address}");
        let output = health(address);
        assert!(output.status.success());
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
        child.stdin.take().unwrap().write_all(b"quit\n").unwrap();
        assert!(
            lines
                .next()
                .unwrap()
                .unwrap()
                .starts_with("Shutdown graceful")
        );
        assert!(child.wait().unwrap().success());
        let mut stderr = String::new();
        child.stderr.unwrap().read_to_string(&mut stderr).unwrap();
        // The lock-metrics feature prints a report here, so look for the warning only.
        assert!(!stderr.contains("WARNING"), "{stderr}");
        // Nothing listens there any more.
        assert_eq!(health(address).status.code(), Some(1));
    }

    // A peer that answers something else, or never answers, is unhealthy.
    let peer = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = peer.local_addr().unwrap().to_string();
    let server = std::thread::spawn(move || {
        let (mut wrong, _) = peer.accept().unwrap();
        wrong.write_all(b"-ERR no\r\n").unwrap();
        let _ = wrong.read(&mut [0; 64]);
        let (silent, _) = peer.accept().unwrap();
        silent
    });
    assert_eq!(health(&address).status.code(), Some(1));
    let began = Instant::now();
    assert_eq!(health(&address).status.code(), Some(1));
    assert!(began.elapsed() < Duration::from_secs(10));
    drop(server.join().unwrap());
}
