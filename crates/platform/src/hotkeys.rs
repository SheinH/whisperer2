//! Decides which key events are hotkeys. Pure logic; the platforms feed it raw events and do
//! what it says about swallowing them.

use crate::keys::{Chord, Key, Modifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Talk while the key is held.
    Hold,
    /// The same, then press Enter. Also ends a dictation started another way, with Enter.
    HoldThenEnter,
    /// Press to start, press again to stop.
    Toggle,
    Start,
    Stop,
    StopThenEnter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    Pressed(Action),
    Released(Action),
    /// The remaining events only happen while dictating.
    Cancel,
    SelectAll,
    /// Enter went through to the focused app.
    EnterTyped,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bindings {
    pub global: Vec<(Chord, Action)>,
    pub cancel: Vec<Chord>,
    pub select_all: Vec<Chord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: Key,
    pub modifiers: Modifiers,
    pub down: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Verdict {
    pub event: Option<HotkeyEvent>,
    /// Keep the event from the focused app.
    pub swallow: bool,
}

impl Verdict {
    const PASS: Self = Self { event: None, swallow: false };
}

#[derive(Debug, Default)]
pub struct Matcher {
    bindings: Bindings,
    dictating: bool,
    /// Keys whose press was taken, so that their repeats and release are taken too.
    held: Vec<(Key, Option<Action>)>,
}

impl Matcher {
    pub fn set_bindings(&mut self, bindings: Bindings) {
        self.bindings = bindings;
    }

    pub fn set_dictating(&mut self, dictating: bool) {
        self.dictating = dictating;
    }

    pub fn held_keys(&self) -> Vec<Key> {
        self.held.iter().map(|(key, _)| *key).collect()
    }

    pub fn handle(&mut self, event: KeyEvent) -> Verdict {
        let KeyEvent { key, down, .. } = event;
        let own_modifier = key.as_modifier();
        // Hiding a modifier's own events would leave apps wrong about which ones are down.
        let swallow = own_modifier.is_empty();

        if let Some(index) = self.held.iter().position(|(held, _)| *held == key) {
            if down {
                return Verdict { event: None, swallow }; // auto-repeat
            }
            let (_, action) = self.held.swap_remove(index);
            return Verdict { event: action.map(HotkeyEvent::Released), swallow };
        }
        if !down {
            return Verdict::PASS;
        }

        let chord = Chord { key, modifiers: event.modifiers.without(own_modifier) };
        if let Some((_, action)) = self.bindings.global.iter().find(|(bound, _)| *bound == chord) {
            self.held.push((key, Some(*action)));
            return Verdict { event: Some(HotkeyEvent::Pressed(*action)), swallow };
        }
        if !self.dictating {
            return Verdict::PASS;
        }
        for (bound, event) in [
            (&self.bindings.cancel, HotkeyEvent::Cancel),
            (&self.bindings.select_all, HotkeyEvent::SelectAll),
        ] {
            if bound.contains(&chord) {
                self.held.push((key, None));
                return Verdict { event: Some(event), swallow };
            }
        }
        if key.is_enter() {
            return Verdict { event: Some(HotkeyEvent::EnterTyped), swallow: false };
        }
        Verdict::PASS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher() -> Matcher {
        let chord = |text: &str| text.parse().unwrap();
        let mut matcher = Matcher::default();
        matcher.set_bindings(Bindings {
            global: vec![
                (chord("F13"), Action::Hold),
                (chord("Option+Z"), Action::Start),
                (chord("RightOption"), Action::Toggle),
            ],
            cancel: vec![chord("Escape")],
            select_all: vec![chord("=")],
        });
        matcher
    }

    fn event(name: &str, modifiers: Modifiers, down: bool) -> KeyEvent {
        KeyEvent { key: Key::named(name).unwrap(), modifiers, down }
    }

    #[test]
    fn hold_reports_one_press_and_one_release() {
        let mut matcher = matcher();
        let down = event("F13", Modifiers::NONE, true);
        assert_eq!(
            matcher.handle(down),
            Verdict { event: Some(HotkeyEvent::Pressed(Action::Hold)), swallow: true }
        );
        assert_eq!(matcher.handle(down), Verdict { event: None, swallow: true });
        assert_eq!(
            matcher.handle(event("F13", Modifiers::NONE, false)),
            Verdict { event: Some(HotkeyEvent::Released(Action::Hold)), swallow: true }
        );
        assert_eq!(matcher.handle(event("F13", Modifiers::NONE, false)), Verdict::PASS);
    }

    #[test]
    fn modifiers_must_match_exactly_but_may_be_released_first() {
        let mut matcher = matcher();
        assert_eq!(matcher.handle(event("Z", Modifiers::NONE, true)), Verdict::PASS);
        let both = Modifiers::OPTION | Modifiers::SHIFT;
        assert_eq!(matcher.handle(event("Z", both, true)), Verdict::PASS);
        assert!(matcher.handle(event("Z", Modifiers::OPTION, true)).swallow);
        // Option went up before Z did: the release is still ours.
        assert_eq!(
            matcher.handle(event("Z", Modifiers::NONE, false)).event,
            Some(HotkeyEvent::Released(Action::Start))
        );
    }

    #[test]
    fn a_modifier_can_be_a_hotkey_and_is_never_swallowed() {
        let mut matcher = matcher();
        assert_eq!(
            matcher.handle(event("RightOption", Modifiers::OPTION, true)),
            Verdict { event: Some(HotkeyEvent::Pressed(Action::Toggle)), swallow: false }
        );
        assert_eq!(
            matcher.handle(event("RightOption", Modifiers::NONE, false)),
            Verdict { event: Some(HotkeyEvent::Released(Action::Toggle)), swallow: false }
        );
    }

    #[test]
    fn dictation_keys_are_ordinary_keys_otherwise() {
        let mut matcher = matcher();
        for name in ["=", "Escape", "Enter"] {
            assert_eq!(matcher.handle(event(name, Modifiers::NONE, true)), Verdict::PASS);
            assert_eq!(matcher.handle(event(name, Modifiers::NONE, false)), Verdict::PASS);
        }
        matcher.set_dictating(true);
        assert_eq!(matcher.handle(event("=", Modifiers::SHIFT, true)), Verdict::PASS);
        assert_eq!(
            matcher.handle(event("Enter", Modifiers::NONE, true)),
            Verdict { event: Some(HotkeyEvent::EnterTyped), swallow: false }
        );
        assert_eq!(
            matcher.handle(event("Escape", Modifiers::NONE, true)),
            Verdict { event: Some(HotkeyEvent::Cancel), swallow: true }
        );
        // Cancelling ends the dictation; the release must not leak into the app.
        matcher.set_dictating(false);
        assert!(matcher.handle(event("Escape", Modifiers::NONE, false)).swallow);
    }
}
