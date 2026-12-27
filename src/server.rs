use crate::lifecycle::Close;
pub use crate::lifecycle::{ClientStats, Phase, ShutdownHandle};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};
use workers::Workers;

use crate::command;
use crate::persistence::{Aof, AofConfig, FsyncPolicy, PersistenceConfig, codec, snapshot};
use crate::protocol::{Frame, IncrementalDecoder, encode};
use crate::runtime::Runtime;
use crate::storage::{EvictionPolicy, Store};

mod dedicated;
#[cfg(test)]
mod expiration;
mod maintenance;
#[cfg(feature = "lock-metrics")]
mod metrics;
#[cfg(test)]
mod persistence_tests;
mod workers;

struct ServerState {
    store: Store,
    aof: Option<Aof>,
    snapshot_file: Option<PathBuf>,
    runtime: Runtime,
    // Optional hint used only by the mutex maintenance worker.
    has_deadlines: Option<Arc<AtomicBool>>,
}

impl ServerState {
    fn new(handle: ShutdownHandle) -> Self {
        Self {
            store: Store::new(),
            aof: None,
            snapshot_file: None,
            runtime: Runtime::new(handle),
            has_deadlines: None,
        }
    }

    fn execute(&mut self, request: Frame) -> Frame {
        // INFO sees all previous completions. A subsequent socket error cannot
        // roll back this command or change how it was counted.
        if self.runtime.persistence.failed {
            return aof_error();
        }
        if let Some(response) = self.persistence_command(&request) {
            self.runtime.completed(matches!(response, Frame::Error(_)));
            self.publish_deadlines();
            return response;
        }
        if self.aof.is_some() {
            if !codec::fits_request(&request) {
                self.runtime.completed(true);
                return Frame::Error("ERR command exceeds append-only record limits".into());
            }
            self.store.begin_effects();
        }
        let mut response =
            command::execute_with_runtime(request, &mut self.store, Some(&self.runtime));
        if !self.commit_effects() {
            response = aof_error();
        }
        self.publish_deadlines();
        self.runtime.completed(matches!(response, Frame::Error(_)));
        response
    }

    fn persistence_command(&mut self, request: &Frame) -> Option<Frame> {
        let Frame::Array(parts) = request else {
            return None;
        };
        let Some((Frame::BulkString(name), args)) = parts.split_first() else {
            return None;
        };
        let snapshot = name.eq_ignore_ascii_case(b"SAVE");
        if !snapshot && !name.eq_ignore_ascii_case(b"FERRUMDB.COMPACT") {
            return None;
        }
        let name = if snapshot { "save" } else { "ferrumdb.compact" };
        if !args.is_empty() {
            return Some(Frame::Error(format!(
                "ERR wrong number of arguments for '{name}' command"
            )));
        }
        let result = if snapshot {
            let Some(path) = &self.snapshot_file else {
                return Some(Frame::Error("ERR SAVE requires --snapshot-file".into()));
            };
            let began = Instant::now();
            let result = snapshot::save(path, &self.store);
            self.runtime.snapshots.finish(began, &result);
            result
        } else {
            let Some(aof) = &mut self.aof else {
                return Some(Frame::Error(
                    "ERR FERRUMDB.COMPACT requires append-only persistence".into(),
                ));
            };
            let result = aof.compact(&mut self.store);
            self.runtime.persistence = aof.stats();
            if self.runtime.persistence.failed {
                self.runtime.lifecycle.shutdown();
                return Some(aof_error());
            }
            result
        };
        Some(match result {
            Ok(_) => Frame::SimpleString("OK".into()),
            Err(error) => Frame::Error(format!(
                "ERR {name} failed: {}",
                error.to_string().replace(['\r', '\n'], " ")
            )),
        })
    }

    fn expire_due(&mut self, batch_size: usize) {
        if self.runtime.persistence.failed {
            return;
        }
        if self.aof.is_some() {
            self.store.begin_effects();
        }
        // Store counts clock failures and leaves all entries intact on error.
        let _result = self.store.expire_due(batch_size);
        self.commit_effects();
        self.publish_deadlines();
    }

    fn commit_effects(&mut self) -> bool {
        let Some(aof) = &mut self.aof else {
            return true;
        };
        // This state is still private to the mutex guard or dedicated owner.
        // A journal failure makes it inaccessible to every subsequent command.
        let prior = self.store.take_prior_effects();
        let command = self.store.end_effects();
        let result = prior
            .into_iter()
            .try_for_each(|batch| aof.append(batch))
            .and_then(|()| aof.append(command));
        self.runtime.persistence = aof.stats();
        if result.is_err() {
            self.runtime.lifecycle.shutdown();
            return false;
        }
        true
    }

    fn has_periodic_sync(&self) -> bool {
        self.runtime.persistence.policy == Some(FsyncPolicy::Everysec)
    }

    fn periodic_sync(&mut self) {
        if let Some(aof) = &mut self.aof {
            let result = aof.periodic_sync();
            self.runtime.persistence = aof.stats();
            if result.is_err() {
                self.runtime.lifecycle.shutdown();
            }
        }
    }

    fn finish(&mut self) -> io::Result<()> {
        self.aof.as_mut().map_or(Ok(()), Aof::finish)
    }

    fn publish_deadlines(&self) {
        if let Some(hint) = &self.has_deadlines {
            let pending = self.store.has_deadlines();
            if hint.load(Relaxed) != pending {
                hint.store(pending, Relaxed);
            }
        }
    }
}

fn aof_error() -> Frame {
    Frame::Error("ERR append-only persistence failed, restart required".into())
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
pub const MAX_EXPIRY_BATCH: usize = 65_536;

/// Immutable per-server limits. Durations may be subsecond for embedding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerConfig {
    pub address: SocketAddr,
    pub engine: Engine,
    pub max_clients: usize,
    pub idle_timeout: Duration,
    pub write_timeout: Duration,
    pub shutdown_grace: Duration,
    /// Monotonic interval between maintenance batches. Zero disables them.
    pub expiry_interval: Duration,
    /// Maximum removals per maintenance cycle.
    pub expiry_batch_size: usize,
    /// Maximum logical key and value bytes. Zero means unlimited.
    pub maxmemory: usize,
    /// How to make room for a write that would exceed the limit.
    pub maxmemory_policy: EvictionPolicy,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            address: SocketAddr::from(([127, 0, 0, 1], 6380)),
            engine: Engine::Mutex,
            max_clients: 128,
            idle_timeout: Duration::ZERO,
            write_timeout: Duration::from_secs(30),
            shutdown_grace: Duration::from_secs(5),
            expiry_interval: Duration::from_millis(100),
            expiry_batch_size: 128,
            maxmemory: 0,
            maxmemory_policy: EvictionPolicy::NoEviction,
        }
    }
}

impl ServerConfig {
    pub fn validate(&self) -> io::Result<()> {
        let invalid = |message| io::Error::new(ErrorKind::InvalidInput, message);
        if self.max_clients == 0 {
            return Err(invalid("max clients must be positive"));
        }
        if self.write_timeout.is_zero() || self.shutdown_grace.is_zero() {
            return Err(invalid("write timeout and shutdown grace must be positive"));
        }
        if [self.idle_timeout, self.write_timeout, self.shutdown_grace]
            .into_iter()
            .any(|d| Instant::now().checked_add(d).is_none())
        {
            return Err(invalid("timeout or grace period too large"));
        }
        if Instant::now().checked_add(self.expiry_interval).is_none() {
            return Err(invalid("expiry interval is too large"));
        }
        if !(1..=MAX_EXPIRY_BATCH).contains(&self.expiry_batch_size) {
            return Err(invalid("expiry batch size must be 1..=65536"));
        }
        if let Engine::Dedicated { queue_capacity } = self.engine
            && !(1..=MAX_CAPACITY).contains(&queue_capacity)
        {
            return Err(invalid("invalid queue capacity"));
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct ShutdownOutcome {
    pub clients: ClientStats,
    pub forced_sockets: usize,
    pub grace_expired: bool,
    pub workers_joined: u64,
    pub worker_panics: u64,
}

pub struct Server {
    listener: TcpListener,
    config: ServerConfig,
    state: ServerState,
}

impl Server {
    pub fn bind(config: ServerConfig) -> io::Result<Self> {
        config.validate()?;
        let listener = bind(&config.address.to_string())?;
        listener.set_nonblocking(true)?;
        let mut state = ServerState::new(ShutdownHandle::new(config.max_clients));
        state
            .store
            .set_memory_policy(config.maxmemory, config.maxmemory_policy);
        Ok(Self {
            listener,
            config,
            state,
        })
    }

    /// Bind a server and recover a locked append-only file before serving.
    pub fn bind_with_aof(config: ServerConfig, aof: AofConfig) -> io::Result<Self> {
        Self::bind_with_persistence(
            config,
            PersistenceConfig {
                aof: Some(aof),
                ..PersistenceConfig::default()
            },
        )
    }

    /// Bind and fully recover any configured persistence before serving.
    pub fn bind_with_persistence(
        config: ServerConfig,
        persistence: PersistenceConfig,
    ) -> io::Result<Self> {
        let mut server = Self::bind(config)?;
        server.state.snapshot_file = persistence.snapshot_file;
        match (persistence.restore_snapshot, persistence.aof) {
            (Some(path), aof) => {
                let began = Instant::now();
                let mut store = snapshot::load(&path)?;
                server.state.runtime.snapshot_restore_micros =
                    u64::try_from(began.elapsed().as_micros()).unwrap_or(u64::MAX);
                if let Some(config) = aof {
                    let aof = Aof::seed(&config, &mut store)?;
                    server.state.runtime.persistence = aof.stats();
                    server.state.aof = Some(aof);
                }
                server.state.store = store;
            }
            (None, Some(config)) => {
                let (aof, store) = Aof::open(config)?;
                server.state.runtime.persistence = aof.stats();
                server.state.aof = Some(aof);
                server.state.store = store;
            }
            (None, None) => {}
        }
        server
            .state
            .store
            .set_memory_policy(config.maxmemory, config.maxmemory_policy);
        Ok(server)
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    pub fn shutdown_handle(&self) -> ShutdownHandle {
        self.state.runtime.lifecycle.clone()
    }

    pub fn run(self) -> io::Result<ShutdownOutcome> {
        let listener = self.listener;
        serve_source(
            self.config,
            self.state,
            move || Some(listener.accept().map(|(socket, _)| socket)),
            true,
        )
    }
}

/// Compatibility entry point for callers supplying their own finite streams.
/// End of input waits for clients to finish naturally.
pub fn serve_with_engine(
    mut incoming: impl Iterator<Item = io::Result<TcpStream>>,
    engine: Engine,
) -> io::Result<()> {
    let config = ServerConfig {
        engine,
        ..Default::default()
    };
    config.validate()?;
    serve_source(
        config,
        ServerState::new(ShutdownHandle::new(config.max_clients)),
        move || incoming.next(),
        false,
    )?;
    Ok(())
}

enum Database {
    Mutex {
        state: SharedState,
        maintainer: Option<thread::JoinHandle<io::Result<()>>>,
    },
    Dedicated(dedicated::Owner),
}

impl Database {
    fn start(config: ServerConfig, state: ServerState) -> io::Result<Self> {
        let schedule = maintenance::Schedule::new(config.expiry_interval, config.expiry_batch_size);
        Self::with_schedule(config.engine, state, schedule)
    }

    #[cfg(test)]
    fn with_state(engine: Engine, state: ServerState) -> io::Result<Self> {
        Self::with_schedule(engine, state, None)
    }

    fn with_schedule(
        engine: Engine,
        mut state: ServerState,
        schedule: Option<maintenance::Schedule>,
    ) -> io::Result<Self> {
        Ok(match engine {
            Engine::Mutex => {
                let handle = state.runtime.lifecycle.clone();
                let pending = schedule
                    .as_ref()
                    .map(|_| Arc::new(AtomicBool::new(state.store.has_deadlines())));
                state.has_deadlines = pending.clone();
                let schedules = maintenance::Schedules::new(schedule, state.has_periodic_sync());
                let state = Arc::new(Mutex::new(state));
                let maintainer = schedules
                    .remaining()
                    .map(|_| maintenance::start(state.clone(), handle, pending, schedules))
                    .transpose()?;
                Self::Mutex { state, maintainer }
            }
            Engine::Dedicated { queue_capacity } => {
                Self::Dedicated(dedicated::Owner::start(queue_capacity, state, schedule)?)
            }
        })
    }

    fn worker(&self) -> io::Result<Worker> {
        match self {
            Self::Mutex { state, .. } => Ok(Worker::Mutex(state.clone())),
            Self::Dedicated(owner) => owner.session().map(Worker::Dedicated),
        }
    }

    fn failed(&self) -> bool {
        match self {
            Self::Mutex { state, maintainer } => {
                state.is_poisoned()
                    || maintainer
                        .as_ref()
                        .is_some_and(thread::JoinHandle::is_finished)
            }
            Self::Dedicated(owner) => owner.failed(),
        }
    }

    fn finish(self) -> io::Result<()> {
        match self {
            Self::Mutex { state, maintainer } => {
                if let Some(worker) = maintainer {
                    worker
                        .join()
                        .map_err(|_| io::Error::other("maintenance worker panicked"))??;
                }
                lock_state(&state)?.finish()
            }
            Self::Dedicated(owner) => owner.shutdown(),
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

fn serve_source(
    config: ServerConfig,
    state: ServerState,
    mut next: impl FnMut() -> Option<io::Result<TcpStream>>,
    live: bool,
) -> io::Result<ShutdownOutcome> {
    let handle = state.runtime.lifecycle.clone();
    let database = match Database::start(config, state) {
        Ok(db) => db,
        Err(e) => {
            handle.shutdown();
            handle.stopped();
            return Err(e);
        }
    };
    let mut workers = Workers::default();
    let result = loop {
        workers.reap();
        if handle.draining() || database.failed() {
            break Ok(());
        }
        let Some(connection) = next() else {
            break Ok(());
        };
        match connection {
            Ok(socket) => {
                if let Err(e) = workers.start(socket, &database, &handle, config) {
                    break Err(e);
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock && live => {
                handle.wait_for_activity(Duration::from_millis(5));
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::Interrupted
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::ConnectionReset
                ) =>
            {
                continue;
            }
            Err(e) => break Err(e),
        }
    };
    drop(next); // release the listening socket before waiting for any worker
    if live || result.is_err() || database.failed() {
        handle.shutdown();
    }
    let outcome = workers.finish(&handle, config.shutdown_grace);
    // Finite input drains naturally. Stop maintenance once those workers end.
    handle.shutdown();
    let engine_result = database.finish();
    handle.stopped();
    engine_result?;
    result?;
    Ok(outcome)
}
fn handle_connection(
    mut stream: &TcpStream,
    mut worker: Worker,
    handle: &ShutdownHandle,
    config: &ServerConfig,
) -> io::Result<Close> {
    stream.set_nonblocking(false)?;
    // Bound read polling even on platforms where shutdown(Read) alone may
    // not wake a pending receive. A poll timeout is not an idle expiry.
    let poll = Duration::from_millis(100);
    let idle = if config.idle_timeout.is_zero() {
        stream.read_timeout()?
    } else {
        Some(config.idle_timeout)
    };
    stream.set_read_timeout(Some(idle.map_or(poll, |timeout| timeout.min(poll))))?;
    #[cfg(feature = "bench-nodelay")]
    stream.set_nodelay(true)?;
    #[cfg(feature = "lock-metrics")]
    let mut timings = metrics::WorkerTimings::new(stream.peer_addr()?.port());
    let mut decoder = IncrementalDecoder::new();
    let mut input = [0; 4096];
    let mut output = Vec::new();

    loop {
        // Database execution and response delivery consume no idle budget.
        let waiting = Instant::now();
        let count = loop {
            if handle.draining() {
                return Ok(Close::Other);
            }
            let read = stream.read(&mut input);
            if handle.draining() {
                return Ok(Close::Other);
            }
            match read {
                Ok(0) => {
                    if decoder.finish().is_err() {
                        worker.protocol_error()?;
                        // A peer that half-closed its write side can still read errors.
                        reply(
                            stream,
                            &mut output,
                            Frame::Error("ERR truncated request".into()),
                            config.write_timeout,
                        )?;
                        return Ok(Close::Other);
                    }
                    return Ok(Close::Eof);
                }
                Ok(count) => break count,
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::Interrupted | ErrorKind::WouldBlock | ErrorKind::TimedOut
                    ) =>
                {
                    if idle.is_some_and(|limit| waiting.elapsed() >= limit) {
                        return Ok(Close::Idle);
                    }
                }
                Err(error) => return Err(error),
            }
        };

        // A read may end inside a frame or contain several pipelined requests.
        let mut remaining = &input[..count];
        while !remaining.is_empty() {
            let (used, request) = match decoder.feed(remaining) {
                Ok(result) => result,
                // There is no reliable next frame boundary after a framing error.
                Err(_) => {
                    if handle.draining() {
                        return Ok(Close::Other);
                    }
                    worker.protocol_error()?;
                    reply(
                        stream,
                        &mut output,
                        Frame::Error("ERR protocol error".into()),
                        config.write_timeout,
                    )?;
                    return Ok(Close::Other);
                }
            };
            if used == 0 || used > remaining.len() {
                return Err(io::Error::other("invalid decoder progress"));
            }
            remaining = &remaining[used..];
            if let Some(request) = request {
                // Passing this gate admits exactly one command, even if it
                // must then wait for a guard or a bounded inbox slot.
                if handle.draining() {
                    return Ok(Close::Other);
                }
                let response = worker.execute(
                    request,
                    #[cfg(feature = "lock-metrics")]
                    &mut timings,
                )?;
                reply(stream, &mut output, response, config.write_timeout)?;
            }
        }
    }
}

fn reply(
    mut stream: &TcpStream,
    output: &mut Vec<u8>,
    response: Frame,
    timeout: Duration,
) -> io::Result<()> {
    output.clear();
    encode(&response, output)?;
    drop(response);
    // Nonblocking sends make the deadline apply to the entire encoded reply.
    // Never leave a slow reader in an uninterruptible blocking write.
    stream.set_nonblocking(true)?;
    write_response(&mut stream, output, timeout)?;
    stream.set_nonblocking(false)
}

fn write_response(writer: &mut impl Write, mut bytes: &[u8], timeout: Duration) -> io::Result<()> {
    let started = Instant::now();
    while !bytes.is_empty() {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "response write deadline expired",
            ));
        }
        // Limit how much a single syscall can hand to the OS before
        // checking the deadline again, including on Windows loopback.
        match writer.write(&bytes[..bytes.len().min(64 * 1024)]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(remaining.min(Duration::from_millis(2)));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_handles_interruption_partial_progress_and_zero_writes() {
        struct Partial(Vec<u8>, bool);
        impl Write for Partial {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if !self.1 {
                    self.1 = true;
                    return Err(ErrorKind::Interrupted.into());
                }
                self.0.push(bytes[0]);
                Ok(1)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut writer = Partial(Vec::new(), false);
        let data = b"\0\xff\r\n";
        write_response(&mut writer, data, Duration::from_secs(1)).unwrap();
        assert_eq!(writer.0, data);
        let mut full: &mut [u8] = &mut [];
        assert_eq!(
            write_response(&mut full, data, Duration::from_secs(1))
                .unwrap_err()
                .kind(),
            ErrorKind::WriteZero
        );
    }

    #[test]
    fn poisoned_state_refuses_further_access() {
        let shared = Arc::new(Mutex::new(ServerState::new(ShutdownHandle::new(1))));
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
