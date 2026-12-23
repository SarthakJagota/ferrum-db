use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fs::create_dir_all("target").unwrap();
        loop {
            let dir = PathBuf::from(format!(
                "target/publication-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{error}"),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct IsolatedChild(Child);

impl Drop for IsolatedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub(super) fn crash_publication(test: &str, destination: &Path, after_rename: bool) {
    let marker = destination.with_extension("barrier");
    let mut child = IsolatedChild(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env("FERRUMDB_TEST_PUBLICATION_PATH", destination)
            .env(
                "FERRUMDB_TEST_PUBLICATION_PHASE",
                if after_rename { "after" } else { "before" },
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let until = Instant::now() + Duration::from_secs(10);
    while !marker.exists() {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "child exited before publication barrier"
        );
        assert!(
            Instant::now() < until,
            "child did not reach publication barrier"
        );
        thread::sleep(Duration::from_millis(5));
    }
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
    fs::remove_file(marker).unwrap();
}

pub(super) fn publication_boundary(from: &Path, to: &Path) -> io::Result<()> {
    if std::env::var("FERRUMDB_TEST_PUBLICATION_PHASE").unwrap() == "after" {
        fs::rename(from, to)?;
    }
    fs::write(to.with_extension("barrier"), b"ready")?;
    loop {
        thread::park();
    }
}
