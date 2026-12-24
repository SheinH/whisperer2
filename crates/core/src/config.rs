//! The settings file.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use directories::ProjectDirs;
use serde::Deserialize;
use whisperer_platform::hotkeys::{Action, Bindings};
use whisperer_platform::{Chord, InsertionMethod, SettingsForm};

/// What a new config file contains. Documents every setting; the defaults below must match.
pub const TEMPLATE: &str = include_str!("default_config.toml");

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub service: Service,
    pub hotkeys: Hotkeys,
    pub recording: Recording,
    pub insertion: Insertion,
    pub overlay: Overlay,
    pub sounds: Sounds,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Service {
    pub endpoint: String,
    pub deployment: String,
    pub language: String,
    pub final_timeout_ms: u64,
}

impl Default for Service {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            deployment: String::new(),
            language: String::new(),
            final_timeout_ms: 8000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hotkeys {
    pub hold: Vec<Chord>,
    pub hold_then_enter: Vec<Chord>,
    pub toggle: Vec<Chord>,
    pub start: Vec<Chord>,
    pub stop: Vec<Chord>,
    pub stop_then_enter: Vec<Chord>,
    pub cancel: Vec<Chord>,
    pub select_all: Vec<Chord>,
}

impl Default for Hotkeys {
    fn default() -> Self {
        let chord = |text: &str| vec![text.parse().expect("built-in chords are valid")];
        Self {
            hold: chord("F13"),
            hold_then_enter: chord("F17"),
            toggle: chord("F16"),
            start: chord("Option+Z"),
            stop: chord("Option+X"),
            stop_then_enter: chord("Option+C"),
            cancel: chord("Escape"),
            select_all: chord("="),
        }
    }
}

impl Hotkeys {
    pub fn bindings(&self) -> Bindings {
        let global = [
            (&self.hold, Action::Hold),
            (&self.hold_then_enter, Action::HoldThenEnter),
            (&self.toggle, Action::Toggle),
            (&self.start, Action::Start),
            (&self.stop, Action::Stop),
            (&self.stop_then_enter, Action::StopThenEnter),
        ];
        Bindings {
            global: global
                .into_iter()
                .flat_map(|(chords, action)| chords.iter().map(move |chord| (*chord, action)))
                .collect(),
            cancel: self.cancel.clone(),
            select_all: self.select_all.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Recording {
    pub max_seconds: u64,
    pub tail_ms: u64,
}

impl Default for Recording {
    fn default() -> Self {
        Self { max_seconds: 900, tail_ms: 40 }
    }
}

impl Recording {
    pub fn max_duration(&self) -> Duration {
        Duration::from_secs(self.max_seconds)
    }

    pub fn tail(&self) -> Duration {
        Duration::from_millis(self.tail_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Insertion {
    pub method: InsertionMethod,
    pub restore_delay_ms: u64,
    pub chars_per_event: usize,
    pub trailing_space: bool,
    pub apps: Vec<AppOverride>,
}

impl Default for Insertion {
    fn default() -> Self {
        Self {
            method: InsertionMethod::Paste,
            restore_delay_ms: 300,
            chars_per_event: 20,
            trailing_space: false,
            apps: Vec::new(),
        }
    }
}

impl Insertion {
    pub fn method_for(&self, app_id: Option<&str>) -> InsertionMethod {
        self.apps
            .iter()
            .find(|app| app_id.is_some_and(|id| id.eq_ignore_ascii_case(&app.id)))
            .map_or(self.method, |app| app.method)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppOverride {
    pub id: String,
    pub method: InsertionMethod,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Overlay {
    pub enabled: bool,
    pub transcript: bool,
}

impl Default for Overlay {
    fn default() -> Self {
        Self { enabled: true, transcript: true }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sounds {
    pub cues: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot find the settings folder")]
    NoHome,
    #[error("cannot access {path}: {error}")]
    Io { path: PathBuf, error: io::Error },
    #[error("config.toml: {0}")]
    Parse(String),
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let config: Self = toml::from_str(text).map_err(|error| {
            // Only the message and where it is; the excerpt doesn't fit in a menu.
            let line = error.span().map(|span| text[..span.start].matches('\n').count() + 1);
            let place = line.map_or(String::new(), |line| format!("line {line}: "));
            ConfigError::Parse(format!("{place}{}", error.message()))
        })?;
        let invalid = |what: &str| Err(ConfigError::Parse(what.into()));
        if config.recording.max_seconds == 0 {
            return invalid("recording.max_seconds must be at least 1");
        }
        if !(1..=20).contains(&config.insertion.chars_per_event) {
            return invalid("insertion.chars_per_event must be 1 to 20");
        }
        Ok(config)
    }
}

/// The config file on disk. Knows when it was changed without watching or polling it.
pub struct ConfigFile {
    path: PathBuf,
    loaded: Option<SystemTime>,
}

impl ConfigFile {
    pub fn at(path: PathBuf) -> Self {
        Self { path, loaded: None }
    }

    pub fn default_path() -> Result<PathBuf, ConfigError> {
        let dirs =
            ProjectDirs::from("com", "sheinhtike", "whisperer2").ok_or(ConfigError::NoHome)?;
        Ok(dirs.config_dir().join("config.toml"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the file if it is new or was changed since the last call, creating it if needed.
    pub fn load_if_changed(&mut self) -> Option<Result<Config, ConfigError>> {
        let modified = fs::metadata(&self.path).and_then(|meta| meta.modified()).ok();
        if modified.is_some() && modified == self.loaded {
            return None;
        }
        Some(self.load())
    }

    fn load(&mut self) -> Result<Config, ConfigError> {
        let io_error = |error| ConfigError::Io { path: self.path.clone(), error };
        match fs::read_to_string(&self.path) {
            Ok(text) => {
                self.loaded = fs::metadata(&self.path).and_then(|meta| meta.modified()).ok();
                Config::parse(&text)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.replace(TEMPLATE)?;
                Config::parse(TEMPLATE)
            }
            Err(error) => Err(io_error(error)),
        }
    }

    /// Writes the settings of the form into the file, leaving everything else as the user wrote
    /// it, comments included.
    pub fn save_form(&mut self, form: &SettingsForm) -> Result<(), ConfigError> {
        let text = fs::read_to_string(&self.path).unwrap_or_else(|_| TEMPLATE.into());
        let updated = apply_form(&text, form)?;
        self.replace(&updated)
    }

    /// Never leaves a half-written file behind.
    fn replace(&mut self, text: &str) -> Result<(), ConfigError> {
        let write = || {
            let folder = self.path.parent().unwrap_or(Path::new("."));
            fs::create_dir_all(folder)?;
            let temporary = self.path.with_extension("toml.new");
            let mut file = fs::File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temporary, &self.path)
        };
        write().map_err(|error| ConfigError::Io { path: self.path.clone(), error })?;
        self.loaded = None;
        Ok(())
    }
}

fn apply_form(text: &str, form: &SettingsForm) -> Result<String, ConfigError> {
    let mut document: toml_edit::DocumentMut = text
        .parse()
        .map_err(|error: toml_edit::TomlError| ConfigError::Parse(error.message().into()))?;
    let method = match form.method {
        InsertionMethod::Paste => "paste",
        InsertionMethod::Type => "type",
        InsertionMethod::Live => "live",
    };
    let values: [(&str, &str, toml_edit::Value); 6] = [
        ("service", "endpoint", form.endpoint.trim().into()),
        ("service", "deployment", form.deployment.trim().into()),
        ("service", "language", form.language.trim().into()),
        ("insertion", "method", method.into()),
        ("overlay", "transcript", form.show_transcript.into()),
        ("sounds", "cues", form.sound_cues.into()),
    ];
    for (table, key, mut value) in values {
        let table = document.entry(table).or_insert_with(toml_edit::table);
        let table = table
            .as_table_like_mut()
            .ok_or_else(|| ConfigError::Parse("a section is not a table".into()))?;
        // Keeps a comment that follows the value on the same line.
        if let Some(old) = table.get(key).and_then(toml_edit::Item::as_value) {
            *value.decor_mut() = old.decor().clone();
        }
        table.insert(key, toml_edit::Item::Value(value));
    }
    Ok(document.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_documents_the_defaults() {
        assert_eq!(Config::parse(TEMPLATE).unwrap(), Config::default());
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn mistakes_are_located() {
        let error = Config::parse("[sounds]\ncues = true\nclues = 1\n").unwrap_err().to_string();
        assert!(error.contains("line 3") && error.contains("clues"), "{error}");
        let error = Config::parse("[hotkeys]\nhold = [\"F99\"]").unwrap_err().to_string();
        assert!(error.contains("line 2") && error.contains("F99"), "{error}");
        assert!(Config::parse("[insertion]\nchars_per_event = 0").is_err());
    }

    #[test]
    fn app_overrides_apply_by_id() {
        let config = Config::parse(
            "[insertion]\nmethod = \"live\"\n[[insertion.apps]]\nid = \"com.apple.Terminal\"\nmethod = \"type\"",
        )
        .unwrap();
        assert_eq!(config.insertion.method_for(Some("com.apple.terminal")), InsertionMethod::Type);
        assert_eq!(config.insertion.method_for(Some("other")), InsertionMethod::Live);
        assert_eq!(config.insertion.method_for(None), InsertionMethod::Live);
    }

    #[test]
    fn saving_the_form_keeps_everything_else() {
        let text = "# mine\n[service]\nendpoint = \"old\" # work\n\n[hotkeys]\nhold = [\"F5\"]\n";
        let form = SettingsForm {
            endpoint: " https://new.example ".into(),
            method: InsertionMethod::Live,
            sound_cues: true,
            ..Default::default()
        };
        let saved = apply_form(text, &form).unwrap();
        assert!(
            saved.starts_with("# mine\n[service]\nendpoint = \"https://new.example\" # work\n")
        );
        let config = Config::parse(&saved).unwrap();
        assert_eq!(config.hotkeys.hold, ["F5".parse().unwrap()]);
        assert_eq!(config.insertion.method, InsertionMethod::Live);
        assert!(config.sounds.cues);
    }

    #[test]
    fn file_is_created_then_reread_only_when_it_changes() {
        let folder = std::env::temp_dir().join(format!("whisperer-config-{}", std::process::id()));
        let mut file = ConfigFile::at(folder.join("nested/config.toml"));
        assert_eq!(file.load_if_changed().unwrap().unwrap(), Config::default());
        assert!(file.load_if_changed().unwrap().is_ok());
        assert!(file.load_if_changed().is_none());
        file.save_form(&SettingsForm { sound_cues: true, ..Default::default() }).unwrap();
        assert!(file.load_if_changed().unwrap().unwrap().sounds.cues);
        assert!(file.load_if_changed().is_none());
        fs::remove_dir_all(folder).unwrap();
    }
}
