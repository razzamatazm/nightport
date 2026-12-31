//! The replay buffer's tape as the UI sees it, on Windows.
//!
//! The capture's thread opens and closes the buffer, and the UI asks how
//! much it holds on every repaint. The capture's thread only sends news
//! of the tape, so it never waits on a lock the UI holds. Everything here
//! is weak: the UI stops asking when replay is turned off, and news left
//! unread must not keep the footage in memory.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Weak};

/// A replay buffer's tape starting or stopping, as the UI is told of it.
pub(super) enum TapeNews<T> {
    Opened(Weak<T>),
    Closed(Weak<T>),
}

impl<T> TapeNews<T> {
    pub(super) fn opened(tape: &Arc<T>) -> Self {
        Self::Opened(Arc::downgrade(tape))
    }

    pub(super) fn closed(tape: &Arc<T>) -> Self {
        Self::Closed(Arc::downgrade(tape))
    }
}

/// The running buffer's tape as the UI last heard, and its news since.
pub(super) struct ShownTape<T> {
    news: Receiver<TapeNews<T>>,
    tape: Weak<T>,
}

impl<T> ShownTape<T> {
    /// Where the capture's thread sends its news, and the UI's end.
    pub(super) fn new() -> (Sender<TapeNews<T>>, Self) {
        let (sender, news) = channel();
        (sender, Self { news, tape: Weak::new() })
    }

    /// The running buffer's tape, after the news since the last call.
    /// A tape that is gone is no buffer.
    pub(super) fn current(&mut self) -> Option<Arc<T>> {
        while let Ok(news) = self.news.try_recv() {
            match news {
                TapeNews::Opened(tape) => self.tape = tape,
                // A buffer can be closed after the next one opened.
                TapeNews::Closed(tape) => {
                    if Weak::ptr_eq(&self.tape, &tape) {
                        self.tape = Weak::new();
                    }
                }
            }
        }
        self.tape.upgrade()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn news_nobody_reads_keeps_no_tape() {
        let (news, mut shown) = ShownTape::new();
        let tape = Arc::new(());
        news.send(TapeNews::opened(&tape)).unwrap();
        news.send(TapeNews::closed(&tape)).unwrap();
        // Replay is turned off and the UI has not asked since.
        assert_eq!(Arc::strong_count(&tape), 1);
        let gone = Arc::downgrade(&tape);
        drop(tape);
        assert!(gone.upgrade().is_none());
        assert!(shown.current().is_none());
    }

    #[test]
    fn a_tape_the_ui_has_seen_is_not_kept_once_its_buffer_is_dropped() {
        let (news, mut shown) = ShownTape::new();
        let tape = Arc::new(());
        news.send(TapeNews::opened(&tape)).unwrap();
        assert!(shown.current().is_some_and(|seen| Arc::ptr_eq(&seen, &tape)));
        assert_eq!(Arc::strong_count(&tape), 1);
        // Dropped with its close still unread, or never sent.
        drop(tape);
        assert!(shown.current().is_none());
    }

    #[test]
    fn a_late_close_of_an_old_tape_does_not_hide_a_newer_one() {
        let (news, mut shown) = ShownTape::new();
        let (old, new) = (Arc::new(1), Arc::new(2));
        news.send(TapeNews::opened(&old)).unwrap();
        news.send(TapeNews::opened(&new)).unwrap();
        news.send(TapeNews::closed(&old)).unwrap();
        assert_eq!(shown.current().as_deref(), Some(&2));
        // The same with the old tape gone before the UI asks.
        news.send(TapeNews::opened(&old)).unwrap();
        news.send(TapeNews::opened(&new)).unwrap();
        news.send(TapeNews::closed(&old)).unwrap();
        drop(old);
        assert_eq!(shown.current().as_deref(), Some(&2));
        news.send(TapeNews::closed(&new)).unwrap();
        assert!(shown.current().is_none());
    }
}
