//! OpenAI-compatible chat completions implementation of the report narrator.
use super::narrative_http as http;
use crate::ports::{NarrativeCfg, Narrator};
use reqwest::Client;
use serde::Deserialize;
use std::sync::Arc;

pub(super) fn build(config: &NarrativeCfg, url: &str) -> anyhow::Result<Arc<dyn Narrator>> {
    Ok(Arc::new(ChatNarrator {
        client: http::client(config)?,
        endpoint: http::v1_endpoint(url, "chat/completions"),
        model: config.model.clone().unwrap_or_default(),
        max_tokens: config.max_tokens,
        api_key: http::api_key(config),
    }))
}

struct ChatNarrator {
    client: Client,
    endpoint: String,
    model: String,
    max_tokens: u32,
    api_key: Option<String>,
}

#[async_trait::async_trait]
impl Narrator for ChatNarrator {
    async fn narrate(&self, prompt: &str) -> Result<String, String> {
        let mut request = self.client.post(&self.endpoint).json(&serde_json::json!({
            "model": self.model,
            "messages": [{ "role": "user", "content": prompt }],
            "stream": false,
            "max_tokens": self.max_tokens,
        }));
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response: Completion = http::json(request).await?;
        response
            .choices
            .iter()
            .filter_map(|choice| choice.message.content.as_deref())
            .find_map(|content| http::text(content).ok())
            .ok_or_else(|| "narrative provider returned no text".into())
    }
}

#[derive(Deserialize)]
struct Completion {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    content: Option<String>,
}
