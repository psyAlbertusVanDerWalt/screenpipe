//! LOCAL FORK: holds a notification back until its window can show it.
//!
//! The window used to appear as soon as it existed, and its page got the text two seconds
//! later. A page that was not loaded by then missed the text. What remained was an
//! invisible window on top of everything else, which swallowed the clicks meant for the
//! windows below it.

use std::sync::{Mutex, MutexGuard};

static PANEL: Mutex<Handshake> = Mutex::new(Handshake {
    page_listens: false,
    waiting: None,
});

pub fn panel() -> MutexGuard<'static, Handshake> {
    PANEL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, PartialEq)]
pub struct PanelNotification {
    pub payload: String,
    pub auto_dismiss_ms: u64,
}

pub struct Handshake {
    page_listens: bool,
    waiting: Option<PanelNotification>,
}

impl Handshake {
    /// Returns the notification if it can be shown now. Otherwise it waits for the page,
    /// in place of an older one.
    pub fn offer(&mut self, notification: PanelNotification) -> Option<PanelNotification> {
        if self.page_listens {
            return Some(notification);
        }
        self.waiting = Some(notification);
        None
    }

    /// Returns the notification that waited for the page, if any.
    pub fn page_listens(&mut self) -> Option<PanelNotification> {
        self.page_listens = true;
        self.waiting.take()
    }

    /// Also happens when a page reloads itself.
    pub fn page_loads(&mut self) {
        self.page_listens = false;
    }

    pub fn is_waiting(&self) -> bool {
        self.waiting.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notification(payload: &str) -> PanelNotification {
        PanelNotification {
            payload: payload.into(),
            auto_dismiss_ms: 0,
        }
    }

    #[test]
    fn a_notification_waits_for_a_page_that_can_show_it() {
        let mut panel = Handshake {
            page_listens: false,
            waiting: None,
        };
        panel.page_loads();
        assert_eq!(panel.offer(notification("first")), None);
        assert_eq!(panel.offer(notification("second")), None);
        assert_eq!(panel.page_listens(), Some(notification("second")));
        assert_eq!(panel.page_listens(), None, "shown once");
        assert_eq!(
            panel.offer(notification("third")),
            Some(notification("third"))
        );

        // The page reloads: whatever it is sent now would be lost again.
        panel.page_loads();
        assert_eq!(panel.offer(notification("fourth")), None);
        assert!(panel.is_waiting());
        assert_eq!(panel.page_listens(), Some(notification("fourth")));
    }
}
