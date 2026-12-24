use crate::config::ProviderConfig;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::Agent;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    max_tokens: u32,
    temperature: f32,
    stream: bool,
}

#[derive(Deserialize)]
struct StreamChunk {
    choices: Option<Vec<StreamChoice>>,
}

#[derive(Deserialize)]
struct StreamChoice {
    delta: Option<StreamDelta>,
}

#[derive(Deserialize)]
struct StreamDelta {
    content: Option<String>,
}

fn build_agent() -> Agent {
    Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(12)))
        .timeout_recv_body(Some(Duration::from_secs(120)))
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls) // Uses Windows Schannel
                .root_certs(RootCerts::PlatformVerifier) // Uses Windows OS root certificate store
                .build(),
        )
        .build()
        .new_agent()
}

/// Streams a chat completion from any OpenAI-compatible `/v1/chat/completions` endpoint.
pub fn stream_chat_completion<F>(
    provider: &ProviderConfig,
    messages: &[ChatMessage],
    cancel: &AtomicBool,
    mut on_chunk: F,
) -> Result<(), String>
where
    F: FnMut(&str),
{
    if provider.api_key.trim().is_empty() || provider.api_key.starts_with("YOUR_") {
        return Err(format!(
            "API key not configured for '{}'. Open Settings or config.toml to add your key.",
            provider.name
        ));
    }

    let url = format!(
        "{}/chat/completions",
        provider.base_url.trim_end_matches('/')
    );

    let payload = ChatRequest {
        model: &provider.model,
        messages,
        max_tokens: provider.max_tokens,
        temperature: provider.temperature,
        stream: true,
    };

    let agent = build_agent();
    let response = agent
        .post(&url)
        .header("Authorization", &format!("Bearer {}", provider.api_key.trim()))
        .header("Accept", "text/event-stream")
        .send_json(&payload)
        .map_err(|e| match e {
            ureq::Error::StatusCode(code) => format!("HTTP {code} from {} ({})", provider.name, url),
            other => format!("Network error ({}): {other}", provider.name),
        })?;

    let reader = BufReader::new(response.into_body().into_reader());
    for line_res in reader.lines() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let line = match line_res {
            Ok(l) => l,
            Err(e) => {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                return Err(format!("Stream interrupted: {e}"));
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(':') {
            continue;
        }
        let Some(data) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }

        if let Ok(chunk) = serde_json::from_str::<StreamChunk>(data) {
            if let Some(choices) = chunk.choices {
                if let Some(first) = choices.first() {
                    if let Some(delta) = &first.delta {
                        if let Some(content) = &delta.content {
                            if !content.is_empty() {
                                on_chunk(content);
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(())
}
