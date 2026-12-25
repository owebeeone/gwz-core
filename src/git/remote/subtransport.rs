//! libgit2's Git protocol over a [`Connector`], which then reaches the remote
//! instead of libgit2.
//!
//! libgit2 gets a transport for one remote and one call; none is registered. It
//! says neither when a request is complete nor when it is done with an answer.
//! The first read after a write tells the exchange the one; the other is worked
//! out here, from what libgit2 did last. An exchange it had not come to the end of
//! is dropped, and so its connection is not used again.

use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, PoisonError};

use git2::transport::{Service as Action, SmartSubtransport, SmartSubtransportStream};
use gwz_connect::{CallContext, Choice, Connector, Exchange, Failure, FailureKind, Service, Shape};
use gwz_git_url::{Platform, parse};

use crate::git::gitbackend::transport_observations::TransportAttempt;

/// Ends a conversation when no request follows it; libgit2 writes one each time.
const FLUSH: &[u8] = b"0000";

/// What carries one libgit2 call to its remote.
#[derive(Clone)]
pub(crate) struct Subtransport {
    pub(crate) connector: Arc<dyn Connector>,
    pub(crate) shape: Shape,
    pub(crate) call: CallContext,
    pub(crate) choice: Choice,
    /// Learns why the call failed, which libgit2 would pass on only as a text.
    pub(crate) attempt: TransportAttempt,
    /// The exchange in use. libgit2 frees its stream before it closes.
    pub(crate) line: Arc<Mutex<Option<Line>>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Last {
    /// Nothing but reads since the exchange was opened.
    Listed,
    Asked,
    Answered,
}

pub(crate) struct Line {
    exchange: Box<dyn Exchange>,
    last: Last,
    /// A flush that libgit2 wrote and that nothing has followed.
    held: bool,
}

impl Line {
    fn read(&mut self, call: &CallContext, buffer: &mut [u8]) -> Result<usize, Failure> {
        self.send_held(call)?;
        if self.last == Last::Asked {
            self.last = Last::Answered;
        }
        self.exchange.read(call, buffer)
    }

    fn write(&mut self, call: &CallContext, data: &[u8]) -> Result<(), Failure> {
        self.send_held(call)?;
        if data == FLUSH {
            self.held = true;
            return Ok(());
        }
        self.last = Last::Asked;
        self.exchange.write(call, data)
    }

    fn send_held(&mut self, call: &CallContext) -> Result<(), Failure> {
        if std::mem::take(&mut self.held) {
            self.last = Last::Asked;
            self.exchange.write(call, FLUSH)?;
        }
        Ok(())
    }

    /// Finishes the exchange, or drops it if libgit2 gave up in the middle.
    fn end(mut self, call: &CallContext, shape: Shape) -> Result<(), Failure> {
        let complete = match shape {
            // libgit2 says goodbye, but not if it did not understand the list.
            Shape::Conversation => self.held && self.last != Last::Asked,
            Shape::Requests => self.last != Last::Asked,
        };
        if !complete {
            return Ok(());
        }
        // After an answer the server has ended, and would not take the goodbye.
        if shape == Shape::Conversation && self.last == Last::Listed {
            self.exchange.write(call, FLUSH)?;
        }
        self.exchange.finish(call)
    }
}

impl Subtransport {
    /// Whatever the end of an exchange brings, the server's answer stands: a push
    /// that it reported as done is done.
    fn end(&self) {
        let line = self
            .line
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(line) = line {
            let _ = line.end(&self.call, self.shape);
        }
    }

    fn broken(&self, failure: Failure) -> &'static str {
        self.attempt.broken(failure);
        "the connection to the remote failed"
    }

    fn on_line<T>(
        &self,
        act: impl FnOnce(&mut Line, &CallContext) -> Result<T, Failure>,
    ) -> io::Result<T> {
        let mut line = self.line.lock().unwrap_or_else(PoisonError::into_inner);
        match line.as_mut() {
            Some(line) => act(line, &self.call),
            None => Err(Failure::new(
                FailureKind::Protocol,
                "the exchange with the remote is over",
            )),
        }
        .map_err(|failure| io::Error::other(self.broken(failure)))
    }
}

impl SmartSubtransport for Subtransport {
    /// Called for a list, and in the shape [`Shape::Requests`] for each request.
    fn action(
        &self,
        url: &str,
        action: Action,
    ) -> Result<Box<dyn SmartSubtransportStream>, git2::Error> {
        self.end();
        let service = match action {
            Action::UploadPackLs => Service::UploadPackList,
            Action::UploadPack => Service::UploadPack,
            Action::ReceivePackLs => Service::ReceivePackList,
            Action::ReceivePack => Service::ReceivePack,
        };
        let address = parse(url, Platform::native());
        let exchange = self
            .connector
            .open(&self.call, &address, service, &self.choice)
            .map_err(|failure| git2::Error::from_str(self.broken(failure)))?;
        self.attempt.reached(&exchange.report());
        *self.line.lock().unwrap_or_else(PoisonError::into_inner) = Some(Line {
            exchange,
            last: Last::Listed,
            held: false,
        });
        Ok(Box::new(self.clone()))
    }

    fn close(&self) -> Result<(), git2::Error> {
        self.end();
        Ok(())
    }
}

impl Read for Subtransport {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.on_line(|line, call| line.read(call, buffer))
    }
}

impl Write for Subtransport {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.on_line(|line, call| line.write(call, data))?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
