//! The JSON messages of the MAI Realtime transcription API.
//! <https://learn.microsoft.com/azure/ai-services/speech-service/mai-transcribe-2-streaming-realtime>

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use whisperer_audio::SAMPLE_RATE;

pub const COMMIT: &str = r#"{"type":"input_audio_buffer.commit"}"#;

/// Appends audio. Written by hand because it is sent 50 times a second, and base64 needs no
/// escaping.
pub fn append(pcm: &[u8]) -> String {
    const HEAD: &str = r#"{"type":"input_audio_buffer.append","audio":""#;
    let mut message = String::with_capacity(HEAD.len() + pcm.len().div_ceil(3) * 4 + 2);
    message.push_str(HEAD);
    BASE64.encode_string(pcm, &mut message);
    message.push_str("\"}");
    message
}

/// Has to be sent before any audio. Turn detection is off: the hotkey decides where a dictation
/// ends, via the commit.
pub fn session_update(deployment: &str, language: Option<&str>) -> String {
    #[derive(Serialize)]
    struct Message<'a> {
        r#type: &'a str,
        session: Session<'a>,
    }
    #[derive(Serialize)]
    struct Session<'a> {
        r#type: &'a str,
        audio: Audio<'a>,
    }
    #[derive(Serialize)]
    struct Audio<'a> {
        input: Input<'a>,
    }
    #[derive(Serialize)]
    struct Input<'a> {
        format: Format<'a>,
        transcription: Transcription<'a>,
        turn_detection: (),
        noise_reduction: (),
    }
    #[derive(Serialize)]
    struct Format<'a> {
        r#type: &'a str,
        rate: u32,
    }
    #[derive(Serialize)]
    struct Transcription<'a> {
        model: &'a str,
        // The service has been seen to reject an explicit null here.
        #[serde(skip_serializing_if = "Option::is_none")]
        language: Option<&'a str>,
    }

    let message = Message {
        r#type: "session.update",
        session: Session {
            r#type: "transcription",
            audio: Audio {
                input: Input {
                    format: Format { r#type: "audio/pcm", rate: SAMPLE_RATE },
                    transcription: Transcription { model: deployment, language },
                    turn_detection: (),
                    noise_reduction: (),
                },
            },
        },
    };
    serde_json::to_string(&message).expect("strings and numbers always serialize")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    SessionCreated,
    SessionUpdated,
    Delta(String),
    Intermediate(String),
    Committed,
    Completed(String),
    Error(String),
    /// Anything else. New event types must not break us.
    Other(String),
}

impl ServerEvent {
    pub fn parse(text: &str) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct Raw {
            r#type: String,
            #[serde(default)]
            delta: String,
            #[serde(default)]
            intermediate: String,
            #[serde(default)]
            transcript: String,
            error: Option<serde_json::Value>,
        }

        let raw: Raw = serde_json::from_str(text)?;
        Ok(match raw.r#type.as_str() {
            "session.created" => Self::SessionCreated,
            "session.updated" => Self::SessionUpdated,
            "conversation.item.input_audio_transcription.delta" => Self::Delta(raw.delta),
            "conversation.item.input_audio_transcription.intermediate" => {
                Self::Intermediate(raw.intermediate)
            }
            "input_audio_buffer.committed" => Self::Committed,
            "conversation.item.input_audio_transcription.completed" => {
                Self::Completed(raw.transcript)
            }
            kind if kind == "error" || kind.ends_with(".failed") => {
                Self::Error(describe_error(raw.error.as_ref(), kind))
            }
            _ => Self::Other(raw.r#type),
        })
    }
}

/// The shape of errors isn't documented, so take the message where there is one.
fn describe_error(error: Option<&serde_json::Value>, kind: &str) -> String {
    match error {
        Some(serde_json::Value::String(message)) => message.clone(),
        Some(error) => match error.get("message").and_then(serde_json::Value::as_str) {
            Some(message) if !message.is_empty() => message.to_owned(),
            _ => error.to_string(),
        },
        None => kind.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn append_is_valid_json_with_the_audio_intact() {
        let pcm: Vec<u8> = (0..=255).collect();
        let message: Value = serde_json::from_str(&append(&pcm)).unwrap();
        assert_eq!(message["type"], "input_audio_buffer.append");
        assert_eq!(BASE64.decode(message["audio"].as_str().unwrap()).unwrap(), pcm);
    }

    #[test]
    fn session_update_matches_the_documented_shape() {
        let message: Value = serde_json::from_str(&session_update("my-mai", Some("en"))).unwrap();
        assert_eq!(
            message,
            json!({
                "type": "session.update",
                "session": {
                    "type": "transcription",
                    "audio": {"input": {
                        "format": {"type": "audio/pcm", "rate": 16000},
                        "transcription": {"model": "my-mai", "language": "en"},
                        "turn_detection": null,
                        "noise_reduction": null,
                    }},
                },
            })
        );
        let detected: Value = serde_json::from_str(&session_update("my-mai", None)).unwrap();
        let transcription = &detected["session"]["audio"]["input"]["transcription"];
        assert_eq!(transcription, &json!({"model": "my-mai"}));
    }

    #[test]
    fn parses_the_documented_events() {
        let parse = |text| ServerEvent::parse(text).unwrap();
        assert_eq!(
            parse(
                r#"{"type":"conversation.item.input_audio_transcription.delta","item_id":"item_1","content_index":0,"delta":" there!"}"#
            ),
            ServerEvent::Delta(" there!".into())
        );
        assert_eq!(
            parse(
                r#"{"type":"conversation.item.input_audio_transcription.intermediate","item_id":"item_1","content_index":0,"intermediate":" world"}"#
            ),
            ServerEvent::Intermediate(" world".into())
        );
        assert_eq!(parse(r#"{"type":"input_audio_buffer.committed"}"#), ServerEvent::Committed);
        assert_eq!(
            parse(
                r#"{"type":"conversation.item.input_audio_transcription.completed","transcript":"Hello there!"}"#
            ),
            ServerEvent::Completed("Hello there!".into())
        );
        assert_eq!(parse(r#"{"type":"brand.new"}"#), ServerEvent::Other("brand.new".into()));
    }

    #[test]
    fn errors_are_readable_in_any_shape() {
        let message = |text| match ServerEvent::parse(text).unwrap() {
            ServerEvent::Error(message) => message,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            message(r#"{"type":"error","error":{"message":"No such model"}}"#),
            "No such model"
        );
        assert_eq!(message(r#"{"type":"error","error":"Nope"}"#), "Nope");
        assert_eq!(message(r#"{"type":"error","error":{"code":7}}"#), r#"{"code":7}"#);
        assert_eq!(message(r#"{"type":"x.failed"}"#), "x.failed");
    }
}
