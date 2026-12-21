use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use crate::command;
use crate::protocol::{Frame, IncrementalDecoder, encode};
use crate::runtime::Runtime;
use crate::storage::Store;

mod dedicated;
#[cfg(feature = "lock-metrics")]
mod metrics;

struct ServerState {
    store: Store,
    runtime: Runtime,
}

impl ServerState {
    fn new() -> Self {
        Self {
            store: Store::new(),
            runtime: Runtime::new(),
        }
    }

    fn execute(&mut self, request: Frame) -> Frame {
        // INFO sees all previous completions. A subsequent socket error cannot
        // roll back this command or change how it was counted.
        let response = command::execute_with_runtime(request, &mut self.store, Some(&self.runtime));
        self.runtime.completed(matches!(response, Frame::Error(_)));
        response
    }
}

type SharedState = Arc<Mutex<ServerState>>;

fn lock_state(shared: &Mutex<ServerState>) -> io::Result<MutexGuard<'_, ServerState>> {
    // A panic may have interrupted a mutation. Never recover the inner state.
    shared
        .lock()
        .map_err(|_| io::Error::other("shared server state poisoned; restart required"))
}

/// Bind the listener and preserve the OS error kind for callers.
pub fn bind(address: &str) -> io::Result<TcpListener> {
    TcpListener::bind(address)
        .map_err(|error| io::Error::new(error.kind(), format!("failed to bind {address}: {error}")))
}

/// Give each accepted stream a worker. Finite inputs wait for live workers
/// after the last accept, so callers can observe a fully drained server.
pub fn serve(incoming: impl Iterator<Item = io::Result<TcpStream>>) -> io::Result<()> {
    serve_with_engine(incoming, Engine::Mutex)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    #[default]
    Mutex,
    Dedicated {
        queue_capacity: usize,
    },
}

pub const DEFAULT_CAPACITY: usize = 1024;
pub const MAX_CAPACITY: usize = 65536;

pub fn serve_with_engine(
    incoming: impl Iterator<Item = io::Result<TcpStream>>,
    engine: Engine,
) -> io::Result<()> {
    match engine {
        Engine::Mutex => {
            let shared = Arc::new(Mutex::new(ServerState::new()));
            serve_workers(incoming, |port| {
                lock_state(&shared)?.runtime.accepted(port);
                Ok(Worker::Mutex(Arc::clone(&shared)))
            })?;
            // A panic on the final connection can poison state after the last accept.
            drop(lock_state(&shared)?);
            Ok(())
        }
        Engine::Dedicated { queue_capacity } => {
            if !(1..=MAX_CAPACITY).contains(&queue_capacity) {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "invalid queue capacity",
                ));
            }
            let owner = dedicated::Owner::start(queue_capacity)?;
            let result = serve_workers(incoming, |port| owner.accept(port).map(Worker::Dedicated));
            owner.shutdown()?;
            result
        }
    }
}

enum Worker {
    Mutex(SharedState),
    Dedicated(dedicated::Session),
}

impl Worker {
    fn protocol_error(&self) -> io::Result<()> {
        match self {
            Self::Mutex(shared) => {
                lock_state(shared)?.runtime.protocol_error();
                Ok(())
            }
            Self::Dedicated(session) => session.protocol_error(),
        }
    }

    fn execute(
        &mut self,
        request: Frame,
        #[cfg(feature = "lock-metrics")] timings: &mut metrics::WorkerTimings,
    ) -> io::Result<Frame> {
        match self {
            Self::Mutex(shared) => {
                #[cfg(feature = "lock-metrics")]
                let command = metrics::command(&request);
                #[cfg(feature = "lock-metrics")]
                let requested = std::time::Instant::now();
                #[cfg(feature = "lock-metrics")]
                let (acquired, releasing);
                let response = {
                    let mut state = lock_state(shared)?;
                    #[cfg(feature = "lock-metrics")]
                    {
                        acquired = std::time::Instant::now();
                    }
                    let response = state.execute(request);
                    #[cfg(feature = "lock-metrics")]
                    {
                        releasing = std::time::Instant::now();
                    }
                    response
                };
                #[cfg(feature = "lock-metrics")]
                timings.locks.record(
                    command,
                    requested,
                    acquired - requested,
                    releasing - acquired,
                );
                Ok(response)
            }
            Self::Dedicated(session) => session.execute(
                request,
                #[cfg(feature = "lock-metrics")]
                &mut timings.queue,
            ),
        }
    }
}

fn serve_workers(
    incoming: impl Iterator<Item = io::Result<TcpStream>>,
    accept: impl Fn(Option<u16>) -> io::Result<Worker>,
) -> io::Result<()> {
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
    for connection in incoming {
        let stream = match connection {
            Ok(stream) => stream,
            Err(error) => match error.kind() {
                // A peer can disappear while its connection is still queued.
                ErrorKind::Interrupted
                | ErrorKind::ConnectionAborted
                | ErrorKind::ConnectionReset => continue,
                _ => return Err(error),
            },
        };

        let port = stream.local_addr().ok().map(|address| address.port());
        let worker = accept(port)?;

        // Drop completed handles as new clients arrive. Never wait for a
        // live worker in the accept loop.
        workers.retain(|worker| !worker.is_finished());
        match thread::Builder::new()
            .name("ferrumdb-client".into())
            .spawn(move || {
                if let Err(error) = handle_connection(stream, worker) {
                    eprintln!("Client error: {error}");
                }
            }) {
            Ok(worker) => workers.push(worker),
            // Dropping the unstarted closure closes only this client's socket.
            Err(error) => eprintln!("Cannot start client worker: {error}"),
        }
    }

    for worker in workers {
        if worker.join().is_err() {
            eprintln!("Client worker panicked");
        }
    }
    Ok(())
}

fn handle_connection(mut stream: TcpStream, mut worker: Worker) -> io::Result<()> {
    #[cfg(feature = "bench-nodelay")]
    stream.set_nodelay(true)?;
    #[cfg(feature = "lock-metrics")]
    let mut timings = metrics::WorkerTimings::new(stream.peer_addr()?.port());
    let mut decoder = IncrementalDecoder::new();
    let mut input = [0; 4096];
    let mut output = Vec::new();

    loop {
        let count = match stream.read(&mut input) {
            Ok(0) => {
                if decoder.finish().is_err() {
                    worker.protocol_error()?;
                    // A peer that half-closed its write side can still read errors.
                    reply(
                        &mut stream,
                        &mut output,
                        Frame::Error("ERR truncated request".into()),
                    )?;
                }
                return Ok(());
            }
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };

        // A read may end inside a frame or contain several pipelined requests.
        let mut remaining = &input[..count];
        while !remaining.is_empty() {
            let (used, request) = match decoder.feed(remaining) {
                Ok(result) => result,
                // There is no reliable next frame boundary after a framing error.
                Err(_) => {
                    worker.protocol_error()?;
                    return reply(
                        &mut stream,
                        &mut output,
                        Frame::Error("ERR protocol error".into()),
                    );
                }
            };
            if used == 0 || used > remaining.len() {
                return Err(io::Error::other("invalid decoder progress"));
            }
            remaining = &remaining[used..];
            if let Some(request) = request {
                let response = worker.execute(
                    request,
                    #[cfg(feature = "lock-metrics")]
                    &mut timings,
                )?;
                reply(&mut stream, &mut output, response)?;
            }
        }
    }
}

fn reply(stream: &mut TcpStream, output: &mut Vec<u8>, response: Frame) -> io::Result<()> {
    output.clear();
    encode(&response, output)?;
    drop(response);
    stream.write_all(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poisoned_state_refuses_further_access() {
        let shared = Arc::new(Mutex::new(ServerState::new()));
        let worker = Arc::clone(&shared);
        let result = thread::spawn(move || {
            let _guard = lock_state(&worker).unwrap();
            panic!("simulated panic during command execution");
        })
        .join();
        assert!(result.is_err());
        assert!(shared.is_poisoned());
        let Err(error) = lock_state(&shared) else {
            panic!("poisoned state was reused")
        };
        assert_eq!(error.kind(), ErrorKind::Other);
        assert!(error.to_string().contains("restart required"));
        assert!(shared.is_poisoned());
    }
}
