//! The accept loop: every connection through the gate, the authenticated ones to the app.

use std::io::{BufReader, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::events::{GateEvent, emit};
use super::{ControlStream, Gate};

/// The first wait after a failed accept; it doubles while accepts keep failing.
const FIRST_RETRY: Duration = Duration::from_millis(50);
/// The longest wait between failed accepts.
const MAX_RETRY: Duration = Duration::from_secs(5);
/// How long one attempt to wake the loop with a connection of its own waits.
const WAKE_ATTEMPT: Duration = Duration::from_millis(100);
/// Attempts to wake the loop before the stop gives up.
const WAKE_ATTEMPTS: u32 = 10;
/// How long a stop whose wake-up failed waits for the loop's thread to end before it says so.
const EXIT_WAIT: Duration = Duration::from_millis(500);
/// The accepting thread's longest sleep without looking at the stop flag.
const SLICE: Duration = Duration::from_millis(10);
/// While this many times [`super::AuthLimits::max_handshakes`] handshakes are alive, the
/// accepting thread takes no new connection: they wait in the system's queue.
pub(crate) const THREAD_CEILING: usize = 4;

impl Gate {
    /// Serve `listener` for as long as it lives (this call does not return): see
    /// [`Gate::spawn`], which runs the same loop on a thread of its own and can be stopped.
    pub fn accept_loop<F>(&self, listener: TcpListener, serve: F)
    where
        F: Fn(BufReader<ControlStream>, ControlStream) + Send + Sync + 'static,
    {
        self.run(listener, Arc::new(serve), &AtomicBool::new(false));
    }

    /// Serve `listener` on a thread of its own (`control-listener`) until the returned
    /// [`AcceptLoop`] is stopped or dropped. Every connection is [admitted](Gate::admit) and, on a
    /// thread of its own (`control-client`), [handshaken](super::Admitted::handshake); an
    /// authenticated one is handed to `serve`, the app's request loop, on that thread, with its
    /// place among the authenticated connections held until `serve` returns (or panics). `serve`
    /// reads the requests through the reader (it may already hold one the client sent with its
    /// token) and owns its line limit and its replies; a line it refuses is answered with
    /// [`Gate::refuse_and_close`].
    ///
    /// A new connection is never closed for want of a place ([`super::AuthLimits::max_handshakes`]
    /// limits the drains of refusals instead). With four times `max_handshakes` handshakes alive
    /// the loop takes no new connection until some end: they wait in the system's queue, which is
    /// what bounds the threads. A failed accept waits (50 ms, doubling up to 5 s while it keeps
    /// failing; not for a connection that went before it was taken). Both, and a connection no
    /// thread can be started for (closed), are told to [`Gate::on_event`]. The loop looks at the
    /// stop flag after every accept and at least every 10 ms while it waits.
    pub fn spawn<F>(&self, listener: TcpListener, serve: F) -> std::io::Result<AcceptLoop>
    where
        F: Fn(BufReader<ControlStream>, ControlStream) + Send + Sync + 'static,
    {
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let gate = self.clone();
        let flag = Arc::clone(&stop);
        let serve = Arc::new(serve);
        let thread = std::thread::Builder::new().name("control-listener".into()).spawn(move || gate.run(listener, serve, &flag))?;
        Ok(AcceptLoop {
            addr,
            stop,
            thread: Some(thread),
            #[cfg(test)]
            dial: TcpStream::connect_timeout,
        })
    }

    fn run<F>(&self, listener: TcpListener, serve: Arc<F>, stop: &AtomicBool)
    where
        F: Fn(BufReader<ControlStream>, ControlStream) + Send + Sync + 'static,
    {
        let mut retry = FIRST_RETRY;
        for stream in listener.incoming() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let stream = match stream {
                Ok(stream) => {
                    retry = FIRST_RETRY;
                    stream
                }
                // One connection went before it was taken: nothing wrong with the listener.
                Err(error) if matches!(error.kind(), ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::Interrupted) => {
                    emit(&self.events, GateEvent::AcceptFailed { error, retry_in: Duration::ZERO });
                    continue;
                }
                Err(error) => {
                    emit(&self.events, GateEvent::AcceptFailed { error, retry_in: retry });
                    if pause(stop, retry) {
                        break;
                    }
                    retry = retry.saturating_mul(2).min(MAX_RETRY);
                    continue;
                }
            };
            // Back pressure: no thread for it while too many live; it waits here, not closed, and
            // the others in the system's queue.
            let ceiling = THREAD_CEILING.saturating_mul(self.limits.max_handshakes);
            let mut stopped = false;
            while !stopped && self.handshakes() >= ceiling {
                stopped = pause(stop, SLICE);
            }
            if stopped {
                break;
            }
            let admitted = self.admit(stream);
            let serve = Arc::clone(&serve);
            let spawned = std::thread::Builder::new().name("control-client".into()).spawn(move || {
                // A refused, evicted or busy peer was answered and closed by the handshake.
                if let Ok(conn) = admitted.handshake() {
                    conn.serve(|reader, writer| serve(reader, writer));
                }
            });
            // Without a thread the closure was dropped, and with it the connection (closed), its
            // waiting place and its handshake count.
            if let Err(error) = spawned {
                emit(&self.events, GateEvent::NoThread { error });
            }
        }
        drop(listener);
        #[cfg(test)]
        std::thread::sleep(self.exit_delay);
        emit(&self.events, GateEvent::Stopped);
    }
}

/// Sleep `wait` in slices, looking at the stop flag; true when it is up.
fn pause(stop: &AtomicBool, wait: Duration) -> bool {
    let end = Instant::now() + wait;
    loop {
        if stop.load(Ordering::Acquire) {
            return true;
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(left.min(SLICE));
    }
}

/// The accept loop started by [`Gate::spawn`]. [`AcceptLoop::stop`], or dropping it, ends the loop
/// and closes the listener; connections already admitted or served go on until they end.
#[derive(Debug)]
#[must_use = "dropping it stops the accept loop"]
pub struct AcceptLoop {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// How the stop dials its wake-up connection (tests replace it).
    #[cfg(test)]
    dial: fn(&SocketAddr, Duration) -> std::io::Result<TcpStream>,
}

impl AcceptLoop {
    /// The address the loop listens on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stop the loop and wait for its thread: it is woken by a connection of its own, which it
    /// closes unanswered. A wake-up refused means the listener is closed already (the loop is on
    /// its way out, woken by another connection): the thread is waited for. Another failure waits
    /// up to 500 ms for the thread to end, then is returned: the loop could not be woken and ends
    /// at its next connection, and its thread is not waited for. The stop takes at most about
    /// 1.5 s of its own (ten wake-ups of 100 ms, then the 500 ms), plus the end of the loop's
    /// thread, which only waits on the app's [`Gate::on_event`] callback.
    pub fn stop(mut self) -> std::io::Result<()> {
        self.halt()
    }

    /// Raise the stop flag only, as a stop that has not dialed yet (tests).
    #[cfg(test)]
    pub(crate) fn raise_flag(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Dial the wake-up connection with `dial` instead (tests).
    #[cfg(test)]
    pub(crate) fn with_dial(mut self, dial: fn(&SocketAddr, Duration) -> std::io::Result<TcpStream>) -> Self {
        self.dial = dial;
        self
    }

    /// Dial the wake-up connection.
    fn wake(&self, at: &SocketAddr, timeout: Duration) -> std::io::Result<TcpStream> {
        #[cfg(test)]
        return (self.dial)(at, timeout);
        #[cfg(not(test))]
        TcpStream::connect_timeout(at, timeout)
    }

    /// The loop's thread has ended (tests).
    #[cfg(test)]
    pub(crate) fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn halt(&mut self) -> std::io::Result<()> {
        self.stop.store(true, Ordering::Release);
        let Some(thread) = self.thread.take() else { return Ok(()) };
        // A listener on every address is woken on its loopback one.
        let wake = match self.addr.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => SocketAddr::new(Ipv4Addr::LOCALHOST.into(), self.addr.port()),
            IpAddr::V6(ip) if ip.is_unspecified() => SocketAddr::new(Ipv6Addr::LOCALHOST.into(), self.addr.port()),
            _ => self.addr,
        };
        // A real connection may wake the loop first, which then closes the port: the attempts stop
        // as soon as the loop's thread has ended.
        let mut failed = None;
        for _ in 0..WAKE_ATTEMPTS {
            if thread.is_finished() {
                failed = None;
                break;
            }
            match self.wake(&wake, WAKE_ATTEMPT) {
                // Woken, or nobody listens any more: the listener is closed only once the loop
                // has left, so its thread is on its way out.
                Ok(_) => {
                    failed = None;
                    break;
                }
                Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                    failed = None;
                    break;
                }
                Err(e) => failed = Some(e),
            }
        }
        if let Some(e) = failed {
            let give_up = Instant::now() + EXIT_WAIT;
            while !thread.is_finished() {
                if Instant::now() >= give_up {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        thread.join().map_err(|_| std::io::Error::other("the control accept loop panicked"))
    }
}

impl Drop for AcceptLoop {
    fn drop(&mut self) {
        // A destructor cannot report: `stop` is the call that says why the loop could not be
        // woken (it then ends at its next connection).
        let _ = self.halt();
    }
}
