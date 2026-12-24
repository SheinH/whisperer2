//! Puts transcripts into the focused app.
//!
//! Runs on its own thread, because key events have to be paced and calls into other apps may
//! block. Commands are carried out in order.

use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use whisperer_audio::UtteranceId;
use whisperer_platform::{
    Desktop, DesktopResult, FocusedApp, InsertionMethod, MAX_UNITS_PER_EVENT,
};

use crate::config::Insertion;

/// Between typed key events. Without it, apps can lose keys that arrive back to back.
const TYPING_PAUSE: Duration = Duration::from_millis(2);
/// Lets the app take in the text before Enter arrives.
const ENTER_PAUSE: Duration = Duration::from_millis(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertCommand {
    Begin(UtteranceId),
    /// All finalized text so far.
    Progress {
        id: UtteranceId,
        finalized: String,
    },
    /// The user pressed Enter: the words that follow start a new message.
    NewMessage(UtteranceId),
    /// Select everything in the text field, so that the words that follow replace it.
    SelectAll(UtteranceId),
    /// The user stopped talking, with the focus where they want the text.
    Stopped(UtteranceId),
    Finish {
        id: UtteranceId,
        transcript: String,
        press_enter: bool,
    },
    Abandon(UtteranceId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertOutcome {
    Inserted,
    /// There was no text.
    Nothing,
    /// It wasn't safe to insert, so the text is on the clipboard.
    Copied,
    Failed(String),
}

/// The result of a `Finish`, and when the last key event was sent.
pub struct InsertionReport {
    pub id: UtteranceId,
    pub outcome: InsertOutcome,
    pub dispatched: Instant,
}

enum Message {
    Configure(Insertion),
    Command(InsertCommand),
}

/// Controls the insertion thread. Dropping it ends the thread, after restoring the clipboard.
pub struct Inserter {
    messages: Option<Sender<Message>>,
    thread: Option<JoinHandle<()>>,
    abandoned: Arc<AtomicU64>,
}

impl Inserter {
    /// `report` is called on the insertion thread.
    pub fn spawn<D: Desktop + 'static>(
        desktop: D,
        report: impl Fn(InsertionReport) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (messages, receiver) = mpsc::channel();
        let abandoned = Arc::new(AtomicU64::new(0));
        let worker = Worker::new(desktop, Arc::clone(&abandoned));
        let thread = thread::Builder::new()
            .name("insertion".into())
            .spawn(move || worker.run(&receiver, report))?;
        Ok(Self { messages: Some(messages), thread: Some(thread), abandoned })
    }

    pub fn configure(&self, settings: Insertion) {
        self.send(Message::Configure(settings));
    }

    pub fn send_command(&self, command: InsertCommand) {
        if let InsertCommand::Abandon(id) = command {
            // Reaches the thread even while it is typing.
            self.abandoned.fetch_max(id.0, Ordering::Relaxed);
        }
        self.send(Message::Command(command));
    }

    fn send(&self, message: Message) {
        if let Some(messages) = &self.messages {
            // Fails only if the thread panicked, which the panic hook has reported.
            let _ = messages.send(message);
        }
    }
}

impl Drop for Inserter {
    fn drop(&mut self) {
        self.messages = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Job {
    id: UtteranceId,
    method: InsertionMethod,
    /// Where the text belongs. `None` if the system wouldn't say.
    target: Option<FocusedApp>,
    /// The part of the transcript that was typed already.
    typed: String,
    skip_space: bool,
}

/// The user's clipboard while our text is in its place.
struct Borrowed<C> {
    contents: C,
    /// The clipboard's version with our text on it. Any other means that someone else wrote to
    /// it since, and it is no longer ours to restore.
    version: u64,
    restore_at: Instant,
}

struct Worker<D: Desktop> {
    desktop: D,
    settings: Insertion,
    jobs: Vec<Job>,
    borrowed: Option<Borrowed<D::Clipboard>>,
    /// The clipboard, saved ahead of time so that pasting is immediate, and its version then.
    prepared: Option<(u64, D::Clipboard)>,
    abandoned: Arc<AtomicU64>,
}

impl<D: Desktop> Worker<D> {
    fn new(desktop: D, abandoned: Arc<AtomicU64>) -> Self {
        Self {
            desktop,
            settings: Insertion::default(),
            jobs: Vec::new(),
            borrowed: None,
            prepared: None,
            abandoned,
        }
    }

    fn run(mut self, messages: &Receiver<Message>, report: impl Fn(InsertionReport)) {
        loop {
            let message = match &self.borrowed {
                None => messages.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(borrowed) => {
                    let wait = borrowed.restore_at.saturating_duration_since(Instant::now());
                    messages.recv_timeout(wait)
                }
            };
            match message {
                Ok(Message::Configure(settings)) => self.settings = settings,
                Ok(Message::Command(command)) => {
                    if let Some(result) = self.handle(command) {
                        report(result);
                    }
                }
                Err(RecvTimeoutError::Timeout) => self.restore_clipboard(),
                Err(RecvTimeoutError::Disconnected) => {
                    if let Some(borrowed) = &self.borrowed {
                        thread::sleep(
                            borrowed.restore_at.saturating_duration_since(Instant::now()),
                        );
                    }
                    self.restore_clipboard();
                    return;
                }
            }
        }
    }

    fn handle(&mut self, command: InsertCommand) -> Option<InsertionReport> {
        match command {
            InsertCommand::Begin(id) => {
                let target = self.desktop.focused_app();
                let method = self.settings.method_for(target.as_ref().map(|app| app.id.as_str()));
                tracing::debug!(%id, ?method, app = ?target.as_ref().map(|app| &app.id), "target");
                self.jobs.push(Job { id, method, target, typed: String::new(), skip_space: false });
            }
            InsertCommand::Progress { id, finalized } => {
                if let Some(index) = self.job(id)
                    && self.jobs[index].method == InsertionMethod::Live
                    && let Err(error) = self.type_progress(index, &finalized)
                {
                    tracing::warn!(%id, %error, "could not type");
                }
            }
            InsertCommand::NewMessage(id) => {
                if let Some(index) = self.job(id) {
                    self.jobs[index].skip_space = true;
                }
            }
            InsertCommand::SelectAll(id) => {
                if let Some(index) = self.job(id) {
                    self.jobs[index].skip_space = true;
                    if let Err(error) = self.desktop.press_select_all() {
                        tracing::warn!(%id, %error, "could not select the text");
                    }
                }
            }
            InsertCommand::Stopped(id) => {
                if let Some(index) = self.job(id)
                    && self.jobs[index].method != InsertionMethod::Live
                {
                    // They may have moved to another app while talking. This is the one.
                    let target = self.desktop.focused_app();
                    let app_id = target.as_ref().map(|app| app.id.as_str());
                    let method = match self.settings.method_for(app_id) {
                        // Too late for that; everything arrives at once now.
                        InsertionMethod::Live => InsertionMethod::Type,
                        method => method,
                    };
                    self.jobs[index].target = target;
                    self.jobs[index].method = method;
                    if method == InsertionMethod::Paste {
                        self.prepare_clipboard();
                    }
                }
            }
            InsertCommand::Finish { id, transcript, press_enter } => {
                let index = self.job(id)?;
                let job = self.jobs.remove(index);
                let outcome = self.finish(job, &transcript, press_enter).unwrap_or_else(|error| {
                    tracing::warn!(%id, %error, "could not insert");
                    InsertOutcome::Failed(error.to_string())
                });
                return Some(InsertionReport { id, outcome, dispatched: Instant::now() });
            }
            InsertCommand::Abandon(id) => self.jobs.retain(|job| job.id != id),
        }
        None
    }

    /// Dictations that were abandoned meanwhile don't count, even before their `Abandon` arrives.
    fn job(&self, id: UtteranceId) -> Option<usize> {
        if self.is_abandoned(id) {
            return None;
        }
        self.jobs.iter().position(|job| job.id == id)
    }

    fn is_abandoned(&self, id: UtteranceId) -> bool {
        id.0 <= self.abandoned.load(Ordering::Relaxed)
    }

    /// Whether the focus left the app that the text belongs to.
    fn focus_moved(&mut self, target: Option<&FocusedApp>) -> bool {
        match (target, self.desktop.focused_app()) {
            (Some(target), Some(now)) => target.pid != now.pid,
            // No evidence that it did.
            _ => false,
        }
    }

    /// Types what is new in `finalized`, unless that isn't safe right now.
    fn type_progress(&mut self, index: usize, finalized: &str) -> DesktopResult {
        let target = self.jobs[index].target.clone();
        // While the text is being recognized again after a lost connection, it is shorter than
        // what was typed, or, if it came out differently, not a continuation of it.
        let Some(new) = finalized.strip_prefix(self.jobs[index].typed.as_str()) else {
            return Ok(());
        };
        if new.is_empty() || self.focus_moved(target.as_ref()) {
            return Ok(());
        }
        let job = &mut self.jobs[index];
        let id = job.id;
        let skip_space = std::mem::take(&mut job.skip_space);
        job.typed = finalized.to_owned();
        // If it was cancelled halfway, the Abandon that follows cleans up.
        let _ = self.type_text(id, without_leading_space(new, skip_space))?;
        Ok(())
    }

    fn finish(
        &mut self,
        job: Job,
        transcript: &str,
        press_enter: bool,
    ) -> DesktopResult<InsertOutcome> {
        let id = job.id;
        let typed_before = !job.typed.trim().is_empty();
        let text = match job.method {
            InsertionMethod::Live => match transcript.strip_prefix(job.typed.as_str()) {
                Some(rest) => without_leading_space(rest, job.skip_space).to_owned(),
                None if job.typed.trim() == transcript.trim() => String::new(),
                None => {
                    // The final text contradicts what is on the screen. Typing more would make a
                    // mess of it, so the user gets the right version to do with as they like.
                    tracing::warn!(%id, "the final transcript differs from what was typed");
                    self.copy(transcript.trim())?;
                    return Ok(InsertOutcome::Copied);
                }
            },
            InsertionMethod::Paste | InsertionMethod::Type => match transcript.trim() {
                "" => String::new(),
                text if self.settings.trailing_space => format!("{text} "),
                text => text.to_owned(),
            },
        };
        if text.is_empty() && !typed_before {
            return Ok(InsertOutcome::Nothing);
        }
        if self.focus_moved(job.target.as_ref()) {
            if text.trim().is_empty() {
                return Ok(InsertOutcome::Inserted);
            }
            tracing::info!(%id, "the focus moved to another app; copying instead");
            self.copy(text.trim())?;
            return Ok(InsertOutcome::Copied);
        }
        if !text.is_empty() {
            match job.method {
                InsertionMethod::Paste => self.paste(&text)?,
                InsertionMethod::Type | InsertionMethod::Live => {
                    if self.type_text(id, &text)?.is_break() {
                        return Ok(InsertOutcome::Nothing);
                    }
                }
            }
        }
        if press_enter {
            thread::sleep(ENTER_PAUSE);
            self.desktop.press_enter()?;
        }
        Ok(InsertOutcome::Inserted)
    }

    /// Breaks off if the dictation is cancelled meanwhile.
    fn type_text(&mut self, id: UtteranceId, text: &str) -> DesktopResult<ControlFlow<()>> {
        let units = self.settings.chars_per_event.clamp(1, MAX_UNITS_PER_EVENT);
        let mut first = true;
        for chunk in chunks(text, units) {
            if self.is_abandoned(id) {
                return Ok(ControlFlow::Break(()));
            }
            if !std::mem::take(&mut first) {
                thread::sleep(TYPING_PAUSE);
            }
            self.desktop.type_chunk(chunk)?;
        }
        Ok(ControlFlow::Continue(()))
    }

    fn paste(&mut self, text: &str) -> DesktopResult {
        let version = self.desktop.clipboard_version();
        let contents = match (self.borrowed.take(), self.prepared.take()) {
            // The previous paste hasn't been undone yet: what it replaced is what counts.
            (Some(borrowed), _) if borrowed.version == version => Some(borrowed.contents),
            (_, Some((prepared, contents))) if prepared == version => Some(contents),
            _ => match self.desktop.save_clipboard() {
                Ok(contents) => Some(contents),
                Err(error) => {
                    tracing::warn!(%error, "could not save the clipboard, so it won't be restored");
                    None
                }
            },
        };
        self.desktop.write_clipboard(text, true)?;
        let version = self.desktop.clipboard_version();
        let pressed = self.desktop.press_paste();
        self.borrowed = contents.map(|contents| Borrowed {
            contents,
            version,
            restore_at: Instant::now() + Duration::from_millis(self.settings.restore_delay_ms),
        });
        pressed
    }

    fn prepare_clipboard(&mut self) {
        let version = self.desktop.clipboard_version();
        if self.borrowed.as_ref().is_some_and(|borrowed| borrowed.version == version) {
            return;
        }
        self.prepared = self.desktop.save_clipboard().ok().map(|contents| (version, contents));
    }

    fn restore_clipboard(&mut self) {
        let Some(borrowed) = self.borrowed.take() else { return };
        if self.desktop.clipboard_version() != borrowed.version {
            tracing::debug!("the clipboard was changed meanwhile; leaving it alone");
            return;
        }
        if let Err(error) = self.desktop.restore_clipboard(borrowed.contents) {
            tracing::warn!(%error, "could not restore the clipboard");
        }
    }

    /// Leaves the text on the clipboard for the user.
    fn copy(&mut self, text: &str) -> DesktopResult {
        self.borrowed = None;
        self.desktop.write_clipboard(text, false)
    }
}

fn without_leading_space(text: &str, skip: bool) -> &str {
    if skip { text.strip_prefix(' ').unwrap_or(text) } else { text }
}

/// Splits text into pieces of at most `units` UTF-16 units, never inside a character.
fn chunks(mut text: &str, units: usize) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        let mut length = 0;
        let mut end = 0;
        for (start, character) in text.char_indices() {
            length += character.len_utf16();
            if length > units && start > 0 {
                break;
            }
            end = start + character.len_utf8();
        }
        let (chunk, rest) = text.split_at(end);
        text = rest;
        (!chunk.is_empty()).then_some(chunk)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use whisperer_platform::DesktopError;

    const ONE: UtteranceId = UtteranceId(1);
    const TWO: UtteranceId = UtteranceId(2);

    /// A desktop with one text field, whose apps paste whatever is on the clipboard.
    #[derive(Default)]
    struct FakeDesktop {
        focus: u32,
        field: String,
        clipboard: String,
        version: u64,
        paste_is_broken: bool,
    }

    impl Desktop for FakeDesktop {
        type Clipboard = String;

        fn focused_app(&mut self) -> Option<FocusedApp> {
            (self.focus != 0)
                .then(|| FocusedApp { pid: self.focus, id: format!("app{}", self.focus) })
        }
        fn clipboard_version(&mut self) -> u64 {
            self.version
        }
        fn save_clipboard(&mut self) -> DesktopResult<String> {
            Ok(self.clipboard.clone())
        }
        fn write_clipboard(&mut self, text: &str, _: bool) -> DesktopResult {
            self.clipboard = text.into();
            self.version += 1;
            Ok(())
        }
        fn restore_clipboard(&mut self, saved: String) -> DesktopResult {
            self.write_clipboard(&saved, false)
        }
        fn press_paste(&mut self) -> DesktopResult {
            if self.paste_is_broken {
                return Err(DesktopError("no".into()));
            }
            self.field.push_str(&self.clipboard);
            Ok(())
        }
        fn press_enter(&mut self) -> DesktopResult {
            self.field.push('⏎');
            Ok(())
        }
        fn press_select_all(&mut self) -> DesktopResult {
            self.field.clear();
            Ok(())
        }
        fn type_chunk(&mut self, text: &str) -> DesktopResult {
            assert!(text.encode_utf16().count() <= MAX_UNITS_PER_EVENT);
            self.field.push_str(text);
            Ok(())
        }
    }

    fn worker(method: InsertionMethod) -> Worker<FakeDesktop> {
        let desktop = FakeDesktop { focus: 1, clipboard: "mine".into(), ..Default::default() };
        let mut worker = Worker::new(desktop, Arc::default());
        worker.settings.method = method;
        worker
    }

    fn progress(id: UtteranceId, text: &str) -> InsertCommand {
        InsertCommand::Progress { id, finalized: text.into() }
    }

    fn finish(worker: &mut Worker<FakeDesktop>, id: UtteranceId, text: &str) -> InsertOutcome {
        let command = InsertCommand::Finish { id, transcript: text.into(), press_enter: false };
        worker.handle(command).unwrap().outcome
    }

    #[test]
    fn paste_inserts_once_and_gives_the_clipboard_back() {
        let mut worker = worker(InsertionMethod::Paste);
        worker.handle(InsertCommand::Begin(ONE));
        worker.handle(progress(ONE, "Hello"));
        worker.handle(InsertCommand::Stopped(ONE));
        assert_eq!(worker.desktop.field, "");
        assert_eq!(finish(&mut worker, ONE, " Hello there. "), InsertOutcome::Inserted);
        assert_eq!(worker.desktop.field, "Hello there.");
        // A second transcript for the same dictation has nowhere to go.
        let again = InsertCommand::Finish { id: ONE, transcript: "x".into(), press_enter: false };
        assert!(worker.handle(again).is_none());
        worker.restore_clipboard();
        assert_eq!(worker.desktop.clipboard, "mine");
        assert_eq!(worker.desktop.field, "Hello there.");
    }

    #[test]
    fn two_quick_pastes_still_restore_the_original_clipboard() {
        let mut worker = worker(InsertionMethod::Paste);
        for (id, text) in [(ONE, "a"), (TWO, "b")] {
            worker.handle(InsertCommand::Begin(id));
            worker.handle(InsertCommand::Stopped(id));
            finish(&mut worker, id, text);
        }
        worker.restore_clipboard();
        assert_eq!(worker.desktop.field, "ab");
        assert_eq!(worker.desktop.clipboard, "mine");
    }

    #[test]
    fn a_clipboard_that_the_user_changed_is_left_alone() {
        let mut worker = worker(InsertionMethod::Paste);
        worker.handle(InsertCommand::Begin(ONE));
        worker.handle(InsertCommand::Stopped(ONE));
        // Copied between the stop and the transcript: this is what has to come back.
        worker.desktop.write_clipboard("newer", false).unwrap();
        finish(&mut worker, ONE, "text");
        worker.restore_clipboard();
        assert_eq!(worker.desktop.clipboard, "newer");

        worker.handle(InsertCommand::Begin(TWO));
        finish(&mut worker, TWO, "text");
        worker.desktop.write_clipboard("newest", false).unwrap();
        worker.restore_clipboard();
        assert_eq!(worker.desktop.clipboard, "newest");
    }

    #[test]
    fn text_never_goes_to_an_app_that_took_the_focus_meanwhile() {
        for method in [InsertionMethod::Paste, InsertionMethod::Type, InsertionMethod::Live] {
            let mut worker = worker(method);
            worker.handle(InsertCommand::Begin(ONE));
            worker.handle(InsertCommand::Stopped(ONE));
            worker.desktop.focus = 2;
            assert_eq!(finish(&mut worker, ONE, "secret"), InsertOutcome::Copied);
            assert_eq!(worker.desktop.field, "");
            worker.restore_clipboard();
            assert_eq!(worker.desktop.clipboard, "secret");
        }
    }

    #[test]
    fn moving_on_while_talking_is_fine_and_decides_the_method() {
        let mut worker = worker(InsertionMethod::Paste);
        worker.settings.apps =
            vec![crate::config::AppOverride { id: "app2".into(), method: InsertionMethod::Type }];
        worker.handle(InsertCommand::Begin(ONE));
        worker.desktop.focus = 2;
        worker.handle(InsertCommand::Stopped(ONE));
        assert_eq!(finish(&mut worker, ONE, "text"), InsertOutcome::Inserted);
        assert_eq!(worker.desktop.version, 0, "typed, so the clipboard was never touched");
    }

    #[test]
    fn live_types_each_word_once() {
        let mut worker = worker(InsertionMethod::Live);
        worker.handle(InsertCommand::Begin(ONE));
        worker.handle(progress(ONE, "One"));
        worker.handle(progress(ONE, "One two"));
        assert_eq!(worker.desktop.field, "One two");
        // The connection was lost and everything is recognized again.
        worker.handle(progress(ONE, "One"));
        worker.handle(progress(ONE, "One two three"));
        assert_eq!(worker.desktop.field, "One two three");
        assert_eq!(finish(&mut worker, ONE, "One two three four."), InsertOutcome::Inserted);
        assert_eq!(worker.desktop.field, "One two three four.");
    }

    #[test]
    fn live_waits_while_the_focus_is_elsewhere() {
        let mut worker = worker(InsertionMethod::Live);
        worker.handle(InsertCommand::Begin(ONE));
        worker.handle(progress(ONE, "One"));
        worker.desktop.focus = 2;
        worker.handle(progress(ONE, "One two"));
        assert_eq!(worker.desktop.field, "One");
        worker.desktop.focus = 1;
        worker.handle(progress(ONE, "One two three"));
        assert_eq!(worker.desktop.field, "One two three");
    }

    #[test]
    fn live_copies_a_final_transcript_that_contradicts_the_screen() {
        let mut worker = worker(InsertionMethod::Live);
        worker.handle(InsertCommand::Begin(ONE));
        worker.handle(progress(ONE, "Ice cream"));
        worker.handle(progress(ONE, "I scream"));
        assert_eq!(finish(&mut worker, ONE, "I scream loudly."), InsertOutcome::Copied);
        assert_eq!(worker.desktop.field, "Ice cream");
        assert_eq!(worker.desktop.clipboard, "I scream loudly.");
    }

    #[test]
    fn a_new_message_starts_without_the_space() {
        let mut worker = worker(InsertionMethod::Live);
        worker.handle(InsertCommand::Begin(ONE));
        worker.handle(progress(ONE, "First."));
        worker.handle(InsertCommand::SelectAll(ONE));
        worker.handle(progress(ONE, "First. Second"));
        assert_eq!(finish(&mut worker, ONE, "First. Second one"), InsertOutcome::Inserted);
        assert_eq!(worker.desktop.field, "Second one");
    }

    #[test]
    fn enter_follows_text_but_not_silence() {
        let mut worker = worker(InsertionMethod::Paste);
        for (id, transcript) in [(ONE, "  "), (TWO, "Hi")] {
            worker.handle(InsertCommand::Begin(id));
            let transcript = transcript.to_owned();
            worker.handle(InsertCommand::Finish { id, transcript, press_enter: true });
        }
        assert_eq!(worker.desktop.field, "Hi⏎");
    }

    #[test]
    fn abandoned_dictations_insert_nothing() {
        let mut worker = worker(InsertionMethod::Type);
        worker.handle(InsertCommand::Begin(ONE));
        worker.abandoned.store(1, Ordering::Relaxed);
        let late = InsertCommand::Finish { id: ONE, transcript: "x".into(), press_enter: true };
        assert!(worker.handle(late).is_none());
        assert_eq!(worker.desktop.field, "");
    }

    #[test]
    fn a_failed_paste_still_restores_the_clipboard() {
        let mut worker = worker(InsertionMethod::Paste);
        worker.desktop.paste_is_broken = true;
        worker.handle(InsertCommand::Begin(ONE));
        assert!(matches!(finish(&mut worker, ONE, "x"), InsertOutcome::Failed(_)));
        worker.restore_clipboard();
        assert_eq!(worker.desktop.clipboard, "mine");
    }

    #[test]
    fn chunks_respect_utf16_limits_and_characters() {
        let text = "ab🚀🚀cdé";
        for units in 1..=6 {
            let pieces: Vec<_> = chunks(text, units).collect();
            assert_eq!(pieces.concat(), text);
            // An astral character can't be split even when only one unit was asked for.
            assert!(pieces.iter().all(|piece| piece.encode_utf16().count() <= units.max(2)));
        }
        assert_eq!(chunks("", 5).count(), 0);
    }
}
