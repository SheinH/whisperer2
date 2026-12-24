//! Shows every state of the overlay in turn, for working on its looks:
//! `cargo run -p whisperer-macos --example overlay`

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use whisperer_platform::{Host, HostEvent, MenuCommand, Phase, Shell, View};

struct Demo {
    steps: std::vec::IntoIter<View>,
}

impl Host for Demo {
    fn handle(&mut self, event: HostEvent, shell: &mut dyn Shell) {
        match event {
            HostEvent::Wake => match self.steps.next() {
                Some(view) => shell.render(&view),
                None => shell.quit(),
            },
            HostEvent::Menu(MenuCommand::Quit) => shell.quit(),
            _ => {}
        }
    }
}

fn main() {
    let view = |phase, finalized: &str, provisional: &str| View {
        phase,
        finalized: finalized.into(),
        provisional: provisional.into(),
        last_error: Some("the service rejected the API key (HTTP 401)".into()),
        overlay: true,
        overlay_transcript: true,
        ..View::default()
    };
    let long = "The words appear here as they are recognized. When there are too many of them, \
                only the last three lines stay visible, so that the overlay never covers more of \
                the screen than it has to, however long the dictation gets.";
    let steps = vec![
        view(Phase::Opening, "", ""),
        view(Phase::Listening, "", ""),
        view(Phase::Listening, "Finalized words are bright,", " provisional ones are dim"),
        view(Phase::Listening, long, " And this is the newest guess"),
        view(Phase::Transcribing, long, ""),
        view(Phase::Done, "", ""),
        view(Phase::Idle, "", ""),
        view(Phase::Failed, "", ""),
        view(Phase::Copied, "", ""),
        view(Phase::Idle, "", ""),
    ];
    let level = Arc::new(|| {
        let time = std::time::UNIX_EPOCH.elapsed().map_or(0.0, |time| time.as_secs_f64());
        ((time * 5.0).sin() * 0.4 + 0.5) as f32
    });
    let result = whisperer_macos::run(|events| {
        let count = steps.len();
        thread::spawn(move || {
            for _ in 0..=count {
                thread::sleep(Duration::from_secs(2));
                events.wake();
            }
        });
        Ok::<_, std::convert::Infallible>((Box::new(Demo { steps: steps.into_iter() }) as _, level))
    });
    let Ok(()) = result;
}
