//! Ollama native generate API implementation of the report narrator.
use super::narrative_http as http;
use crate::ports::{NarrativeCfg, Narrator};
use reqwest::Client;
use serde::Deserialize;
use std::sync::Arc;

pub(super) fn build(config: &NarrativeCfg, url: &str) -> anyhow::Result<Arc<dyn Narrator>> {
    Ok(Arc::new(OllamaNarrator {
        client: http::client(config)?,
        endpoint: format!("{url}/api/generate"),
        model: config.model.clone().unwrap_or_default(),
        max_tokens: config.max_tokens,
        api_key: http::api_key(config),
    }))
}

struct OllamaNarrator {
    client: Client,
    endpoint: String,
    model: String,
    max_tokens: u32,
    api_key: Option<String>,
}

#[async_trait::async_trait]
impl Narrator for OllamaNarrator {
    async fn narrate(&self, prompt: &str) -> Result<String, String> {
        let mut request = self.client.post(&self.endpoint).json(&serde_json::json!({
            "model": self.model,
            "prompt": prompt,
            "stream": false,
            // Some reasoning models exhaust the deadline with thinking enabled.
            "think": false,
            "keep_alive": "30m",
            "options": { "num_predict": self.max_tokens, "temperature": 0.2 },
        }));
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response: GenerateResponse = http::json(request).await?;
        http::text(&response.response)
    }
}

#[derive(Deserialize)]
struct GenerateResponse {
    response: String,
}
