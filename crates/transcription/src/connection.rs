use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, Uri};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};

use crate::protocol::{self, ServerEvent};
use crate::{ServiceConfig, TranscribeError};

/// For the TCP, TLS and WebSocket handshakes and the session setup together.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
/// A send only waits when the network has stopped taking data.
const SEND_TIMEOUT: Duration = Duration::from_secs(3);

/// The WebSocket address of the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint(Uri);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("\"{0}\" is not an endpoint like https://<resource>.services.ai.azure.com")]
pub struct ConfigError(String);

impl FromStr for Endpoint {
    type Err = ConfigError;

    /// Accepts the resource address as the Azure portal shows it. A path is ignored.
    fn from_str(text: &str) -> Result<Self, ConfigError> {
        let error = || ConfigError(text.to_owned());
        let uri: Uri = text.trim().parse().map_err(|_| error())?;
        let authority = uri.authority().ok_or_else(error)?;
        let local = matches!(uri.host(), Some("localhost" | "127.0.0.1" | "[::1]"));
        let scheme = match uri.scheme_str() {
            Some("https" | "wss") => "wss",
            // Unencrypted would leak the key and the audio.
            Some("http" | "ws") if local => "ws",
            _ => return Err(error()),
        };
        Uri::builder()
            .scheme(scheme)
            .authority(authority.clone())
            .path_and_query("/mai/v1/realtime?intent=transcription")
            .build()
            .map(Self)
            .map_err(|_| error())
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A failed attempt, and whether another one could turn out better.
#[derive(Debug)]
pub struct AttemptError {
    pub error: TranscribeError,
    pub retry: bool,
}

impl AttemptError {
    pub fn fatal(error: TranscribeError) -> Self {
        Self { error, retry: false }
    }

    pub fn lost(reason: impl Into<String>) -> Self {
        Self { error: TranscribeError::Connection(reason.into()), retry: true }
    }
}

impl From<WsError> for AttemptError {
    fn from(error: WsError) -> Self {
        let WsError::Http(response) = error else {
            return Self::lost(error.to_string());
        };
        let status = response.status().as_u16();
        let detail = response
            .into_body()
            .map(|body| String::from_utf8_lossy(&body).trim().chars().take(300).collect::<String>())
            .filter(|body| !body.is_empty())
            .map_or(String::new(), |body| format!(": {body}"));
        match status {
            401 | 403 => Self::fatal(TranscribeError::Unauthorized(status)),
            _ => Self {
                error: TranscribeError::Http { status, detail },
                retry: status >= 500 || matches!(status, 408 | 429),
            },
        }
    }
}

/// A configured session, ready for audio.
pub struct Connection {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub opened: Instant,
    pub reused: bool,
    awaiting_pong: bool,
}

pub enum Incoming {
    Event(ServerEvent),
    /// Pings and the like.
    Nothing,
}

impl Connection {
    pub async fn open(config: ServiceConfig) -> Result<Self, AttemptError> {
        timeout(CONNECT_TIMEOUT, Self::handshake(config))
            .await
            .unwrap_or_else(|_| Err(AttemptError::lost("timed out connecting")))
    }

    async fn handshake(config: ServiceConfig) -> Result<Self, AttemptError> {
        let mut request = config.endpoint.0.into_client_request()?;
        let mut key = HeaderValue::from_str(&config.api_key).map_err(|_| {
            AttemptError::fatal(TranscribeError::NotConfigured(
                "the API key contains characters that a key can't have".into(),
            ))
        })?;
        key.set_sensitive(true);
        request.headers_mut().insert("api-key", key);

        let no_delay = true;
        let (socket, _) = connect_async_with_config(request, None, no_delay).await?;
        let mut connection =
            Self { socket, opened: Instant::now(), reused: false, awaiting_pong: false };
        connection.wait_for(&ServerEvent::SessionCreated).await?;
        let update = protocol::session_update(&config.deployment, config.language.as_deref());
        connection.send(update).await?;
        connection.wait_for(&ServerEvent::SessionUpdated).await?;
        Ok(connection)
    }

    async fn wait_for(&mut self, wanted: &ServerEvent) -> Result<(), AttemptError> {
        loop {
            match self.receive().await? {
                Incoming::Event(event) if event == *wanted => return Ok(()),
                Incoming::Event(ServerEvent::Error(message)) => {
                    return Err(AttemptError::fatal(TranscribeError::Service(message)));
                }
                _ => {}
            }
        }
    }

    pub async fn send(&mut self, text: String) -> Result<(), AttemptError> {
        self.send_message(Message::text(text)).await
    }

    async fn send_message(&mut self, message: Message) -> Result<(), AttemptError> {
        match timeout(SEND_TIMEOUT, self.socket.send(message)).await {
            Ok(result) => Ok(result?),
            Err(_) => Err(AttemptError::lost("the network stopped accepting data")),
        }
    }

    /// Fails if the previous ping is still unanswered.
    pub async fn ping(&mut self) -> Result<(), AttemptError> {
        if self.awaiting_pong {
            return Err(AttemptError::lost("the service stopped responding"));
        }
        self.awaiting_pong = true;
        self.send_message(Message::Ping(Default::default())).await
    }

    /// Cancel safe.
    pub async fn receive(&mut self) -> Result<Incoming, AttemptError> {
        let message = match self.socket.next().await {
            Some(message) => message?,
            None => return Err(AttemptError::lost("closed by the service")),
        };
        // Any sign of life will do.
        self.awaiting_pong = false;
        match message {
            Message::Text(text) => match ServerEvent::parse(text.as_str()) {
                Ok(event) => Ok(Incoming::Event(event)),
                Err(error) => {
                    tracing::warn!(%error, "ignoring a message that is not a valid event");
                    Ok(Incoming::Nothing)
                }
            },
            Message::Close(frame) => Err(AttemptError::lost(match frame {
                Some(frame) if !frame.reason.is_empty() => format!("closed: {}", frame.reason),
                Some(frame) => format!("closed with code {}", frame.code),
                None => "closed by the service".into(),
            })),
            _ => Ok(Incoming::Nothing),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_is_derived_from_the_resource_address() {
        let wanted = "wss://res.services.ai.azure.com/mai/v1/realtime?intent=transcription";
        for text in [
            "https://res.services.ai.azure.com",
            " https://res.services.ai.azure.com/ ",
            "https://res.services.ai.azure.com/some/project",
            "wss://res.services.ai.azure.com",
        ] {
            assert_eq!(text.parse::<Endpoint>().unwrap().to_string(), wanted);
        }
    }

    #[test]
    fn unencrypted_is_only_for_this_machine() {
        assert!("http://127.0.0.1:9000".parse::<Endpoint>().is_ok());
        assert!("http://res.services.ai.azure.com".parse::<Endpoint>().is_err());
        assert!("res.services.ai.azure.com".parse::<Endpoint>().is_err());
        assert!("".parse::<Endpoint>().is_err());
    }
}
