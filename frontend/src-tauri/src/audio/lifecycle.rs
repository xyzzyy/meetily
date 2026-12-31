//! The one owner of "is a recording running, and may the app exit?".
//!
//! Every transition and its exit decision happen under one lock. A deferred
//! Quit belongs to one stop, so it cannot carry over to a later recording.

use std::sync::{Arc, Mutex, MutexGuard};

use super::{recording_commands::StopOutcome, RecordingState};

pub(crate) static LIFECYCLE: Lifecycle = Lifecycle::new();

enum Phase {
    Idle,
    Recording(Arc<RecordingState>),
    /// With `quit`, the app exits after this stop.
    Stopping {
        session: Arc<RecordingState>,
        quit: bool,
    },
}

/// What a Quit request must do now.
pub(crate) enum QuitRequest {
    ExitNow,
    /// Ask the user about this recording.
    Confirm(Arc<RecordingState>),
    /// The app exits after the running stop saves the recording.
    Deferred,
}

pub(crate) struct Lifecycle(Mutex<Phase>);

impl Lifecycle {
    const fn new() -> Self {
        Self(Mutex::new(Phase::Idle))
    }

    fn phase(&self) -> MutexGuard<'_, Phase> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// True from the start of a recording until its stop ends.
    pub(crate) fn is_busy(&self) -> bool {
        !matches!(*self.phase(), Phase::Idle)
    }

    /// The recording that runs or stops now.
    pub(crate) fn meeting_id(&self) -> Option<String> {
        match &*self.phase() {
            Phase::Idle => None,
            Phase::Recording(session) | Phase::Stopping { session, .. } => {
                Some(session.meeting_id().to_string())
            }
        }
    }

    /// True while this session records and no stop owns it.
    pub(crate) fn is_live(&self, session: &Arc<RecordingState>) -> bool {
        matches!(&*self.phase(), Phase::Recording(live) if Arc::ptr_eq(live, session))
    }

    pub(crate) fn begin(&self, session: Arc<RecordingState>) -> Result<(), String> {
        let mut phase = self.phase();
        if !matches!(*phase, Phase::Idle) {
            return Err("Recording already in progress".to_string());
        }
        *phase = Phase::Recording(session);
        Ok(())
    }

    /// Take exclusive ownership of the stop of `expected`, or of any recording.
    /// With `quit`, the app exits after this stop, or after the stop that
    /// already owns the recording.
    pub(crate) fn claim_stop(
        &self,
        expected: Option<&Arc<RecordingState>>,
        quit: bool,
    ) -> Result<StopTicket<'_>, StopOutcome> {
        let is_expected = |session: &Arc<RecordingState>| {
            expected.map_or(true, |expected| Arc::ptr_eq(session, expected))
        };
        let mut phase = self.phase();
        let session = match &mut *phase {
            Phase::Recording(session) if is_expected(session) => session.clone(),
            Phase::Stopping {
                session,
                quit: pending,
            } if is_expected(session) => {
                *pending |= quit;
                return Err(StopOutcome::AlreadyStopping);
            }
            _ => return Err(StopOutcome::NotActive),
        };
        *phase = Phase::Stopping { session, quit };
        Ok(StopTicket(self))
    }

    pub(crate) fn request_quit(&self) -> QuitRequest {
        match &mut *self.phase() {
            Phase::Idle => QuitRequest::ExitNow,
            Phase::Recording(session) => QuitRequest::Confirm(session.clone()),
            Phase::Stopping { quit, .. } => {
                *quit = true;
                QuitRequest::Deferred
            }
        }
    }

    /// The user refused to quit. This also withdraws a Quit that was deferred
    /// while the dialog was open.
    pub(crate) fn cancel_quit(&self) {
        if let Phase::Stopping { quit, .. } = &mut *self.phase() {
            *quit = false;
        }
    }
}

/// Exclusive ownership of one stop. The stop ends when the ticket drops. A drop
/// without `finish`, including during unwind, abandons any deferred Quit.
pub(crate) struct StopTicket<'a>(&'a Lifecycle);

impl StopTicket<'_> {
    /// End the stop. Returns true when a deferred Quit must exit now. A failed
    /// save keeps the app open so the user can see it.
    #[must_use]
    pub(crate) fn finish(self, saved: bool) -> bool {
        let ended = std::mem::replace(&mut *self.0.phase(), Phase::Idle);
        std::mem::forget(self);
        saved && matches!(ended, Phase::Stopping { quit: true, .. })
    }
}

impl Drop for StopTicket<'_> {
    fn drop(&mut self) {
        *self.0.phase() = Phase::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording() -> (Lifecycle, Arc<RecordingState>) {
        let lifecycle = Lifecycle::new();
        let session = begin(&lifecycle);
        (lifecycle, session)
    }

    fn begin(lifecycle: &Lifecycle) -> Arc<RecordingState> {
        let session = RecordingState::new();
        lifecycle.begin(session.clone()).unwrap();
        session
    }

    fn claim(lifecycle: &Lifecycle) -> StopTicket<'_> {
        lifecycle.claim_stop(None, false).ok().unwrap()
    }

    fn exits_now(lifecycle: &Lifecycle) -> bool {
        matches!(lifecycle.request_quit(), QuitRequest::ExitNow)
    }

    fn defers(lifecycle: &Lifecycle) -> bool {
        matches!(lifecycle.request_quit(), QuitRequest::Deferred)
    }

    #[test]
    fn concurrent_stops_have_one_owner_and_block_a_new_start() {
        let (lifecycle, session) = recording();
        assert!(lifecycle.is_live(&session));
        assert!(lifecycle.begin(RecordingState::new()).is_err());
        let start = std::sync::Barrier::new(8);
        let claims: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        lifecycle.claim_stop(None, false)
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect()
        });
        assert_eq!(claims.iter().filter(|claim| claim.is_ok()).count(), 1);
        assert!(claims
            .iter()
            .all(|claim| !matches!(claim, Err(StopOutcome::NotActive))));
        assert!(lifecycle.is_busy() && !lifecycle.is_live(&session));
        assert!(lifecycle.begin(RecordingState::new()).is_err());
        drop(claims);
        assert!(!lifecycle.is_busy());
        assert!(matches!(
            lifecycle.claim_stop(None, false),
            Err(StopOutcome::NotActive)
        ));
    }

    #[test]
    fn the_meeting_id_stays_set_until_the_stop_ends() {
        let (lifecycle, session) = recording();
        let id = Some(session.meeting_id().to_string());
        assert_eq!(lifecycle.meeting_id(), id);
        let ticket = claim(&lifecycle);
        assert_eq!(lifecycle.meeting_id(), id);
        assert!(!ticket.finish(true));
        assert_eq!(lifecycle.meeting_id(), None);
        assert_ne!(begin(&lifecycle).meeting_id(), session.meeting_id());
    }

    #[test]
    fn quit_during_a_stop_exits_only_after_a_successful_save() {
        for saved in [true, false] {
            let (lifecycle, _) = recording();
            let ticket = claim(&lifecycle);
            assert!(defers(&lifecycle));
            assert_eq!(ticket.finish(saved), saved);
            assert!(exits_now(&lifecycle));
            begin(&lifecycle);
            assert!(!claim(&lifecycle).finish(true), "the old Quit is gone");
        }
    }

    #[test]
    fn a_failed_stop_abandons_its_quit() {
        let (lifecycle, _) = recording();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ticket = claim(&lifecycle);
            assert!(defers(&lifecycle));
            panic!("stop failed");
        }));
        assert!(result.is_err());
        begin(&lifecycle);
        assert!(!claim(&lifecycle).finish(true), "the old Quit is gone");
    }

    #[test]
    fn cancel_withdraws_a_quit_that_was_deferred_behind_the_dialog() {
        let (lifecycle, _) = recording();
        let ticket = claim(&lifecycle);
        assert!(defers(&lifecycle));
        lifecycle.cancel_quit();
        assert!(!ticket.finish(true));
    }

    #[test]
    fn a_live_recording_needs_confirmation() {
        let (lifecycle, live) = recording();
        let QuitRequest::Confirm(session) = lifecycle.request_quit() else {
            panic!("a live recording must ask the user");
        };
        assert!(Arc::ptr_eq(&session, &live));
        // The user cancels: the later ordinary stop must not exit.
        assert!(!claim(&lifecycle).finish(true));
    }

    #[test]
    fn a_stop_for_one_session_acts_only_on_that_session() {
        let (lifecycle, old) = recording();
        let ticket = claim(&lifecycle);
        // A confirmed dialog joins the stop that already owns its recording.
        assert!(matches!(
            lifecycle.claim_stop(Some(&old), true),
            Err(StopOutcome::AlreadyStopping)
        ));
        assert!(ticket.finish(true));

        let live = begin(&lifecycle);
        assert!(matches!(
            lifecycle.claim_stop(Some(&old), true),
            Err(StopOutcome::NotActive)
        ));
        assert!(lifecycle.is_live(&live), "the later recording is untouched");
        let ticket = lifecycle.claim_stop(Some(&live), true).ok().unwrap();
        assert!(matches!(
            lifecycle.claim_stop(Some(&old), true),
            Err(StopOutcome::NotActive)
        ));
        assert!(ticket.finish(true));
    }
}
