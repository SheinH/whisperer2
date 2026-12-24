//! Shows the settings window for a few seconds, for working on its looks. Saves nothing.
//! `cargo run -p whisperer-macos --example settings`

use std::convert::Infallible;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use whisperer_platform::{Host, HostEvent, SettingsForm, Shell};

struct Demo;

impl Host for Demo {
    fn handle(&mut self, event: HostEvent, shell: &mut dyn Shell) {
        match event {
            HostEvent::Launched => shell.show_settings(SettingsForm {
                endpoint: "https://example.services.ai.azure.com".into(),
                deployment: "mai-transcribe".into(),
                has_api_key: true,
                show_transcript: true,
                ..SettingsForm::default()
            }),
            HostEvent::Wake => shell.quit(),
            _ => {}
        }
    }
}

fn main() {
    let result = whisperer_macos::run(|events| {
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(8));
            events.wake();
        });
        Ok::<_, Infallible>((Box::new(Demo) as _, Arc::new(|| 0.0)))
    });
    let Ok(()) = result;
}
