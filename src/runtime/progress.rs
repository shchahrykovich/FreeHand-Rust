//! Opt-in progress communication; reminders ride existing model requests, never start their own.

use std::time::Instant;

pub const PROMPT: &str = "
## Progress updates
Before your first tool call, state in one sentence what you are about to do. While working, give short updates at
key moments: when you find something, change direction, or hit a blocker. Brief is good; silent is not. One sentence
per update is almost always enough. Use the person's language.
Share useful findings, decisions and next steps, not your internal deliberation. Group related operations into one
update rather than narrating each tool call. Do not invent progress or repeat an update when nothing has changed.
Before a lengthy operation, briefly say what you are doing and why. If work remains, include your update with the
next tool call in the same response: a reply without a tool call ends your turn. Finish with the result, not a promise
to keep working.
";
pub const REMINDER: &str = "[harness] The user hasn't heard from you in a while. As you continue, keep them updated \
when there's something to tell: a finding, a change of plan, or a blocker. One short sentence is enough; don't \
narrate internal deliberation or invent progress. If work remains, include the update with your next tool call in the \
same response.";
pub const SILENT_RESPONSES: u32 = 5;
pub const SILENT_SECONDS: f64 = 60.0;
pub const MAX_REMINDERS: u32 = 3;

/// One user turn's silence budget. Tool output and reasoning are not user-facing progress reports.
pub struct Reminder {
    clock: Box<dyn Fn() -> f64 + Send>,
    since: f64,
    silent: u32,
    pub sent: u32,
}

impl Default for Reminder {
    fn default() -> Self {
        let start = Instant::now();
        Reminder::with_clock(Box::new(move || start.elapsed().as_secs_f64()))
    }
}

impl Reminder {
    pub fn with_clock(clock: Box<dyn Fn() -> f64 + Send>) -> Self {
        let since = clock();
        Reminder { clock, since, silent: 0, sent: 0 }
    }

    pub fn observe(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.since = (self.clock)();
            self.silent = 0;
            self.sent = 0;
        } else {
            self.silent += 1;
        }
    }

    pub fn note(&mut self) -> Option<&'static str> {
        if self.silent == 0 || self.sent >= MAX_REMINDERS {
            return None;
        }
        if self.silent < SILENT_RESPONSES && (self.clock)() - self.since < SILENT_SECONDS {
            return None;
        }
        self.sent += 1;
        // Re-arm from this reminder, not from the original update, so time-based reminders cannot pile up.
        self.silent = 0;
        self.since = (self.clock)();
        Some(REMINDER)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn reminds_after_silent_responses_or_time() {
        let t = Arc::new(Mutex::new(0.0));
        let tc = t.clone();
        let mut r = Reminder::with_clock(Box::new(move || *tc.lock().unwrap()));
        assert!(r.note().is_none());
        for _ in 0..4 {
            r.observe("");
        }
        assert!(r.note().is_none());
        r.observe("");
        assert_eq!(r.note(), Some(REMINDER));
        r.observe("");
        *t.lock().unwrap() = 61.0;
        assert_eq!(r.note(), Some(REMINDER));
        r.observe("I found it.");
        assert!(r.note().is_none());
    }

    #[test]
    fn at_most_three_reminders() {
        let mut r = Reminder::with_clock(Box::new(|| 0.0));
        let mut n = 0;
        for _ in 0..40 {
            r.observe("");
            if r.note().is_some() {
                n += 1;
            }
        }
        assert_eq!(n, MAX_REMINDERS);
    }
}
