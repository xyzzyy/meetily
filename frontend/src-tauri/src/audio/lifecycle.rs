//! The one owner of "is a recording running, and may the app exit?".
//!
//! A stop saves the meeting before it ends, so no work outlives `Stopping`.
//! A Quit request exists only inside `Stopping`: it cannot outlive its stop or
//! carry over to a later recording.

use std::sync::{Mutex, MutexGuard};

/// A recording is identified by the meeting ID it will be saved under.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Idle,
    Recording { id: String },
    Stopping { id: String, quit: bool },
}

/// What a Quit request must do now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum QuitRequest {
    ExitNow,
    /// Ask the user about this recording.
    Confirm(String),
    /// The running stop exits after it saves.
    Deferred,
}

/// What a confirmed Quit dialog must do.
pub(crate) enum QuitConfirmation<'a> {
    /// Stop the recording, then exit.
    Stop(StopTicket<'a>),
    Deferred,
    /// The dialog's recording is gone. Evaluate the Quit request again.
    Stale,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ClaimError {
    AlreadyStopping,
    NotActive,
}

pub(crate) struct Lifecycle(Mutex<Phase>);

impl Lifecycle {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Phase::Idle))
    }

    fn phase(&self) -> MutexGuard<'_, Phase> {
        // Every transition is one assignment, so a poisoned phase is still whole.
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// True from the start of a recording until its stop has saved it.
    pub(crate) fn is_busy(&self) -> bool {
        *self.phase() != Phase::Idle
    }

    /// True while capture runs and no stop owns it.
    pub(crate) fn is_live(&self) -> bool {
        matches!(*self.phase(), Phase::Recording { .. })
    }

    pub(crate) fn begin(&self, id: String) {
        *self.phase() = Phase::Recording { id };
    }

    /// Take exclusive ownership of the stop.
    pub(crate) fn claim_stop(&self) -> Result<StopTicket<'_>, ClaimError> {
        let mut phase = self.phase();
        match &*phase {
            Phase::Idle => Err(ClaimError::NotActive),
            Phase::Stopping { .. } => Err(ClaimError::AlreadyStopping),
            Phase::Recording { id } => {
                *phase = Phase::Stopping { id: id.clone(), quit: false };
                Ok(StopTicket { lifecycle: self, saved: false })
            }
        }
    }

    pub(crate) fn request_quit(&self) -> QuitRequest {
        match &mut *self.phase() {
            Phase::Idle => QuitRequest::ExitNow,
            Phase::Recording { id } => QuitRequest::Confirm(id.clone()),
            Phase::Stopping { quit, .. } => {
                *quit = true;
                QuitRequest::Deferred
            }
        }
    }

    pub(crate) fn confirm_quit(&self, dialog_id: &str) -> QuitConfirmation<'_> {
        let mut phase = self.phase();
        match &mut *phase {
            Phase::Recording { id } if id == dialog_id => {
                *phase = Phase::Stopping { id: dialog_id.to_string(), quit: true };
                QuitConfirmation::Stop(StopTicket { lifecycle: self, saved: false })
            }
            Phase::Stopping { id, quit } if id == dialog_id => {
                *quit = true;
                QuitConfirmation::Deferred
            }
            _ => QuitConfirmation::Stale,
        }
    }
}

/// Exclusive ownership of one stop. Dropping it, including during unwind,
/// returns to `Idle` and abandons a deferred Quit.
pub(crate) struct StopTicket<'a> {
    lifecycle: &'a Lifecycle,
    saved: bool,
}

impl StopTicket<'_> {
    /// End the stop. Returns true when a deferred Quit must exit now: the
    /// recording is saved and nothing else is running.
    pub(crate) fn finish(mut self, saved: bool) -> bool {
        self.saved = saved;
        let exit = saved && matches!(*self.lifecycle.phase(), Phase::Stopping { quit: true, .. });
        exit
    }
}

impl Drop for StopTicket<'_> {
    fn drop(&mut self) {
        *self.lifecycle.phase() = Phase::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording(id: &str) -> Lifecycle {
        let lifecycle = Lifecycle::new();
        lifecycle.begin(id.into());
        lifecycle
    }

    #[test]
    fn one_stop_owns_a_recording_and_the_app_stays_busy_until_it_ends() {
        let lifecycle = recording("a");
        assert!(lifecycle.is_live());
        let ticket = lifecycle.claim_stop().ok().unwrap();
        assert!(lifecycle.is_busy() && !lifecycle.is_live());
        assert_eq!(lifecycle.claim_stop().err(), Some(ClaimError::AlreadyStopping));
        assert!(!ticket.finish(true), "no Quit was requested");
        assert!(!lifecycle.is_busy());
        assert_eq!(lifecycle.claim_stop().err(), Some(ClaimError::NotActive));
    }

    #[test]
    fn quit_during_a_stop_exits_only_after_a_successful_save() {
        for saved in [true, false] {
            let lifecycle = recording("a");
            let ticket = lifecycle.claim_stop().ok().unwrap();
            assert_eq!(lifecycle.request_quit(), QuitRequest::Deferred);
            assert_eq!(ticket.finish(saved), saved);
        }
    }

    #[test]
    fn an_abandoned_stop_drops_its_quit_request() {
        let lifecycle = recording("a");
        let ticket = lifecycle.claim_stop().ok().unwrap();
        lifecycle.request_quit();
        drop(ticket);
        lifecycle.begin("b".into());
        assert!(!lifecycle.claim_stop().ok().unwrap().finish(true));
    }

    #[test]
    fn an_unconfirmed_quit_leaves_no_state_behind() {
        let lifecycle = recording("a");
        assert_eq!(lifecycle.request_quit(), QuitRequest::Confirm("a".into()));
        // The user cancels: the later ordinary stop must not exit.
        assert!(!lifecycle.claim_stop().ok().unwrap().finish(true));
    }

    #[test]
    fn a_dialog_acts_only_on_its_own_recording() {
        let lifecycle = recording("a");
        assert!(!lifecycle.claim_stop().ok().unwrap().finish(true));
        assert!(matches!(lifecycle.confirm_quit("a"), QuitConfirmation::Stale));
        lifecycle.begin("b".into());
        assert!(matches!(lifecycle.confirm_quit("a"), QuitConfirmation::Stale));
        assert!(lifecycle.is_live(), "recording b is untouched");

        let QuitConfirmation::Stop(ticket) = lifecycle.confirm_quit("b") else {
            panic!("the dialog for b must stop b");
        };
        assert!(matches!(lifecycle.confirm_quit("b"), QuitConfirmation::Deferred));
        assert!(ticket.finish(true));
        assert_eq!(lifecycle.request_quit(), QuitRequest::ExitNow);
    }
}
