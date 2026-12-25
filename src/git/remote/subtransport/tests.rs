use gwz_connect::{Cancel, Report};

use super::*;

/// Notes what is done to it.
struct Noted(Arc<Mutex<Vec<String>>>);

impl Noted {
    fn note(&self, text: impl Into<String>) {
        self.0.lock().unwrap().push(text.into());
    }
}

impl Exchange for Noted {
    fn read(&mut self, _: &CallContext, _: &mut [u8]) -> Result<usize, Failure> {
        self.note("read");
        Ok(0)
    }
    fn write(&mut self, _: &CallContext, data: &[u8]) -> Result<(), Failure> {
        self.note(String::from_utf8_lossy(data));
        Ok(())
    }
    fn finish(&mut self, _: &CallContext) -> Result<(), Failure> {
        self.note("finish");
        Ok(())
    }
    fn report(&self) -> Report {
        Report::default()
    }
}

#[test]
fn an_exchange_is_finished_only_when_libgit2_came_to_its_end() {
    use Shape::{Conversation, Requests};
    // `r` is a read, `w` a request, `f` a flush: libgit2's goodbye, if it is the last.
    for (shape, acts, expected) in [
        // A list, and nothing wanted.
        (Conversation, "rf", "read 0000 finish"),
        (Requests, "r", "read finish"),
        // After a transfer the server has gone: no goodbye.
        (Conversation, "rwrf", "read want read finish"),
        (Requests, "wr", "want read finish"),
        // Given up while a pack was sent.
        (Conversation, "rwwf", "read want want"),
        (Requests, "ww", "want want"),
        // A list that libgit2 did not understand.
        (Conversation, "r", "read"),
        // A flush that is part of a request.
        (Conversation, "rwfwrf", "read want 0000 want read finish"),
        (Conversation, "rwfrf", "read want 0000 read finish"),
    ] {
        let notes = Arc::default();
        let mut line = Line {
            exchange: Box::new(Noted(Arc::clone(&notes))),
            last: Last::Listed,
            held: false,
            told: Duration::ZERO,
        };
        let call = CallContext::new(Cancel::new(), None);
        for act in acts.chars() {
            match act {
                'r' => drop(line.read(&call, &mut [0; 4]).unwrap()),
                'w' => line.write(&call, b"want").unwrap(),
                _ => line.write(&call, FLUSH).unwrap(),
            }
        }
        line.end(&call, shape).unwrap();
        assert_eq!(
            notes.lock().unwrap().join(" "),
            expected,
            "{shape:?} {acts}"
        );
    }
}
