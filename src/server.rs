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
#[cfg(test)]
mod hot_paths;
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

const ACCEPT_RETRY: Duration = Duration::from_millis(50);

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
    let mut accept_failing = false;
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
                accept_failing = false;
                if let Err(e) = workers.start(socket, &database, &handle, config) {
                    break Err(e);
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock && live => {
                accept_failing = false;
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
            Err(e) if live => {
                // Running out of file descriptors must not disconnect the
                // clients already being served. Report each episode once and
                // retry after a pause, or sooner when a connection closes.
                if !accept_failing {
                    eprintln!("Cannot accept connections, retrying: {e}");
                    accept_failing = true;
                }
                handle.wait_for_activity(ACCEPT_RETRY);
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
    // Replies are already grouped. With Nagle's algorithm on, the second send
    // of a pipeline waits for the peer's delayed ACK, about 40 ms on Linux.
    // Failure costs only latency, for example when the peer has already left.
    let _ = stream.set_nodelay(true);
    #[cfg(feature = "lock-metrics")]
    let mut timings = metrics::WorkerTimings::new(stream.peer_addr().map_or(0, |a| a.port()));
    let mut decoder = IncrementalDecoder::new();
    let mut input = [0; 4096];
    let mut replies = Replies::new(stream, config.write_timeout);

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
                        replies.push(Frame::Error("ERR truncated request".into()))?;
                        replies.flush()?;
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

        // Replies to commands that already ran are owed to the client however
        // this input ended, including on shutdown and protocol errors.
        let outcome = answer(
            &input[..count],
            &mut decoder,
            &mut worker,
            handle,
            &mut replies,
            #[cfg(feature = "lock-metrics")]
            &mut timings,
        );
        replies.flush()?;
        if let Some(reason) = outcome? {
            return Ok(reason);
        }
    }
}

/// Execute every complete request in one read. It may end inside a frame or
/// contain several pipelined requests. A returned reason closes the connection.
fn answer(
    mut remaining: &[u8],
    decoder: &mut IncrementalDecoder,
    worker: &mut Worker,
    handle: &ShutdownHandle,
    replies: &mut Replies<'_>,
    #[cfg(feature = "lock-metrics")] timings: &mut metrics::WorkerTimings,
) -> io::Result<Option<Close>> {
    while !remaining.is_empty() {
        let (used, request) = match decoder.feed(remaining) {
            Ok(result) => result,
            // There is no reliable next frame boundary after a framing error.
            Err(_) => {
                if !handle.draining() {
                    worker.protocol_error()?;
                    replies.push(Frame::Error("ERR protocol error".into()))?;
                }
                return Ok(Some(Close::Other));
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
                return Ok(Some(Close::Other));
            }
            let response = worker.execute(
                request,
                #[cfg(feature = "lock-metrics")]
                timings,
            )?;
            replies.push(response)?;
        }
    }
    Ok(None)
}

/// Encoded replies waiting for one send. Pipelined requests that arrived
/// together share it. The buffer is always flushed before the next read.
struct Replies<'a> {
    stream: &'a TcpStream,
    timeout: Duration,
    output: Vec<u8>,
    /// When the oldest waiting reply was completed.
    oldest: Instant,
    max_wait: Duration,
}

impl<'a> Replies<'a> {
    /// Send early once this much is waiting, before running another command.
    /// A buffer therefore holds less than this plus one encoded reply.
    const FLUSH_AT: usize = 64 * 1024;

    /// Send once a completed reply has waited this long. Behind slow commands
    /// grouping saves nothing, and the pause lets other clients take the lock.
    const MAX_WAIT: Duration = Duration::from_micros(250);

    fn new(stream: &'a TcpStream, timeout: Duration) -> Self {
        Self {
            stream,
            timeout,
            output: Vec::new(),
            oldest: Instant::now(),
            max_wait: Self::MAX_WAIT,
        }
    }

    fn push(&mut self, response: Frame) -> io::Result<()> {
        if self.output.is_empty() {
            self.oldest = Instant::now();
        }
        encode(&response, &mut self.output)?;
        drop(response);
        if self.output.len() >= Self::FLUSH_AT || self.oldest.elapsed() >= self.max_wait {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.output.is_empty() {
            return Ok(());
        }
        // Nonblocking sends make the deadline apply to the entire buffer.
        // Never leave a slow reader in an uninterruptible blocking write.
        self.stream.set_nonblocking(true)?;
        let result = write_response(&mut self.stream, &self.output, self.timeout);
        // Never resend after a failure. Some of these bytes may have left.
        self.output.clear();
        result?;
        self.stream.set_nonblocking(false)
    }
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

    const PING: &[u8] = b"*1\r\n$4\r\nPING\r\n";

    // Replies that only the size limit or an explicit flush can send.
    fn patient(socket: &TcpStream) -> Replies<'_> {
        let mut replies = Replies::new(socket, Duration::from_secs(5));
        replies.max_wait = Duration::MAX;
        replies
    }

    fn connected() -> (TcpStream, TcpStream) {
        let listener = bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (client, listener.accept().unwrap().0)
    }

    // Feed one read to a fresh worker, leaving unsent replies in the buffer.
    fn answer_once(
        input: &[u8],
        state: ServerState,
        replies: &mut Replies<'_>,
    ) -> io::Result<Option<Close>> {
        let handle = state.runtime.lifecycle.clone();
        answer(
            input,
            &mut IncrementalDecoder::new(),
            &mut Worker::Mutex(Arc::new(Mutex::new(state))),
            &handle,
            replies,
            #[cfg(feature = "lock-metrics")]
            &mut metrics::WorkerTimings::new(0),
        )
    }

    #[test]
    fn pipelined_replies_share_one_buffer_and_completed_ones_survive_early_exits() {
        let (_client, socket) = connected();
        let new_state = || ServerState::new(ShutdownHandle::new(1));

        let mut replies = patient(&socket);
        let outcome = answer_once(
            &[PING, PING, &PING[..5]].concat(),
            new_state(),
            &mut replies,
        );
        assert!(matches!(outcome, Ok(None)));
        assert_eq!(replies.output, b"+PONG\r\n+PONG\r\n");

        let mut replies = patient(&socket);
        let outcome = answer_once(&[PING, b"!", PING].concat(), new_state(), &mut replies);
        assert!(matches!(outcome, Ok(Some(Close::Other))));
        assert_eq!(replies.output, b"+PONG\r\n-ERR protocol error\r\n");

        // The failed append starts a shutdown in the middle of the pipeline.
        let mut state = new_state();
        state.aof = Some(Aof::read_only_for_test(
            std::fs::File::open("Cargo.toml").unwrap(),
        ));
        let set = b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$1\r\nv\r\n";
        let mut replies = patient(&socket);
        let outcome = answer_once(&[PING, set, PING].concat(), state, &mut replies);
        assert!(matches!(outcome, Ok(Some(Close::Other))));
        let Frame::Error(message) = aof_error() else {
            unreachable!()
        };
        assert_eq!(
            replies.output,
            format!("+PONG\r\n-{message}\r\n").as_bytes()
        );
    }

    #[test]
    fn a_reply_that_waited_too_long_is_sent_with_the_next_one() {
        let (mut client, socket) = connected();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut replies = patient(&socket);
        replies.push(Frame::Integer(1)).unwrap();
        assert_eq!(replies.output, b":1\r\n");
        replies.max_wait = Duration::ZERO;
        replies.push(Frame::Integer(2)).unwrap();
        assert!(replies.output.is_empty());
        let mut received = [0; 8];
        client.read_exact(&mut received).unwrap();
        assert_eq!(&received, b":1\r\n:2\r\n");
    }

    #[test]
    fn waiting_replies_are_sent_at_the_limit_and_dropped_after_a_failed_send() {
        let (mut client, socket) = connected();
        let mut replies = patient(&socket);
        let half = vec![b'x'; Replies::FLUSH_AT / 2];
        replies.push(Frame::BulkString(half.clone())).unwrap();
        assert!(!replies.output.is_empty());
        let reader = thread::spawn(move || {
            let mut bytes = Vec::new();
            client.read_to_end(&mut bytes).unwrap();
            bytes
        });
        replies.push(Frame::BulkString(half)).unwrap();
        assert!(replies.output.is_empty());
        replies.flush().unwrap();

        // A zero budget fails before the first byte. Nothing may be retried.
        replies.timeout = Duration::ZERO;
        replies.push(Frame::Integer(1)).unwrap();
        assert_eq!(replies.flush().unwrap_err().kind(), ErrorKind::TimedOut);
        assert!(replies.output.is_empty());
        replies.flush().unwrap();
        drop(socket);
        let mut expected = format!("${}\r\n", Replies::FLUSH_AT / 2).into_bytes();
        expected.resize(expected.len() + Replies::FLUSH_AT / 2, b'x');
        expected.extend_from_slice(b"\r\n");
        assert_eq!(reader.join().unwrap(), expected.repeat(2));
    }

    #[test]
    fn client_sockets_never_hold_back_small_replies() {
        let (mut client, accepted) = connected();
        let watched = accepted.try_clone().unwrap();
        assert!(!watched.nodelay().unwrap());
        let state = ServerState::new(ShutdownHandle::new(1));
        let server = thread::spawn(move || {
            let mut source = [Ok(accepted)].into_iter();
            serve_source(ServerConfig::default(), state, move || source.next(), false)
        });
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client.write_all(PING).unwrap();
        client.read_exact(&mut [0; 7]).unwrap();
        assert!(watched.nodelay().unwrap());
        drop(client);
        server.join().unwrap().unwrap();
    }

    #[test]
    fn a_live_listener_survives_accept_errors_and_a_finite_source_reports_them() {
        const TOO_MANY_OPEN_FILES: i32 = if cfg!(windows) { 10024 } else { 24 };
        let exhausted = || io::Error::from_raw_os_error(TOO_MANY_OPEN_FILES);
        for engine in [
            Engine::Mutex,
            Engine::Dedicated {
                queue_capacity: DEFAULT_CAPACITY,
            },
        ] {
            let config = ServerConfig {
                engine,
                ..Default::default()
            };
            let handle = ShutdownHandle::new(2);
            let (mut first, accepted) = connected();
            let (mut second, waiting) = connected();
            for client in [&first, &second] {
                client
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
            }
            let mut incoming = vec![
                Ok(accepted),
                Err(exhausted()),
                Err(exhausted()),
                Ok(waiting),
            ]
            .into_iter();
            let state = ServerState::new(handle.clone());
            let server = thread::spawn(move || {
                let next = move || {
                    Some(
                        incoming
                            .next()
                            .unwrap_or_else(|| Err(ErrorKind::WouldBlock.into())),
                    )
                };
                serve_source(config, state, next, true)
            });
            // The later connection arrives only after both failures. The
            // earlier one must still be served.
            for client in [&mut second, &mut first] {
                client.write_all(PING).unwrap();
                let mut reply = [0; 7];
                client.read_exact(&mut reply).unwrap();
                assert_eq!(&reply, b"+PONG\r\n");
            }
            handle.shutdown();
            let outcome = server.join().unwrap().unwrap();
            assert_eq!((outcome.clients.admitted, outcome.worker_panics), (2, 0));

            let error = serve_with_engine([Err(exhausted())].into_iter(), engine).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(TOO_MANY_OPEN_FILES));
        }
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
