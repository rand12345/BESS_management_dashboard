//! Anthropic Messages implementation of the report narrator.
use super::narrative_http as http;
use crate::ports::{NarrativeCfg, Narrator};
use reqwest::{header::HeaderValue, Client};
use serde::Deserialize;
use std::sync::Arc;

pub(super) fn build(config: &NarrativeCfg, url: &str) -> anyhow::Result<Arc<dyn Narrator>> {
    let key =
        http::api_key(config).ok_or_else(|| anyhow::anyhow!("Anthropic API key is unavailable"))?;
    let mut api_key =
        HeaderValue::from_str(&key).map_err(|_| anyhow::anyhow!("Invalid Anthropic API key"))?;
    api_key.set_sensitive(true);
    Ok(Arc::new(MessagesNarrator {
        client: http::client(config)?,
        endpoint: http::v1_endpoint(url, "messages"),
        model: config.model.clone().unwrap_or_default(),
        max_tokens: config.max_tokens,
        api_key,
    }))
}

struct MessagesNarrator {
    client: Client,
    endpoint: String,
    model: String,
    max_tokens: u32,
    api_key: HeaderValue,
}

#[async_trait::async_trait]
impl Narrator for MessagesNarrator {
    async fn narrate(&self, prompt: &str) -> Result<String, String> {
        let response: Message = http::json(
            self.client
                .post(&self.endpoint)
                .header("x-api-key", self.api_key.clone())
                .header("anthropic-version", "2023-06-01")
                .json(&serde_json::json!({
                    "model": self.model,
                    "messages": [{ "role": "user", "content": prompt }],
                    "max_tokens": self.max_tokens,
                })),
        )
        .await?;
        let text = response
            .content
            .iter()
            .filter_map(|block| match block {
                Block::Text { text } => http::text(text).ok(),
                Block::Other => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        http::text(&text)
    }
}

#[derive(Deserialize)]
struct Message {
    content: Vec<Block>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Block {
    Text {
        text: String,
    },
    #[serde(other)]
    Other,
}
