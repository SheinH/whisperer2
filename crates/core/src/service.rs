//! Where the service settings and the API key come from.
//!
//! Each value is looked up in the environment first, then in this app's own settings, then in
//! those of the original Whisperer, so that moving over takes no setup.

use std::time::Duration;

use whisperer_transcription::ServiceConfig;

use crate::config::Service;

const KEYCHAIN_SERVICE: &str = "com.sheinhtike.whisperer2";
const KEYCHAIN_USER: &str = "azure-mai-api-key";

/// Reads a setting of the original app by name.
pub type LegacySettings = fn(&str) -> Option<String>;

fn first(candidates: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    candidates.into_iter().flatten().map(|value| value.trim().to_owned()).find(|v| !v.is_empty())
}

fn from_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// May block on a system prompt, so not for the main thread.
pub fn load_api_key(legacy: LegacySettings) -> Option<String> {
    let candidates: [&dyn Fn() -> Option<String>; 3] =
        [&|| from_env("AZURE_MAI_API_KEY"), &stored_api_key, &|| legacy("azureMaiApiKey")];
    first(candidates.into_iter().map(|read| read()))
}

fn stored_api_key() -> Option<String> {
    match entry().and_then(|entry| entry.get_password()) {
        Ok(key) => Some(key),
        Err(keyring::Error::NoEntry) => None,
        Err(error) => {
            tracing::warn!(%error, "could not read the API key from the credential store");
            None
        }
    }
}

pub fn store_api_key(key: &str) -> Result<(), String> {
    entry()
        .and_then(|entry| entry.set_password(key.trim()))
        .map_err(|error| format!("could not save the API key: {error}"))
}

fn entry() -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_USER)
}

/// Fills in what the config file leaves out.
pub fn resolve(service: &Service, legacy: LegacySettings) -> Service {
    let pick = |env: &str, own: &str, old: &str| {
        first([from_env(env), Some(own.to_owned()), legacy(old)]).unwrap_or_default()
    };
    Service {
        endpoint: pick("AZURE_MAI_ENDPOINT", &service.endpoint, "azureMaiEndpoint"),
        deployment: pick(
            "AZURE_MAI_DEPLOYMENT_NAME",
            &service.deployment,
            "azureMaiDeploymentName",
        ),
        language: pick("AZURE_MAI_LANGUAGE", &service.language, "azureMaiLanguage"),
        final_timeout_ms: service.final_timeout_ms,
    }
}

/// `Err` says what is missing, in words for the user.
pub fn service_config(
    service: &Service,
    api_key: Option<&str>,
    legacy: LegacySettings,
) -> Result<ServiceConfig, String> {
    let service = resolve(service, legacy);
    let mut missing = Vec::new();
    if service.endpoint.is_empty() {
        missing.push("the endpoint");
    }
    if service.deployment.is_empty() {
        missing.push("the deployment name");
    }
    if api_key.is_none() {
        missing.push("the API key");
    }
    let (Some(api_key), true) = (api_key, missing.is_empty()) else {
        return Err(format!("not set up yet: add {} in Settings", missing.join(" and ")));
    };
    Ok(ServiceConfig {
        endpoint: service.endpoint.parse().map_err(|error| format!("{error}"))?,
        api_key: api_key.to_owned(),
        deployment: service.deployment,
        language: Some(service.language).filter(|language| !language.is_empty()),
        final_timeout: Duration::from_millis(service.final_timeout_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_missing() {
        let error = service_config(&Service::default(), None, |_| None).unwrap_err();
        assert!(error.contains("endpoint") && error.contains("API key"), "{error}");
    }

    #[test]
    fn own_settings_win_over_those_of_the_original_app() {
        let legacy: LegacySettings = |key| Some(format!("https://old.example/{key}"));
        let own = Service { endpoint: "https://new.example".into(), ..Default::default() };
        let config = service_config(&own, Some("key"), legacy).unwrap();
        assert!(config.endpoint.to_string().contains("new.example"));
        assert_eq!(config.deployment, "https://old.example/azureMaiDeploymentName");
    }
}
