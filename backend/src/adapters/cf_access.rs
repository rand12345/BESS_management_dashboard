//! Cloudflare Access JWT verification for trusted proxy ingress.
//!
//! cloudflared reaches the origin over loopback, so on `Ingress::Loopback` the
//! `Cf-Access-Jwt-Assertion` header carries a short-lived RS256 JWT minted by
//! Cloudflare Access. We verify its signature against the team's rotating JWKS
//! (`https://<team_domain>/cdn-cgi/access/certs`), check the audience and
//! issuer, and return the verified `email` claim for [`super::auth::AuthConfig::resolve_user`].
//!
//! This is the production replacement for the dev-only
//! `trust_unverified_headers` path: it never trusts a header the edge could not
//! have signed, and it fails closed — any error means "no identity".
use std::sync::RwLock;
use std::time::{Duration, Instant};

use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;

/// How long a fetched JWKS is trusted before a refetch. Cloudflare rotates
/// signing keys roughly every six weeks, so an hour is comfortably fresh and
/// still recovers from a rotation within the hour on an unknown `kid`.
const JWKS_TTL: Duration = Duration::from_secs(3600);

/// One RSA signing key as published by the Access certs endpoint.
#[derive(Debug, Clone, Deserialize)]
struct Jwk {
    kid: String,
    n: String,
    e: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

/// The identity and optional session timestamp we consume. Signature, `aud`, `iss` and `exp` are validated
/// by [`Validation`] independently of this struct.
#[derive(Debug, Deserialize)]
struct Claims {
    email: String,
    iat: Option<i64>,
}

#[derive(Debug)]
pub struct VerifiedIdentity {
    pub email: String,
    pub issued_at_ms: Option<i64>,
}

/// Verifies Cloudflare Access assertions against a team's JWKS, caching keys.
pub struct CfAccessVerifier {
    audience: String,
    issuer: String,
    certs_url: String,
    http: reqwest::Client,
    cache: RwLock<Option<(Instant, Jwks)>>,
}

impl CfAccessVerifier {
    /// `team_domain` is the bare Access domain, e.g. `team.cloudflareaccess.com`
    /// (a scheme or trailing slash, if present, is tolerated). `audience` is the
    /// Access application's AUD tag.
    pub fn new(team_domain: &str, audience: &str) -> Self {
        let host = team_domain
            .trim()
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/');
        Self {
            audience: audience.to_owned(),
            issuer: format!("https://{host}"),
            certs_url: format!("https://{host}/cdn-cgi/access/certs"),
            http: reqwest::Client::new(),
            cache: RwLock::new(None),
        }
    }

    /// Verify a token and return its email and session timestamp, or explain why
    /// it was rejected. The caller must treat any `Err` as "no identity".
    pub async fn verify(&self, token: &str) -> Result<VerifiedIdentity, String> {
        let header = decode_header(token).map_err(|e| format!("malformed jwt header: {e}"))?;
        let kid = header.kid.ok_or_else(|| "jwt header has no kid".to_string())?;

        if let Some(key) = self.cached_key(&kid) {
            return self.verify_with_key(token, &key);
        }
        // Unknown or stale kid: refetch once (keys may have rotated) and retry.
        self.refresh().await?;
        let key = self
            .cached_key(&kid)
            .ok_or_else(|| format!("no signing key for kid {kid}"))?;
        self.verify_with_key(token, &key)
    }

    /// Look up a decoding key by `kid`, but only from a still-fresh cache.
    fn cached_key(&self, kid: &str) -> Option<DecodingKey> {
        let guard = self.cache.read().unwrap();
        let (fetched, jwks) = guard.as_ref()?;
        if fetched.elapsed() >= JWKS_TTL {
            return None;
        }
        let jwk = jwks.keys.iter().find(|k| k.kid == kid)?;
        DecodingKey::from_rsa_components(&jwk.n, &jwk.e).ok()
    }

    async fn refresh(&self) -> Result<(), String> {
        let jwks: Jwks = self
            .http
            .get(&self.certs_url)
            .send()
            .await
            .map_err(|e| format!("fetching jwks: {e}"))?
            .error_for_status()
            .map_err(|e| format!("jwks endpoint status: {e}"))?
            .json()
            .await
            .map_err(|e| format!("parsing jwks: {e}"))?;
        *self.cache.write().unwrap() = Some((Instant::now(), jwks));
        Ok(())
    }

    /// Pure verification step: RS256 signature + audience + issuer + expiry.
    fn verify_with_key(&self, token: &str, key: &DecodingKey) -> Result<VerifiedIdentity, String> {
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&[self.audience.as_str()]);
        validation.set_issuer(&[self.issuer.as_str()]);
        validation.set_required_spec_claims(&["exp", "aud", "iss"]);
        let data =
            decode::<Claims>(token, key, &validation).map_err(|e| format!("jwt rejected: {e}"))?;
        Ok(VerifiedIdentity { email: data.claims.email, issued_at_ms: data.claims.iat.and_then(|v| v.checked_mul(1000)) })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use jsonwebtoken::{encode, EncodingKey, Header};

    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use rsa::{pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts, RsaPrivateKey};
    use std::sync::OnceLock;

    fn test_keypair() -> &'static RsaPrivateKey {
        static KEY: OnceLock<RsaPrivateKey> = OnceLock::new();
        KEY.get_or_init(|| RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap())
    }

    fn public_components() -> (String, String) {
        let key = test_keypair();
        (URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()), URL_SAFE_NO_PAD.encode(key.e().to_bytes_be()))
    }

    const TEAM: &str = "team.cloudflareaccess.com";
    const AUD: &str = "test-application-aud";

    #[derive(serde::Serialize)]
    struct FullClaims {
        email: String,
        aud: String,
        iss: String,
        exp: usize,
        iat: Option<i64>,
    }

    fn unix_now() -> usize {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as usize
    }

    fn sign(email: &str, aud: &str, iss: &str, exp: usize) -> String {
        let der = test_keypair().to_pkcs1_der().unwrap();
        let key = EncodingKey::from_rsa_der(der.as_bytes());
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test-kid".to_string());
        encode(
            &header,
            &FullClaims {
                email: email.to_string(),
                aud: aud.to_string(),
                iss: iss.to_string(),
                exp,
                iat: Some(1234),
            },
            &key,
        )
        .unwrap()
    }

    fn verifier() -> CfAccessVerifier {
        CfAccessVerifier::new(TEAM, AUD)
    }

    fn public_key() -> DecodingKey {
        let (n, e) = public_components();
        DecodingKey::from_rsa_components(&n, &e).unwrap()
    }

    pub(crate) fn fixture(email: &str) -> (CfAccessVerifier, String) {
        let v = verifier();
        let (n, e) = public_components();
        *v.cache.write().unwrap() = Some((Instant::now(), Jwks {
            keys: vec![Jwk { kid: "test-kid".into(), n, e }],
        }));
        let token = sign(email, AUD, "https://team.cloudflareaccess.com", unix_now() + 3600);
        (v, token)
    }
    #[tokio::test]
    async fn verify_returns_iat_in_milliseconds() {
        let (v, token) = fixture("owner@example.com");
        let result = v.verify(&token).await.unwrap();
        assert_eq!(result.email, "owner@example.com");
        assert_eq!(result.issued_at_ms, Some(1_234_000));
        let claims: Claims = serde_json::from_str(r#"{"email":"a@b"}"#).unwrap();
        assert_eq!(claims.iat, None);
    }

    #[test]
    fn accepts_a_well_formed_token_and_returns_its_email() {
        let v = verifier();
        let token = sign(
            "owner@example.com",
            AUD,
            "https://team.cloudflareaccess.com",
            unix_now() + 3600,
        );
        assert_eq!(
            v.verify_with_key(&token, &public_key()).unwrap().email,
            "owner@example.com"
        );
    }

    #[test]
    fn rejects_a_wrong_audience() {
        let v = verifier();
        let token = sign(
            "owner@example.com",
            "some-other-app",
            "https://team.cloudflareaccess.com",
            unix_now() + 3600,
        );
        assert!(v.verify_with_key(&token, &public_key()).is_err());
    }

    #[test]
    fn rejects_a_wrong_issuer() {
        let v = verifier();
        let token = sign(
            "owner@example.com",
            AUD,
            "https://other-team.cloudflareaccess.com",
            unix_now() + 3600,
        );
        assert!(v.verify_with_key(&token, &public_key()).is_err());
    }

    #[test]
    fn rejects_an_expired_token() {
        let v = verifier();
        let token = sign(
            "owner@example.com",
            AUD,
            "https://team.cloudflareaccess.com",
            unix_now() - 3600,
        );
        assert!(v.verify_with_key(&token, &public_key()).is_err());
    }

    #[test]
    fn rejects_a_tampered_signature() {
        let v = verifier();
        let mut token = sign(
            "owner@example.com",
            AUD,
            "https://team.cloudflareaccess.com",
            unix_now() + 3600,
        );
        let signature_start = token.rfind('.').unwrap() + 1;
        let replacement = if token.as_bytes()[signature_start] == b'A' { "B" } else { "A" };
        token.replace_range(signature_start..signature_start + 1, replacement);
        assert!(v.verify_with_key(&token, &public_key()).is_err());
    }

    #[test]
    fn new_normalises_a_team_domain_with_scheme_and_slash() {
        let v = CfAccessVerifier::new("https://team.cloudflareaccess.com/", AUD);
        assert_eq!(v.issuer, "https://team.cloudflareaccess.com");
        assert_eq!(
            v.certs_url,
            "https://team.cloudflareaccess.com/cdn-cgi/access/certs"
        );
    }

    #[test]
    fn cached_key_selects_by_kid_while_fresh() {
        let v = verifier();
        *v.cache.write().unwrap() = Some((
            Instant::now(),
            Jwks {
                keys: vec![Jwk {
                    kid: "k1".to_string(),
                    // Valid base64url; only key selection is under test here.
                    n: "AQAB".to_string(),
                    e: "AQAB".to_string(),
                }],
            },
        ));
        assert!(v.cached_key("k1").is_some());
        assert!(v.cached_key("missing").is_none());
    }

    #[test]
    fn cached_key_ignores_a_stale_entry() {
        let v = verifier();
        let stale = Instant::now()
            .checked_sub(JWKS_TTL + Duration::from_secs(1))
            .expect("test clock is far enough from the epoch");
        *v.cache.write().unwrap() = Some((
            stale,
            Jwks {
                keys: vec![Jwk {
                    kid: "k1".to_string(),
                    n: "AQAB".to_string(),
                    e: "AQAB".to_string(),
                }],
            },
        ));
        assert!(v.cached_key("k1").is_none());
    }
}
