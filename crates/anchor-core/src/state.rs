//! Pure job lifecycle transition rules (plan 4.2). All actor state changes pass through
//! [`transition`], which makes illegal transitions explicit and independently testable.

use crate::{FailKind, JobState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Event {
    Start,
    ProbeSucceeded,
    PauseRequested,
    Checkpointed,
    ResumeRequested,
    SourceChanged,
    RefreshValidated,
    Published,
    Fail(FailKind),
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Effect {
    Probe,
    StartWorkers,
    StopWorkers,
    Checkpoint,
    Publish,
    Persist,
}

/// Returns the next state and the side effects the owning actor must perform.
/// Unsupported commands are rejected without changing state by returning `None`.
#[allow(dead_code)]
pub(crate) fn transition(state: JobState, event: Event) -> Option<(JobState, Vec<Effect>)> {
    use Effect as E;
    use Event as V;
    use JobState as S;

    let result = match (state, event) {
        (S::Queued, V::Start) => (S::Probing, vec![E::Probe, E::Persist]),
        (S::Probing, V::ProbeSucceeded) => (S::Downloading, vec![E::StartWorkers, E::Persist]),
        (S::Downloading, V::PauseRequested) => (S::Pausing, vec![E::StopWorkers]),
        (S::Pausing, V::Checkpointed) => (S::Paused, vec![E::Checkpoint, E::Persist]),
        (S::Paused, V::ResumeRequested) => (S::Probing, vec![E::Probe]),
        (S::Downloading, V::SourceChanged) | (S::Paused, V::SourceChanged) => (
            S::Failed(FailKind::SourceChanged),
            vec![E::StopWorkers, E::Checkpoint, E::Persist],
        ),
        (S::Failed(_), V::RefreshValidated) => (S::Downloading, vec![E::StartWorkers, E::Persist]),
        (S::Paused, V::RefreshValidated) => (S::Paused, vec![E::Persist]),
        (S::Downloading, V::RefreshValidated) => (
            S::Downloading,
            vec![E::StopWorkers, E::Persist, E::StartWorkers],
        ),
        (S::Downloading, V::Published) => (S::Completed, vec![E::Publish, E::Persist]),
        (S::Probing, V::Fail(k))
        | (S::Downloading, V::Fail(k))
        | (S::Pausing, V::Fail(k))
        | (S::Paused, V::Fail(k)) => (
            S::Failed(k),
            vec![E::StopWorkers, E::Checkpoint, E::Persist],
        ),
        (S::Queued, V::Cancel)
        | (S::Probing, V::Cancel)
        | (S::Downloading, V::Cancel)
        | (S::Pausing, V::Cancel)
        | (S::Paused, V::Cancel)
        | (S::Failed(_), V::Cancel) => (S::Cancelled, vec![E::StopWorkers, E::Persist]),
        // Terminal and idempotent user commands are successful no-ops (R7 contract).
        (S::Completed | S::Cancelled, V::Cancel | V::PauseRequested | V::ResumeRequested) => {
            return Some((state, Vec::new()));
        }
        (S::Downloading, V::ResumeRequested)
        | (S::Paused, V::PauseRequested)
        | (S::Queued, V::PauseRequested)
        | (S::Probing, V::PauseRequested)
        | (S::Pausing, V::PauseRequested)
        | (S::Downloading, V::Start)
        | (S::Paused, V::Start) => return Some((state, Vec::new())),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_is_not_visible_until_checkpoint_event() {
        let (state, effects) = transition(JobState::Downloading, Event::PauseRequested).unwrap();
        assert_eq!(state, JobState::Pausing);
        assert_eq!(effects, vec![Effect::StopWorkers]);
        let (state, effects) = transition(state, Event::Checkpointed).unwrap();
        assert_eq!(state, JobState::Paused);
        assert_eq!(effects, vec![Effect::Checkpoint, Effect::Persist]);
    }

    #[test]
    fn terminal_job_commands_are_successful_noops() {
        for state in [JobState::Completed, JobState::Cancelled] {
            for event in [Event::PauseRequested, Event::ResumeRequested, Event::Cancel] {
                assert_eq!(transition(state, event), Some((state, Vec::new())));
            }
        }
    }

    #[test]
    fn illegal_transitions_are_rejected() {
        assert_eq!(transition(JobState::Completed, Event::Start), None);
        assert_eq!(transition(JobState::Queued, Event::Published), None);
        assert_eq!(
            transition(JobState::Verifying, Event::ResumeRequested),
            None
        );
    }
}
