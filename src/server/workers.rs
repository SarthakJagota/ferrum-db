use super::{Database, Phase, ServerConfig, ShutdownHandle, ShutdownOutcome, handle_connection};
use crate::lifecycle::{Admission, Close};
use std::io::{self, ErrorKind, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

struct Entry {
    thread: JoinHandle<()>,
    // The worker owns the only persistent strong socket reference. A completed
    // worker closes its socket immediately, even before the next reap.
    socket: Weak<TcpStream>,
}

#[derive(Default)]
pub(super) struct Workers {
    entries: Vec<Entry>,
    joined: u64,
    panics: u64,
}

impl Workers {
    pub(super) fn start(
        &mut self,
        mut socket: TcpStream,
        db: &Database,
        handle: &ShutdownHandle,
        config: ServerConfig,
    ) -> io::Result<()> {
        let port = socket.local_addr().ok().map(|a| a.port());
        let mut permit = match handle.admit(port) {
            Admission::Draining => return Ok(()),
            Admission::Full => {
                // One best-effort nonblocking write. Never wait on a rejected peer.
                if socket.set_nonblocking(true).is_ok() {
                    let _ = socket.write(b"-ERR max number of clients reached\r\n");
                }
                return Ok(());
            }
            Admission::Granted(permit) => permit,
        };
        // An exiting thread can release its permit just before is_finished().
        // Keep even the handle registry bounded in that narrow window.
        while self.entries.len() >= config.max_clients {
            self.reap();
            if self.entries.len() >= config.max_clients {
                thread::sleep(Duration::from_millis(1));
            }
        }
        let worker = db.worker().inspect_err(|_| permit.reason = Close::Other)?;
        let handle = handle.clone();
        let socket = Arc::new(socket);
        let weak = Arc::downgrade(&socket);
        let spawn = thread::Builder::new()
            .name("ferrumdb-client".into())
            .spawn(move || {
                let mut permit = permit;
                permit.reason = Close::Other;
                match handle_connection(&socket, worker, &handle, &config) {
                    Ok(reason) => permit.reason = reason,
                    Err(e) if e.kind() == ErrorKind::TimedOut => {
                        permit.reason = Close::WriteTimeout
                    }
                    Err(e) if !handle.draining() => eprintln!("Client error: {e}"),
                    Err(_) => {}
                }
                // Publish the released permit before the peer observes our EOF.
                drop(permit);
                drop(socket);
            });
        match spawn {
            Ok(thread) => self.entries.push(Entry {
                thread,
                socket: weak,
            }),
            Err(e) => eprintln!("Cannot start client worker: {e}"),
        }
        Ok(())
    }

    pub(super) fn reap(&mut self) {
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].thread.is_finished() {
                let entry = self.entries.swap_remove(i);
                if entry.thread.join().is_err() {
                    self.panics = self.panics.saturating_add(1);
                    eprintln!("Client worker panicked");
                }
                self.joined = self.joined.saturating_add(1);
            } else {
                i += 1;
            }
        }
    }

    fn interrupt(&self, how: Shutdown) -> usize {
        let mut count = 0;
        for entry in &self.entries {
            if let Some(socket) = entry.socket.upgrade() {
                let _ = socket.shutdown(how);
                count += 1;
            }
        }
        count
    }

    pub(super) fn finish(mut self, handle: &ShutdownHandle, grace: Duration) -> ShutdownOutcome {
        let mut forced_sockets = 0;
        let mut grace_expired = false;
        if let Phase::Draining(started) = handle.phase() {
            self.interrupt(Shutdown::Read);
            loop {
                self.reap();
                if self.entries.is_empty() {
                    break;
                }
                let left = grace.saturating_sub(started.elapsed());
                if left.is_zero() {
                    grace_expired = true;
                    forced_sockets = self.interrupt(Shutdown::Both);
                    break;
                }
                thread::sleep(left.min(Duration::from_millis(2)));
            }
        }
        // No locks held. Accepted work can still finish after socket shutdown.
        // The owner remains alive until every sender has been dropped.
        for entry in self.entries {
            if entry.thread.join().is_err() {
                self.panics = self.panics.saturating_add(1);
                eprintln!("Client worker panicked");
            }
            self.joined = self.joined.saturating_add(1);
        }
        handle.shutdown();
        ShutdownOutcome {
            clients: handle.clients(),
            forced_sockets,
            grace_expired,
            workers_joined: self.joined,
            worker_panics: self.panics,
        }
    }
}
