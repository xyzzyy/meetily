//! The one owner of "is a recording running, and may the app exit?".
//!
//! Every transition and its exit decision happen under one lock. A deferred
//! Quit exists only while no recording is live, so it cannot carry over to a
//! later recording.

use std::sync::{Arc, Mutex, MutexGuard};

use super::{recording_commands::StopOutcome, RecordingState};

pub(crate) static LIFECYCLE: Lifecycle = Lifecycle::new();

enum Phase {
    /// `quit` waits for the pending saves.
    Idle {
        quit: bool,
    },
    Recording(Arc<RecordingState>),
    /// `quit` waits for this stop, then for the pending saves.
    Stopping {
        session: Arc<RecordingState>,
        quit: bool,
    },
}

struct State {
    phase: Phase,
    /// Stops whose meeting the webview has not saved yet.
    pending_saves: Vec<String>,
}

impl State {
    /// The only exit decision. A deferred Quit is consumed when it is due.
    fn take_exit(&mut self) -> bool {
        let exit =
            self.pending_saves.is_empty() && matches!(self.phase, Phase::Idle { quit: true });
        if exit {
            self.phase = Phase::Idle { quit: false };
        }
        exit
    }

    /// Remove a save. A failed save keeps the app open so the user can see it.
    /// Returns false when the save was already released.
    fn release_save(&mut self, token: &str, saved: bool) -> bool {
        let Some(index) = self
            .pending_saves
            .iter()
            .position(|pending| pending == token)
        else {
            return false;
        };
        self.pending_saves.remove(index);
        if let (false, Phase::Idle { quit } | Phase::Stopping { quit, .. }) =
            (saved, &mut self.phase)
        {
            *quit = false;
        }
        true
    }
}

/// What a Quit request must do now.
pub(crate) enum QuitRequest {
    ExitNow,
    /// Ask the user about this recording.
    Confirm(Arc<RecordingState>),
    /// The app exits after the running stop and all pending saves succeed.
    Deferred,
}

pub(crate) struct Lifecycle(Mutex<State>);

impl Lifecycle {
    const fn new() -> Self {
        Self(Mutex::new(State {
            phase: Phase::Idle { quit: false },
            pending_saves: Vec::new(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// True from the start of a recording until its stop ends.
    pub(crate) fn is_busy(&self) -> bool {
        !matches!(self.state().phase, Phase::Idle { .. })
    }

    /// True while this session records and no stop owns it.
    pub(crate) fn is_live(&self, session: &Arc<RecordingState>) -> bool {
        matches!(&self.state().phase, Phase::Recording(live) if Arc::ptr_eq(live, session))
    }

    pub(crate) fn begin(&self, session: Arc<RecordingState>) -> Result<(), String> {
        let mut state = self.state();
        if !matches!(state.phase, Phase::Idle { .. }) {
            return Err("Recording already in progress".to_string());
        }
        state.phase = Phase::Recording(session);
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
        let mut state = self.state();
        let session = match &mut state.phase {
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
        let save_token = uuid::Uuid::new_v4().to_string();
        state.phase = Phase::Stopping { session, quit };
        state.pending_saves.push(save_token.clone());
        Ok(StopTicket {
            lifecycle: self,
            save_token,
            finished: false,
        })
    }

    pub(crate) fn request_quit(&self) -> QuitRequest {
        let mut state = self.state();
        match &mut state.phase {
            Phase::Recording(session) => return QuitRequest::Confirm(session.clone()),
            Phase::Idle { quit } | Phase::Stopping { quit, .. } => *quit = true,
        }
        if state.take_exit() {
            QuitRequest::ExitNow
        } else {
            QuitRequest::Deferred
        }
    }

    /// The user refused to quit. This also withdraws a Quit that was deferred
    /// while the dialog was open.
    pub(crate) fn cancel_quit(&self) {
        if let Phase::Idle { quit } | Phase::Stopping { quit, .. } = &mut self.state().phase {
            *quit = false;
        }
    }

    /// The webview finished the save of one stop. Returns true when a deferred
    /// Quit must exit now.
    #[must_use]
    pub(crate) fn complete_save(&self, token: &str, saved: bool) -> bool {
        let mut state = self.state();
        state.release_save(token, saved) && state.take_exit()
    }
}

/// Exclusive ownership of one stop. Dropping it without `finish`, including
/// during unwind, means that the stop failed: its save and any deferred Quit
/// are abandoned.
pub(crate) struct StopTicket<'a> {
    lifecycle: &'a Lifecycle,
    save_token: String,
    finished: bool,
}

impl StopTicket<'_> {
    /// The webview releases this token with `complete_save`, before or after
    /// `finish`.
    pub(crate) fn save_token(&self) -> &str {
        &self.save_token
    }

    /// End a successful stop. Returns true when a deferred Quit must exit now.
    #[must_use]
    pub(crate) fn finish(mut self) -> bool {
        self.finished = true;
        let mut state = self.lifecycle.state();
        let quit = matches!(state.phase, Phase::Stopping { quit: true, .. });
        state.phase = Phase::Idle { quit };
        state.take_exit()
    }
}

impl Drop for StopTicket<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let mut state = self.lifecycle.state();
            state.release_save(&self.save_token, false);
            state.phase = Phase::Idle { quit: false };
        }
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

    /// Stop the live recording and return the token of its pending save.
    fn stop(lifecycle: &Lifecycle) -> String {
        let ticket = claim(lifecycle);
        let token = ticket.save_token().to_string();
        assert!(!ticket.finish(), "a pending save must hold the exit");
        token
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
    fn quit_during_a_stop_exits_after_its_save_in_either_order() {
        for save_first in [true, false] {
            let (lifecycle, _) = recording();
            let ticket = claim(&lifecycle);
            let token = ticket.save_token().to_string();
            assert!(defers(&lifecycle));
            if save_first {
                assert!(!lifecycle.complete_save(&token, true));
                assert!(ticket.finish());
            } else {
                assert!(!ticket.finish());
                assert!(lifecycle.complete_save(&token, true));
            }
            assert!(
                !lifecycle.complete_save(&token, true),
                "the exit is due once"
            );
            assert!(exits_now(&lifecycle));
        }
    }

    #[test]
    fn quit_waits_for_every_save_and_a_failed_save_abandons_it() {
        for saved in [true, false] {
            let (lifecycle, _) = recording();
            let first = stop(&lifecycle);
            begin(&lifecycle);
            let second = stop(&lifecycle);
            assert!(defers(&lifecycle));
            assert!(!lifecycle.complete_save(&first, saved));
            assert_eq!(lifecycle.complete_save(&second, true), saved);
            assert!(exits_now(&lifecycle));
        }
    }

    #[test]
    fn a_failed_stop_releases_its_save_and_its_quit() {
        let (lifecycle, _) = recording();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ticket = claim(&lifecycle);
            assert!(defers(&lifecycle));
            panic!("stop failed");
        }));
        assert!(result.is_err());
        begin(&lifecycle);
        let token = stop(&lifecycle);
        assert!(
            !lifecycle.complete_save(&token, true),
            "the old Quit is gone"
        );
        assert!(exits_now(&lifecycle));
    }

    #[test]
    fn cancel_withdraws_a_quit_that_was_deferred_behind_the_dialog() {
        let (lifecycle, _) = recording();
        let ticket = claim(&lifecycle);
        let token = ticket.save_token().to_string();
        assert!(defers(&lifecycle));
        lifecycle.cancel_quit();
        assert!(!ticket.finish());
        assert!(!lifecycle.complete_save(&token, true));

        begin(&lifecycle);
        let pending = stop(&lifecycle);
        assert!(defers(&lifecycle));
        lifecycle.cancel_quit();
        assert!(!lifecycle.complete_save(&pending, true));
    }

    #[test]
    fn a_later_recording_drops_a_quit_that_waits_for_an_old_save() {
        let (lifecycle, _) = recording();
        let old = stop(&lifecycle);
        assert!(defers(&lifecycle));
        let live = begin(&lifecycle);
        assert!(!lifecycle.complete_save(&old, true));
        assert!(lifecycle.is_live(&live));
        let token = stop(&lifecycle);
        assert!(!lifecycle.complete_save(&token, true));
    }

    #[test]
    fn a_live_recording_needs_confirmation_even_with_a_pending_save() {
        let (lifecycle, _) = recording();
        let old = stop(&lifecycle);
        let live = begin(&lifecycle);
        let QuitRequest::Confirm(session) = lifecycle.request_quit() else {
            panic!("a live recording must ask the user");
        };
        assert!(Arc::ptr_eq(&session, &live));
        // The user cancels: the later ordinary stop must not exit.
        let token = stop(&lifecycle);
        assert!(!lifecycle.complete_save(&old, true));
        assert!(!lifecycle.complete_save(&token, true));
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
        let token = ticket.save_token().to_string();
        assert!(!ticket.finish());
        assert!(lifecycle.complete_save(&token, true));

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
        assert!(!lifecycle.complete_save(ticket.save_token(), true));
        assert!(ticket.finish());
    }
}
