//! One bounded inbox per database, one reusable reply slot per worker.
use super::{Frame, ServerState, maintenance::Schedule};
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[cfg(feature = "lock-metrics")]
use std::time::Instant;

enum Message {
    ProtocolError,
    Execute(Frame, SyncSender<Response>),
    Shutdown,
}

struct Response {
    frame: Frame,
    #[cfg(feature = "lock-metrics")]
    began: Instant,
    #[cfg(feature = "lock-metrics")]
    ended: Instant,
}

fn stopped() -> io::Error {
    io::Error::other("database owner stopped; restart required")
}

fn run(
    inbox: Receiver<Message>,
    mut state: ServerState,
    mut schedule: Option<Schedule>,
) -> io::Result<()> {
    loop {
        let message = if let Some(schedule) = &schedule
            && !state.runtime.lifecycle.draining()
        {
            match inbox.recv_timeout(schedule.remaining()) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match inbox.recv() {
                Ok(message) => Some(message),
                Err(_) => break,
            }
        };
        match message {
            None => {}
            Some(Message::ProtocolError) => state.runtime.protocol_error(),
            Some(Message::Shutdown) => break,
            Some(Message::Execute(request, reply)) => {
                #[cfg(feature = "lock-metrics")]
                let began = Instant::now();
                let frame = state.execute(request);
                let result = reply.try_send(Response {
                    frame,
                    #[cfg(feature = "lock-metrics")]
                    began,
                    #[cfg(feature = "lock-metrics")]
                    ended: Instant::now(),
                });
                // A disconnected worker cannot undo a mutation. Full is impossible
                // for a live session with just one outstanding request.
                #[cfg(feature = "lock-metrics")]
                if result.is_err() {
                    use std::io::Write;
                    let _ = writeln!(io::stderr(), "ABANDONED [1]");
                }
                drop(result);
            }
        }
        // A full inbox may never time out. Check the schedule after every message too.
        if let Some(schedule) = &mut schedule
            && schedule.remaining().is_zero()
            && !state.runtime.lifecycle.draining()
        {
            state.expire_due(schedule.batch_size);
            schedule.restart();
        }
    }
    state.finish()
}

pub(super) struct Owner {
    sender: SyncSender<Message>,
    alive: Weak<()>,
    thread: JoinHandle<io::Result<()>>,
}

impl Owner {
    pub(super) fn start(
        capacity: usize,
        state: ServerState,
        schedule: Option<Schedule>,
    ) -> io::Result<Self> {
        let (sender, inbox) = mpsc::sync_channel(capacity);
        let lifetime = Arc::new(());
        let alive = Arc::downgrade(&lifetime);
        let thread = thread::Builder::new()
            .name("ferrumdb-owner".into())
            .spawn(move || {
                let _lifetime = lifetime;
                run(inbox, state, schedule)
            })
            .map_err(|e| io::Error::new(e.kind(), format!("cannot start database owner: {e}")))?;
        Ok(Self {
            sender,
            alive,
            thread,
        })
    }

    pub(super) fn failed(&self) -> bool {
        self.thread.is_finished()
    }

    pub(super) fn session(&self) -> io::Result<Session> {
        if self.failed() {
            return Err(stopped());
        }
        let (reply, responses) = mpsc::sync_channel(1);
        Ok(Session {
            sender: self.sender.clone(),
            alive: self.alive.clone(),
            reply,
            responses,
        })
    }

    pub(super) fn shutdown(self) -> io::Result<()> {
        // All workers have joined. Nothing can submit after this message.
        let sent = self.sender.send(Message::Shutdown);
        self.thread
            .join()
            .map_err(|_| io::Error::other("database owner panicked; restart required"))??;
        sent.map_err(|_| stopped())
    }
}

pub(super) struct Session {
    sender: SyncSender<Message>,
    alive: Weak<()>,
    reply: SyncSender<Response>,
    responses: Receiver<Response>,
}

impl Session {
    pub(super) fn protocol_error(&self) -> io::Result<()> {
        self.sender
            .send(Message::ProtocolError)
            .map_err(|_| stopped())
    }

    pub(super) fn execute(
        &mut self,
        request: Frame,
        #[cfg(feature = "lock-metrics")] timings: &mut super::metrics::QueueTimings,
    ) -> io::Result<Frame> {
        let message = Message::Execute(request, self.reply.clone());
        #[cfg(feature = "lock-metrics")]
        let (start, full) = {
            let start = Instant::now();
            let full = match self.sender.try_send(message) {
                Ok(()) => false,
                Err(mpsc::TrySendError::Full(msg)) => {
                    self.sender.send(msg).map_err(|_| stopped())?;
                    true
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return Err(stopped()),
            };
            (start, full)
        };
        #[cfg(not(feature = "lock-metrics"))]
        self.sender.send(message).map_err(|_| stopped())?;
        #[cfg(feature = "lock-metrics")]
        let submitted = Instant::now();

        // We retain a reply sender for reuse, so recv() alone cannot detect
        // owner panic. Check liveness only on timeout. Never resubmit.
        loop {
            match self.responses.recv_timeout(Duration::from_secs(1)) {
                Ok(response) => {
                    #[cfg(feature = "lock-metrics")]
                    timings.record(start, submitted, response.began, response.ended, full);
                    return Ok(response.frame);
                }
                Err(RecvTimeoutError::Timeout) if self.alive.strong_count() != 0 => continue,
                Err(_) => return Err(stopped()),
            }
        }
    }
}

#[cfg(test)]
mod tests;
