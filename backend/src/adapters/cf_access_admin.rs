//! Cloudflare Access allow-list sync (admin panel). Implements the
//! `AccessPolicySync` port: when an admin edits `users.toml`, the
//! public gate's allow policy is updated to the same email set so a newly
//! added homeowner can actually reach the login — and a removed one cannot.
//!
//! Auth is the Global API Key (X-Auth-Email + X-Auth-Key); the key is a secret,
//! read from the environment and never logged. The account and application ids
//! come from `[cf_access]` in `users.toml` (not secret). The policy is
//! discovered fresh on each call (no stored policy id to go stale): we GET the
//! app's policies, pick the first `allow` policy, and PUT its email list.
use crate::ports::AccessPolicySync;
use serde_json::{json, Value};

const API_BASE: &str = "https://api.cloudflare.com/client/v4";

pub struct CfAccessAdmin {
    client: reqwest::Client,
    base: String,
    account_id: String,
    app_id: String,
    api_email: String,
    api_key: String,
}

impl CfAccessAdmin {
    /// Build a sync client for the given account/app, taking the Global API Key
    /// credentials from `CF_API_EMAIL` and `CF_API_KEY`. Returns `None` (sync
    /// disabled) when either credential is absent, so a box without the secret
    /// simply runs file-only.
    pub fn from_env(account_id: &str, app_id: &str) -> Option<Self> {
        let api_email = std::env::var("CF_API_EMAIL").ok().filter(|s| !s.trim().is_empty())?;
        let api_key = std::env::var("CF_API_KEY").ok().filter(|s| !s.trim().is_empty())?;
        let client = reqwest::Client::builder().https_only(true).build().ok()?;
        Some(Self {
            client,
            base: API_BASE.to_string(),
            account_id: account_id.to_string(),
            app_id: app_id.to_string(),
            api_email: api_email.trim().to_string(),
            api_key: api_key.trim().to_string(),
        })
    }

    fn policies_url(&self) -> String {
        format!("{}/accounts/{}/access/apps/{}/policies", self.base, self.account_id, self.app_id)
    }
}

/// The request body for an allow policy over `emails`, matching the shape used
/// when the app was first created.
fn policy_body(name: &str, emails: &[String]) -> Value {
    json!({
        "name": name,
        "decision": "allow",
        "include": emails.iter().map(|e| json!({ "email": { "email": e } })).collect::<Vec<_>>(),
    })
}

/// From a Cloudflare `list policies` response, pick the first `allow` policy and
/// return its `(id, name)`. `name` is reused on update so the policy keeps its
/// label. Returns `None` if the response has no allow policy.
fn pick_allow_policy(list: &Value) -> Option<(String, String)> {
    let results = list.get("result")?.as_array()?;
    for policy in results {
        if policy.get("decision").and_then(Value::as_str) == Some("allow") {
            let id = policy.get("id").and_then(Value::as_str)?.to_string();
            let name = policy.get("name").and_then(Value::as_str).unwrap_or("Allow dashboard owners").to_string();
            return Some((id, name));
        }
    }
    None
}

/// Join a Cloudflare response's `errors[].message` for a log/return string.
/// Never includes credentials — only the API's own error text.
fn cf_errors(body: &Value) -> String {
    body.get("errors")
        .and_then(Value::as_array)
        .map(|errs| {
            errs.iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; ")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "no error detail".to_string())
}

#[async_trait::async_trait]
impl AccessPolicySync for CfAccessAdmin {
    async fn set_allowed_emails(&self, emails: &[String]) -> Result<(), String> {
        let list = self
            .client
            .get(self.policies_url())
            .header("X-Auth-Email", &self.api_email)
            .header("X-Auth-Key", &self.api_key)
            .send()
            .await
            .map_err(|e| format!("listing access policies: {e}"))?;
        let status = list.status();
        let list: Value = list.json().await.map_err(|e| format!("parsing policy list: {e}"))?;
        if !status.is_success() || list.get("success").and_then(Value::as_bool) != Some(true) {
            return Err(format!("cloudflare rejected policy list ({status}): {}", cf_errors(&list)));
        }
        let (policy_id, name) =
            pick_allow_policy(&list).ok_or_else(|| "no allow policy found on the access app".to_string())?;

        let resp = self
            .client
            .put(format!("{}/{}", self.policies_url(), policy_id))
            .header("X-Auth-Email", &self.api_email)
            .header("X-Auth-Key", &self.api_key)
            .json(&policy_body(&name, emails))
            .send()
            .await
            .map_err(|e| format!("updating access policy: {e}"))?;
        let status = resp.status();
        let body: Value = resp.json().await.map_err(|e| format!("parsing policy update: {e}"))?;
        if !status.is_success() || body.get("success").and_then(Value::as_bool) != Some(true) {
            return Err(format!("cloudflare rejected policy update ({status}): {}", cf_errors(&body)));
        }
        tracing::info!("cloudflare access allow-list synced to {} email(s)", emails.len());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_body_has_decision_and_one_include_per_email() {
        let emails = vec!["a@example.org".to_string(), "b@example.net".to_string()];
        let body = policy_body("Allow dashboard owners", &emails);
        assert_eq!(body["decision"], "allow");
        assert_eq!(body["name"], "Allow dashboard owners");
        let include = body["include"].as_array().unwrap();
        assert_eq!(include.len(), 2);
        assert_eq!(include[0]["email"]["email"], "a@example.org");
        assert_eq!(include[1]["email"]["email"], "b@example.net");
        // Empty allow-list still produces a well-formed (empty) include array.
        assert_eq!(policy_body("x", &[])["include"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn pick_allow_policy_finds_the_allow_decision() {
        let list = json!({
            "success": true,
            "result": [
                { "id": "p-deny", "decision": "deny", "name": "Block" },
                { "id": "p-allow", "decision": "allow", "name": "Allow dashboard owners" }
            ]
        });
        assert_eq!(
            pick_allow_policy(&list),
            Some(("p-allow".to_string(), "Allow dashboard owners".to_string()))
        );
        // A name is optional — a sensible default is substituted.
        let no_name = json!({ "result": [ { "id": "p", "decision": "allow" } ] });
        assert_eq!(pick_allow_policy(&no_name), Some(("p".to_string(), "Allow dashboard owners".to_string())));
        // No allow policy → None.
        assert_eq!(pick_allow_policy(&json!({ "result": [] })), None);
        assert_eq!(pick_allow_policy(&json!({})), None);
    }

    #[test]
    fn cf_errors_joins_messages_without_panicking() {
        let body = json!({ "errors": [ { "code": 1, "message": "bad" }, { "message": "worse" } ] });
        assert_eq!(cf_errors(&body), "bad; worse");
        assert_eq!(cf_errors(&json!({})), "no error detail");
        assert_eq!(cf_errors(&json!({ "errors": [] })), "no error detail");
    }
}
