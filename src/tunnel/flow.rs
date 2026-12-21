//! One TCP connection: moves bytes between a smoltcp socket and the stream the
//! caller holds, slowing down either side when the other can't keep up, and
//! passing on the end of the data in each direction.

use anyhow::{anyhow, Result};
use smoltcp::socket::tcp::{Socket, SocketBuffer, State};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};
use tokio::sync::{mpsc, oneshot};

const BUFFER: usize = 128 * 1024;
const CHUNK: usize = 32 * 1024;
const QUEUED_CHUNKS: usize = 128;
/// Chunks moved per step, so that one busy flow can't starve the others.
const CHUNKS_PER_STEP: usize = 8;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for more data once the caller has finished sending.
const HALF_CLOSED_TIMEOUT: Duration = Duration::from_secs(120);

pub type Reply = oneshot::Sender<Result<DuplexStream>>;

pub struct Flow {
    /// The caller, until the connection opens or fails.
    waiting: Option<(Reply, DuplexStream)>,
    /// Dropped to tell the caller there is no more data.
    to_app: Option<mpsc::Sender<Vec<u8>>>,
    from_app: mpsc::Receiver<Vec<u8>>,
    app_finished: bool,
    unsent: Vec<u8>,
    opened_at: Instant,
    received_at: Instant,
}

impl Flow {
    pub fn socket() -> Socket<'static> {
        let buffer = || SocketBuffer::new(vec![0; BUFFER]);
        let mut socket = Socket::new(buffer(), buffer());
        socket.set_nagle_enabled(false);
        socket.set_keep_alive(Some(smoltcp::time::Duration::from_secs(30)));
        socket.set_timeout(Some(smoltcp::time::Duration::from_secs(90)));
        socket
    }

    /// `reply` gets the caller's stream once the connection is open.
    pub fn new(reply: Reply, now: Instant) -> Self {
        let (theirs, ours) = tokio::io::duplex(BUFFER);
        let (mut read, mut write) = tokio::io::split(ours);
        let (to_app, mut to_write) = mpsc::channel::<Vec<u8>>(QUEUED_CHUNKS);
        let (was_read, from_app) = mpsc::channel(QUEUED_CHUNKS);

        tokio::spawn(async move {
            let mut chunk = vec![0; CHUNK];
            while let Ok(n @ 1..) = read.read(&mut chunk).await {
                if was_read.send(chunk[..n].to_vec()).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            while let Some(chunk) = to_write.recv().await {
                if write.write_all(&chunk).await.is_err() {
                    return;
                }
            }
            let _ = write.shutdown().await;
        });

        Self {
            waiting: Some((reply, theirs)),
            to_app: Some(to_app),
            from_app,
            app_finished: false,
            unsent: Vec::new(),
            opened_at: now,
            received_at: now,
        }
    }

    /// Moves what can be moved. Returns whether the flow is over.
    pub fn step(&mut self, socket: &mut Socket, now: Instant) -> bool {
        if let Some((reply, stream)) = self.waiting.take() {
            if socket.may_send() {
                if reply.send(Ok(stream)).is_err() {
                    self.give_up(socket);
                    return false;
                }
                self.received_at = now;
            } else if socket.state() == State::Closed {
                let _ = reply.send(Err(anyhow!("connection refused")));
                return true;
            } else if now.duration_since(self.opened_at) > CONNECT_TIMEOUT {
                let _ = reply.send(Err(anyhow!("connection timed out")));
                self.give_up(socket);
                return false;
            } else {
                self.waiting = Some((reply, stream));
                return false;
            }
        }

        self.receive(socket, now);
        self.send(socket);

        if self.app_finished
            && socket.state() == State::FinWait2
            && now.duration_since(self.received_at) > HALF_CLOSED_TIMEOUT
        {
            self.give_up(socket);
            return false;
        }
        // Data can outlive the connection: wait until the caller has it all
        self.to_app.is_none() && matches!(socket.state(), State::Closed | State::TimeWait)
    }

    fn receive(&mut self, socket: &mut Socket, now: Instant) {
        let Some(to_app) = self.to_app.clone() else {
            return;
        };
        for _ in 0..CHUNKS_PER_STEP {
            if !socket.can_recv() {
                break;
            }
            match to_app.try_reserve() {
                Ok(slot) => {
                    let mut chunk = vec![0; CHUNK];
                    let n = socket.recv_slice(&mut chunk).unwrap_or(0);
                    chunk.truncate(n);
                    slot.send(chunk);
                    self.received_at = now;
                }
                // What stays in the socket's buffer slows the sender down
                Err(TrySendError::Full(())) => return,
                Err(TrySendError::Closed(())) => {
                    self.give_up(socket);
                    return;
                }
            }
        }
        if !socket.may_recv() {
            self.to_app = None;
        }
    }

    fn send(&mut self, socket: &mut Socket) {
        for _ in 0..CHUNKS_PER_STEP {
            if self.unsent.is_empty() {
                match self.from_app.try_recv() {
                    Ok(chunk) => self.unsent = chunk,
                    Err(TryRecvError::Empty) => return,
                    Err(TryRecvError::Disconnected) => {
                        self.app_finished = true;
                        if socket.may_send() {
                            socket.close();
                        }
                        return;
                    }
                }
            }
            match socket.send_slice(&self.unsent) {
                Ok(n @ 1..) => drop(self.unsent.drain(..n)),
                _ => return,
            }
        }
    }

    /// Resets the connection. The socket still has to be polled once, to tell
    /// the other side, so the flow is over on the next step.
    fn give_up(&mut self, socket: &mut Socket) {
        socket.abort();
        self.to_app = None;
    }
}
