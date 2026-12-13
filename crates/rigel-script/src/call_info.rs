//! What a backend call (`pm.db`, `pm.messages`) tells the step timeline about itself, so the
//! run result can show how long connecting took apart from the query or publish.
//!
//! A backend's blocking `call` leaves the note for its calling thread before it returns, and
//! the caller takes it right after, on that same thread. Nothing is shared between threads,
//! so parallel requests cannot read each other's notes.

use std::cell::Cell;
use std::time::Duration;

/// How a call got its connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectNote {
    /// How long opening took; zero when an earlier run's connection was reused.
    pub took: Duration,
    /// An already open connection served the call.
    pub reused: bool,
}

thread_local! {
    static NOTE: Cell<Option<ConnectNote>> = const { Cell::new(None) };
}

/// Leave `note` for the caller of this thread's backend call (`None` clears it).
pub fn set(note: Option<ConnectNote>) {
    NOTE.with(|n| n.set(note));
}

/// Take the note left by the call that just returned on this thread.
pub fn take() -> Option<ConnectNote> {
    NOTE.with(Cell::take)
}

/// The text a step appends to its outcome for `note` and the whole call's `total`.
pub fn describe(note: ConnectNote, total: Duration) -> String {
    let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    if note.reused {
        format!("connection reused, run {} ms", ms(total))
    } else {
        format!(
            "connect {} ms, run {} ms",
            ms(note.took),
            ms(total.saturating_sub(note.took))
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_is_taken_once_and_text_splits_connect_from_run() {
        set(Some(ConnectNote {
            took: Duration::from_millis(200),
            reused: false,
        }));
        let n = take().unwrap();
        assert!(take().is_none());
        assert_eq!(
            describe(n, Duration::from_millis(250)),
            "connect 200 ms, run 50 ms"
        );
        let r = ConnectNote {
            took: Duration::ZERO,
            reused: true,
        };
        assert_eq!(
            describe(r, Duration::from_millis(7)),
            "connection reused, run 7 ms"
        );
    }
}
