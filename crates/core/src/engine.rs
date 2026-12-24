//! The state machine behind a dictation. It is told what happened and answers with what to do,
//! so every sequence of events can be tested without a microphone, a network or a window.

use std::collections::VecDeque;

use whisperer_audio::UtteranceId;
use whisperer_platform::hotkeys::{Action, HotkeyEvent};
use whisperer_platform::{Phase, Sound};
use whisperer_transcription::TranscriptEvent;

use crate::inserter::{InsertCommand, InsertOutcome};

#[derive(Debug)]
pub enum Event {
    Hotkey(HotkeyEvent),
    /// The microphone delivers audio.
    CaptureStarted(UtteranceId),
    /// The recording ended, because it was stopped or by itself.
    CaptureEnded(UtteranceId),
    CaptureFailed(UtteranceId, String),
    Transcript(UtteranceId, TranscriptEvent),
    Inserted(UtteranceId, InsertOutcome),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// Open the microphone and start transcribing.
    Start(UtteranceId),
    StopCapture(UtteranceId),
    /// Stop recording and transcribing and forget about both.
    Abandon(UtteranceId),
    Insert(InsertCommand),
    /// Whether the keys that only work during a dictation should.
    SetDictating(bool),
    Play(Sound),
}

/// What started a dictation, and so what ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Hold,
    HoldThenEnter,
    Press,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Opening(Trigger),
    Recording(Trigger),
    /// Waiting for the final transcript.
    Finishing,
    /// The transcript was handed to the inserter.
    Inserting,
}

#[derive(Debug)]
struct Utterance {
    id: UtteranceId,
    stage: Stage,
    press_enter: bool,
    finalized: String,
    provisional: String,
}

impl Utterance {
    fn trigger(&self) -> Option<Trigger> {
        match self.stage {
            Stage::Opening(trigger) | Stage::Recording(trigger) => Some(trigger),
            Stage::Finishing | Stage::Inserting => None,
        }
    }
}

/// Dictations can overlap: the next one may start while the previous one is being finished. They
/// are inserted in order.
#[derive(Debug, Default)]
pub struct Engine {
    last_id: u64,
    /// Oldest first. Only the last one can be recording.
    utterances: VecDeque<Utterance>,
    /// How the most recent dictation ended.
    result: Phase,
    last_error: Option<String>,
    last_transcript: String,
}

impl Engine {
    pub fn phase(&self) -> Phase {
        match self.utterances.back().map(|utterance| utterance.stage) {
            None => self.result,
            Some(Stage::Opening(_)) => Phase::Opening,
            Some(Stage::Recording(_)) => Phase::Listening,
            Some(Stage::Finishing | Stage::Inserting) => Phase::Transcribing,
        }
    }

    /// The finalized and the provisional text of the dictation the user is looking at.
    pub fn text(&self) -> (&str, &str) {
        self.utterances.back().map_or(("", ""), |u| (&u.finalized, &u.provisional))
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn last_transcript(&self) -> &str {
        &self.last_transcript
    }

    /// Reports a problem outside of any dictation.
    pub fn set_error(&mut self, error: Option<String>) {
        self.last_error = error;
    }

    /// A dictation could not even begin.
    pub fn refuse(&mut self, error: String) -> Vec<Effect> {
        self.last_error = Some(error);
        self.result = Phase::Failed;
        vec![Effect::Play(Sound::Failed)]
    }

    /// Whether this event would start a dictation.
    pub fn would_start(&self, event: HotkeyEvent) -> bool {
        let starts = matches!(
            event,
            HotkeyEvent::Pressed(
                Action::Hold | Action::HoldThenEnter | Action::Toggle | Action::Start
            )
        );
        starts && self.recording().is_none()
    }

    pub fn handle(&mut self, event: Event) -> Vec<Effect> {
        let mut effects = Vec::new();
        let was_active = !self.utterances.is_empty();
        self.dispatch(event, &mut effects);
        let is_active = !self.utterances.is_empty();
        if was_active != is_active {
            effects.push(Effect::SetDictating(is_active));
        }
        effects
    }

    fn dispatch(&mut self, event: Event, effects: &mut Vec<Effect>) {
        match event {
            Event::Hotkey(event) => self.hotkey(event, effects),
            Event::CaptureStarted(id) => {
                if let Some(utterance) = self.get(id)
                    && let Stage::Opening(trigger) = utterance.stage
                {
                    utterance.stage = Stage::Recording(trigger);
                    effects.push(Effect::Play(Sound::Started));
                }
            }
            Event::CaptureEnded(id) => {
                // Usually it was stopped here and there is nothing left to do.
                if self.recording().is_some_and(|utterance| utterance.id == id) {
                    self.finish_recording(false, effects);
                }
            }
            Event::CaptureFailed(id, error) => self.fail(id, error, effects),
            Event::Transcript(id, event) => self.transcript(id, event, effects),
            Event::Inserted(id, outcome) => self.inserted(id, outcome, effects),
        }
    }

    fn hotkey(&mut self, event: HotkeyEvent, effects: &mut Vec<Effect>) {
        let trigger = self.recording().and_then(|utterance| utterance.trigger());
        match (event, trigger) {
            (HotkeyEvent::Pressed(Action::Hold), None) => self.start(Trigger::Hold, effects),
            (HotkeyEvent::Pressed(Action::HoldThenEnter), None) => {
                self.start(Trigger::HoldThenEnter, effects);
            }
            (HotkeyEvent::Pressed(Action::Toggle | Action::Start), None) => {
                self.start(Trigger::Press, effects);
            }
            (HotkeyEvent::Pressed(Action::Toggle | Action::Stop), Some(_))
            | (HotkeyEvent::Released(Action::Hold), Some(Trigger::Hold)) => {
                self.stop(false, effects);
            }
            (HotkeyEvent::Pressed(Action::HoldThenEnter | Action::StopThenEnter), Some(_))
            | (HotkeyEvent::Released(Action::HoldThenEnter), Some(Trigger::HoldThenEnter)) => {
                self.stop(true, effects);
            }
            (HotkeyEvent::Cancel, _) => self.cancel(effects),
            (HotkeyEvent::SelectAll, _) => {
                if let Some(utterance) = self.utterances.back() {
                    effects.push(Effect::Insert(InsertCommand::SelectAll(utterance.id)));
                }
            }
            (HotkeyEvent::EnterTyped, _) => {
                if let Some(utterance) = self.utterances.back() {
                    effects.push(Effect::Insert(InsertCommand::NewMessage(utterance.id)));
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, trigger: Trigger, effects: &mut Vec<Effect>) {
        self.last_id += 1;
        let id = UtteranceId(self.last_id);
        self.utterances.push_back(Utterance {
            id,
            stage: Stage::Opening(trigger),
            press_enter: false,
            finalized: String::new(),
            provisional: String::new(),
        });
        self.result = Phase::Idle;
        effects.push(Effect::Start(id));
        effects.push(Effect::Insert(InsertCommand::Begin(id)));
    }

    fn stop(&mut self, press_enter: bool, effects: &mut Vec<Effect>) {
        if let Some(utterance) = self.recording() {
            effects.push(Effect::StopCapture(utterance.id));
            self.finish_recording(press_enter, effects);
        }
    }

    fn finish_recording(&mut self, press_enter: bool, effects: &mut Vec<Effect>) {
        if let Some(utterance) = self.utterances.back_mut().filter(|u| u.trigger().is_some()) {
            if matches!(utterance.stage, Stage::Recording(_)) {
                effects.push(Effect::Play(Sound::Stopped));
            }
            utterance.stage = Stage::Finishing;
            utterance.press_enter = press_enter;
            effects.push(Effect::Insert(InsertCommand::Stopped(utterance.id)));
        }
    }

    fn cancel(&mut self, effects: &mut Vec<Effect>) {
        if self.utterances.is_empty() {
            return;
        }
        for utterance in self.utterances.drain(..) {
            effects.push(Effect::Abandon(utterance.id));
            effects.push(Effect::Insert(InsertCommand::Abandon(utterance.id)));
        }
        self.result = Phase::Idle;
        effects.push(Effect::Play(Sound::Stopped));
    }

    fn transcript(&mut self, id: UtteranceId, event: TranscriptEvent, effects: &mut Vec<Effect>) {
        // Anything about a dictation that is over is late, and must not do anything.
        let Some(utterance) = self.get(id).filter(|u| u.stage != Stage::Inserting) else { return };
        match event {
            TranscriptEvent::Delta(text) => {
                utterance.finalized.push_str(&text);
                // It was a guess about what follows the old finalized text.
                utterance.provisional.clear();
                let finalized = utterance.finalized.clone();
                effects.push(Effect::Insert(InsertCommand::Progress { id, finalized }));
            }
            TranscriptEvent::Intermediate(text) => utterance.provisional = text,
            TranscriptEvent::Restarted => {
                utterance.finalized.clear();
                utterance.provisional.clear();
            }
            TranscriptEvent::Completed { transcript, .. } => {
                utterance.stage = Stage::Inserting;
                utterance.finalized.clone_from(&transcript);
                utterance.provisional.clear();
                let press_enter = utterance.press_enter;
                if !transcript.trim().is_empty() {
                    self.last_transcript = transcript.trim().to_owned();
                }
                effects.push(Effect::Insert(InsertCommand::Finish { id, transcript, press_enter }));
            }
            TranscriptEvent::Failed(error) => self.fail(id, error.to_string(), effects),
        }
    }

    fn fail(&mut self, id: UtteranceId, error: String, effects: &mut Vec<Effect>) {
        let Some(index) = self.utterances.iter().position(|utterance| utterance.id == id) else {
            return;
        };
        let utterance = self.utterances.remove(index).expect("the index was just found");
        // What was understood until then can still be copied from the menu.
        if !utterance.finalized.trim().is_empty() {
            self.last_transcript = utterance.finalized.trim().to_owned();
        }
        effects.push(Effect::Abandon(id));
        effects.push(Effect::Insert(InsertCommand::Abandon(id)));
        self.result = Phase::Failed;
        self.last_error = Some(error);
        effects.push(Effect::Play(Sound::Failed));
    }

    fn inserted(&mut self, id: UtteranceId, outcome: InsertOutcome, effects: &mut Vec<Effect>) {
        let Some(index) = self.utterances.iter().position(|utterance| utterance.id == id) else {
            return;
        };
        self.utterances.remove(index);
        self.result = match outcome {
            InsertOutcome::Inserted => {
                self.last_error = None;
                Phase::Done
            }
            InsertOutcome::Nothing => {
                self.last_error = None;
                Phase::Idle
            }
            InsertOutcome::Copied => Phase::Copied,
            InsertOutcome::Failed(error) => {
                self.last_error = Some(error);
                effects.push(Effect::Play(Sound::Failed));
                Phase::Failed
            }
        };
    }

    fn recording(&self) -> Option<&Utterance> {
        self.utterances.back().filter(|utterance| utterance.trigger().is_some())
    }

    fn get(&mut self, id: UtteranceId) -> Option<&mut Utterance> {
        self.utterances.iter_mut().find(|utterance| utterance.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use whisperer_transcription::{Timings, TranscribeError};

    const ONE: UtteranceId = UtteranceId(1);
    const TWO: UtteranceId = UtteranceId(2);

    fn press(action: Action) -> Event {
        Event::Hotkey(HotkeyEvent::Pressed(action))
    }

    fn release(action: Action) -> Event {
        Event::Hotkey(HotkeyEvent::Released(action))
    }

    fn completed(id: UtteranceId, text: &str) -> Event {
        let timings = Timings::default();
        Event::Transcript(id, TranscriptEvent::Completed { transcript: text.into(), timings })
    }

    fn delta(id: UtteranceId, text: &str) -> Event {
        Event::Transcript(id, TranscriptEvent::Delta(text.into()))
    }

    fn finish(id: UtteranceId, text: &str, press_enter: bool) -> Effect {
        Effect::Insert(InsertCommand::Finish { id, transcript: text.into(), press_enter })
    }

    #[test]
    fn hold_to_talk_from_start_to_end() {
        let mut engine = Engine::default();
        assert_eq!(
            engine.handle(press(Action::Hold)),
            [
                Effect::Start(ONE),
                Effect::Insert(InsertCommand::Begin(ONE)),
                Effect::SetDictating(true)
            ]
        );
        assert_eq!(engine.phase(), Phase::Opening);
        engine.handle(Event::CaptureStarted(ONE));
        assert_eq!(engine.phase(), Phase::Listening);
        engine.handle(delta(ONE, "Hello"));
        engine.handle(Event::Transcript(ONE, TranscriptEvent::Intermediate(" wor".into())));
        assert_eq!(engine.text(), ("Hello", " wor"));
        assert_eq!(
            engine.handle(release(Action::Hold)),
            [
                Effect::StopCapture(ONE),
                Effect::Play(Sound::Stopped),
                Effect::Insert(InsertCommand::Stopped(ONE))
            ]
        );
        assert_eq!(engine.phase(), Phase::Transcribing);
        assert_eq!(engine.handle(Event::CaptureEnded(ONE)), []);
        assert_eq!(
            engine.handle(completed(ONE, "Hello world.")),
            [finish(ONE, "Hello world.", false)]
        );
        assert_eq!(
            engine.handle(Event::Inserted(ONE, InsertOutcome::Inserted)),
            [Effect::SetDictating(false)]
        );
        assert_eq!(engine.phase(), Phase::Done);
        assert_eq!(engine.last_transcript(), "Hello world.");
    }

    #[test]
    fn a_transcript_is_inserted_at_most_once() {
        let mut engine = Engine::default();
        engine.handle(press(Action::Toggle));
        engine.handle(press(Action::Toggle));
        assert_eq!(engine.handle(completed(ONE, "Once.")).len(), 1);
        assert_eq!(engine.handle(completed(ONE, "Once.")), []);
        assert_eq!(engine.handle(delta(ONE, "Once.")), []);
        engine.handle(Event::Inserted(ONE, InsertOutcome::Inserted));
        assert_eq!(engine.handle(completed(ONE, "Once.")), []);
    }

    #[test]
    fn hold_then_enter_presses_enter_and_ends_a_toggled_dictation() {
        let mut engine = Engine::default();
        engine.handle(press(Action::HoldThenEnter));
        engine.handle(release(Action::HoldThenEnter));
        assert_eq!(engine.handle(completed(ONE, "a")), [finish(ONE, "a", true)]);

        engine.handle(press(Action::Toggle));
        // The release of whatever ended the previous dictation is no reason to stop this one.
        assert_eq!(engine.handle(release(Action::HoldThenEnter)), []);
        assert_eq!(engine.handle(release(Action::Hold)), []);
        engine.handle(press(Action::HoldThenEnter));
        assert_eq!(engine.handle(completed(TWO, "b")), [finish(TWO, "b", true)]);
    }

    #[test]
    fn the_next_dictation_can_start_while_the_last_one_finishes() {
        let mut engine = Engine::default();
        engine.handle(press(Action::Hold));
        engine.handle(release(Action::Hold));
        assert!(engine.would_start(HotkeyEvent::Pressed(Action::Hold)));
        engine.handle(press(Action::Hold));
        assert!(!engine.would_start(HotkeyEvent::Pressed(Action::Hold)));
        engine.handle(Event::CaptureStarted(TWO));
        assert_eq!(engine.handle(completed(ONE, "first")), [finish(ONE, "first", false)]);
        // Still dictating, so nothing is switched off.
        assert_eq!(engine.handle(Event::Inserted(ONE, InsertOutcome::Inserted)), []);
        assert_eq!(engine.phase(), Phase::Listening);
    }

    #[test]
    fn failure_stops_everything_and_the_held_key_is_forgotten() {
        let mut engine = Engine::default();
        engine.handle(press(Action::Hold));
        engine.handle(delta(ONE, "Half a"));
        let error = TranscribeError::Service("boom".into());
        assert_eq!(
            engine.handle(Event::Transcript(ONE, TranscriptEvent::Failed(error))),
            [
                Effect::Abandon(ONE),
                Effect::Insert(InsertCommand::Abandon(ONE)),
                Effect::Play(Sound::Failed),
                Effect::SetDictating(false)
            ]
        );
        assert_eq!(engine.phase(), Phase::Failed);
        assert_eq!(engine.last_error(), Some("service error: boom"));
        assert_eq!(engine.last_transcript(), "Half a");
        assert_eq!(engine.handle(release(Action::Hold)), []);
        assert_eq!(engine.handle(completed(ONE, "late")), []);
    }

    #[test]
    fn cancel_drops_all_dictations() {
        let mut engine = Engine::default();
        engine.handle(press(Action::Hold));
        engine.handle(release(Action::Hold));
        engine.handle(press(Action::Hold));
        let effects = engine.handle(Event::Hotkey(HotkeyEvent::Cancel));
        assert!(effects.contains(&Effect::Abandon(ONE)) && effects.contains(&Effect::Abandon(TWO)));
        assert_eq!(engine.phase(), Phase::Idle);
        assert_eq!(engine.handle(completed(ONE, "late")), []);
    }

    #[test]
    fn a_recording_that_ends_by_itself_is_still_transcribed() {
        let mut engine = Engine::default();
        engine.handle(press(Action::Toggle));
        engine.handle(Event::CaptureStarted(ONE));
        let effects = engine.handle(Event::CaptureEnded(ONE));
        assert!(effects.contains(&Effect::Insert(InsertCommand::Stopped(ONE))));
        assert_eq!(engine.phase(), Phase::Transcribing);
    }

    #[test]
    fn a_restarted_transcription_starts_over() {
        let mut engine = Engine::default();
        engine.handle(press(Action::Hold));
        engine.handle(delta(ONE, "One two"));
        engine.handle(Event::Transcript(ONE, TranscriptEvent::Restarted));
        let effects = engine.handle(delta(ONE, "One"));
        let finalized = "One".to_owned();
        assert_eq!(effects, [Effect::Insert(InsertCommand::Progress { id: ONE, finalized })]);
    }
}
