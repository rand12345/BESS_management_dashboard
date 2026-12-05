//! Shared transport for narrative providers. Errors omit upstream body and
//! request details because gateways can echo credentials.
use crate::{domain::resolve_secret, ports::NarrativeCfg};
use reqwest::{Client, RequestBuilder};
use serde::de::DeserializeOwned;
use std::time::Duration;

pub(super) fn client(config: &NarrativeCfg) -> anyhow::Result<Client> {
    Ok(Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(config.timeout_secs))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

pub(super) fn api_key(config: &NarrativeCfg) -> Option<String> {
    config
        .api_key
        .as_deref()
        .map(resolve_secret)
        .filter(|key| !key.trim().is_empty())
}

pub(super) async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, String> {
    let response = request.send().await.map_err(transport_error)?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("narrative provider returned HTTP {status}"));
    }
    let body = response.bytes().await.map_err(transport_error)?;
    serde_json::from_slice(&body).map_err(|_| "invalid narrative response".into())
}

fn transport_error(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "narrative provider timed out".into()
    } else {
        "narrative provider request failed".into()
    }
}

pub(super) fn text(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        Err("narrative provider returned no text".into())
    } else {
        Ok(value.to_owned())
    }
}

pub(super) fn v1_endpoint(url: &str, path: &str) -> String {
    format!("{}/v1/{path}", url.strip_suffix("/v1").unwrap_or(url))
}
