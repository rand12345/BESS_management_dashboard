//! Identity and request context predicates for route and stream authorization.
use crate::ports::{AuthMode, AuthSettings, CfAccessCfg, LegacyAdmin};
use anyhow::Context;
use std::net::{IpAddr, Ipv4Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role { Admin, SiteOwner, ReadOnly }

/// Which sites an identity may act on. All includes fleet-wide read-only viewers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope { All, Sites(Vec<String>) }

/// Ingress classified from the TCP peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ingress { Loopback, AdminNetwork, Other }

#[derive(Clone, Debug)]
pub struct AuthContext {
    pub identity: Option<String>,
    pub role: Role,
    pub scope: Scope,
    pub ingress: Ingress,
    /// Preferred display order of site ids (the viewer's own site first), taken
    /// from the config order of their `sites` list. Display only — authorization
    /// never consults it (see [`AuthContext::can_read_site`]).
    pub site_order: Vec<String>,
}

impl AuthContext {
    pub fn is_admin(&self) -> bool { self.role == Role::Admin }

    pub fn is_fleet_wide(&self) -> bool { self.is_admin() || matches!(self.scope, Scope::All) }

    /// Admin and All scope may read every site; otherwise require an explicit site.
    pub fn can_read_site(&self, site: &str) -> bool {
        self.is_admin() || match &self.scope {
            Scope::All => true,
            Scope::Sites(sites) => sites.iter().any(|id| id == site),
        }
    }

    /// Admin may write any site; site owners may write only within their scope.
    pub fn can_write_site(&self, site: &str) -> bool {
        self.is_admin() || (self.role == Role::SiteOwner && self.can_read_site(site))
    }

    pub fn visible_site(&self, site: &str) -> bool { self.can_read_site(site) }
}

/// A tiny IPv4-only CIDR matcher.
#[derive(Clone, Copy, Debug)]
pub struct Cidr { base: u32, mask: u32 }

impl Cidr {
    pub fn parse(s: &str) -> Result<Cidr, String> {
        let (address, prefix) = s.split_once('/')
            .ok_or_else(|| format!("invalid IPv4 CIDR {s:?}: expected address/prefix"))?;
        let ip: Ipv4Addr = address.parse()
            .map_err(|_| format!("invalid IPv4 CIDR {s:?}: invalid IPv4 address"))?;
        if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("invalid IPv4 CIDR {s:?}: prefix must be an integer from 0 to 32"));
        }
        let prefix: u32 = prefix.parse()
            .map_err(|_| format!("invalid IPv4 CIDR {s:?}: prefix must be an integer from 0 to 32"))?;
        if prefix > 32 {
            return Err(format!("invalid IPv4 CIDR {s:?}: prefix exceeds 32"));
        }
        let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
        Ok(Cidr { base: u32::from(ip) & mask, mask })
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & self.mask == self.base
    }
}

/// Loopback takes precedence, even when an operator configures a wider admin range.
pub fn classify_ingress(peer: IpAddr, admin_cidrs: &[Cidr]) -> Ingress {
    if peer.is_loopback() {
        Ingress::Loopback
    } else if matches!(peer, IpAddr::V4(ip) if admin_cidrs.iter().any(|cidr| cidr.contains(ip))) {
        Ingress::AdminNetwork
    } else {
        Ingress::Other
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct AuthConfig {
    #[serde(default)]
    pub auth: Option<AuthSettings>,
    #[serde(default, skip_serializing, rename = "tailnet")]
    pub(crate) legacy_admin: Option<LegacyAdmin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cf_access: Option<CfAccessCfg>,
    #[serde(default)]
    pub users: Vec<UserCfg>,
}

fn legacy_admin_cidr() -> String { "100.64.0.0/10".into() }

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct UserCfg {
    pub email: String,
    /// Admin rows are downgraded: email must never grant admin.
    pub role: Role,
    #[serde(default)]
    pub sites: Vec<String>,
}

impl AuthConfig {
    /// Missing files are allowed; present but unreadable or invalid files are errors.
    pub fn load(path: &std::path::Path) -> anyhow::Result<AuthConfig> {
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error).with_context(|| format!("reading auth config {}", path.display())),
        };
        toml::from_str(&contents).with_context(|| format!("parsing auth config {}", path.display()))
    }

    /// Explicit auth settings win over the legacy network alias.
    pub fn configure(&mut self, settings: Option<AuthSettings>, alias: Option<LegacyAdmin>) -> anyhow::Result<()> {
        let legacy = alias.or(self.legacy_admin.take());
        self.auth = settings.or(self.auth.take()).or_else(|| legacy.map(|legacy| {
            let mut cidr = legacy.admin_cidr.unwrap_or_else(legacy_admin_cidr);
            let invalid_cidr = Cidr::parse(&cidr).is_err();
            if invalid_cidr {
                cidr = legacy_admin_cidr();
            }
            let trust_loopback_proxy = self.cf_access.is_some();
            let message = if trust_loopback_proxy {
                "Deprecated [tailnet] mapping enabled loopback-proxy trust because [cf_access] is configured."
            } else {
                "Deprecated [tailnet] mapping selected network mode."
            };
            tracing::warn!(
                used_default_for_invalid_cidr = invalid_cidr,
                "{message} Replace [tailnet] with:\n[auth]\nmode = \"network\"\nadmin_cidrs = [{cidr:?}]\ntrust_loopback_proxy = {trust_loopback_proxy}"
            );
            AuthSettings { mode: AuthMode::Network, admin_cidrs: vec![cidr], trust_loopback_proxy }
        }));
        if let Some(config) = &self.auth {
            for cidr in &config.admin_cidrs {
                Cidr::parse(cidr).map_err(anyhow::Error::msg)?;
            }
        }
        Ok(())
    }

    pub fn mode(&self) -> AuthMode {
        self.auth.as_ref().map_or(AuthMode::Open, |settings| settings.mode)
    }

    pub fn admin_cidrs(&self) -> impl Iterator<Item = Cidr> + '_ {
        self.auth.iter().flat_map(|settings| &settings.admin_cidrs)
            .filter_map(|cidr| Cidr::parse(cidr).ok())
    }

    pub fn trusts_loopback_proxy(&self) -> bool {
        self.auth.as_ref().is_some_and(|settings| settings.trust_loopback_proxy)
    }

    pub fn open_access_warning(&self, bind: std::net::SocketAddr) -> bool {
        self.mode() == AuthMode::Open && !bind.ip().is_loopback()
    }

    pub fn network_without_admins(&self) -> bool {
        self.mode() == AuthMode::Network && self.admin_cidrs().next().is_none()
    }

    pub fn context(&self, ingress: Ingress, identity: Option<(String, Role, Scope)>) -> AuthContext {
        if self.mode() == AuthMode::Open {
            return AuthContext { identity: None, role: Role::Admin, scope: Scope::All, ingress, site_order: Vec::new() };
        }
        let mut context = if ingress == Ingress::Loopback && !self.trusts_loopback_proxy() {
            decide(Ingress::Other, None)
        } else {
            decide(ingress, identity)
        };
        context.ingress = ingress;
        context
    }

    pub fn resolve_user(&self, email: &str) -> Option<(Role, Scope)> {
        let email = email.to_lowercase();
        let user = self.users.iter().find(|user| user.email.to_lowercase() == email)?;
        let role = match user.role { Role::Admin => Role::ReadOnly, role => role };
        let scope = if user.sites.iter().any(|site| site == "*") {
            Scope::All
        } else {
            Scope::Sites(user.sites.clone())
        };
        Some((role, scope))
    }

    /// A user's explicitly-listed site ids in config order, with the `*`
    /// wildcard and blanks removed. Used only to order the WebSocket topology so
    /// a viewer's own site leads; it never affects authorization. Unknown email
    /// or none listed yields an empty order (no preference).
    pub fn site_order(&self, email: &str) -> Vec<String> {
        let email = email.to_lowercase();
        self.users
            .iter()
            .find(|user| user.email.to_lowercase() == email)
            .map(|user| {
                user.sites
                    .iter()
                    .map(|site| site.trim().to_string())
                    .filter(|site| !site.is_empty() && site != "*")
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Every configured user email — the exact set the Cloudflare Access allow
    /// policy should contain. Order is preserved; duplicates are already
    /// rejected by [`Self::set_users`].
    pub fn all_emails(&self) -> Vec<String> {
        self.users.iter().map(|user| user.email.clone()).collect()
    }

    /// Validate a proposed user set from the admin editor and, if it is sound,
    /// replace `self.users`. An `admin` role is
    /// rejected here and can never be persisted via the panel. On any error the
    /// existing users are left untouched.
    pub fn set_users(&mut self, users: Vec<UserCfg>) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        let mut cleaned = Vec::with_capacity(users.len());
        for user in users {
            let email = user.email.trim().to_string();
            if email.is_empty() || !email.contains('@') {
                return Err(format!("invalid email {:?}", user.email));
            }
            if user.role == Role::Admin {
                return Err("the admin role is controlled by the access mode and cannot be assigned here".into());
            }
            if !seen.insert(email.to_lowercase()) {
                return Err(format!("duplicate email {email:?}"));
            }
            let sites: Vec<String> =
                user.sites.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            cleaned.push(UserCfg { email, role: user.role, sites });
        }
        self.users = cleaned;
        Ok(())
    }

    /// Atomically persist to `path` (temp file in the same directory, then
    /// rename) with a `0600` mode on Unix and a header documenting the
    /// access policy. Mirrors `TomlConfig::save`.
    pub fn save(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let body = toml::to_string_pretty(self)
            .with_context(|| format!("serializing auth config for {}", path.display()))?;
        let text = format!("{USERS_TOML_HEADER}{body}");
        let tmp = path.with_extension("toml.tmp");
        write_private(&tmp, text.as_bytes())
            .with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, path)
            .with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    }
}

/// Header preserved on every admin-panel write — the TOML serializer drops
/// comments, so the access policy is restated here each time.
const USERS_TOML_HEADER: &str = "\
# User roles and optional Cloudflare Access settings.
# Open mode grants full access to every client. Network mode grants
# admin access by TCP peer address. User roles cannot grant admin.

";

/// Write `bytes` to `path`, truncating, with mode `0600` on Unix.
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    // Windows uses the directory ACL for file access.
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

/// Compute the context enforced by REST, the admin panel, and WebSocket streams.
pub fn decide(ingress: Ingress, identity: Option<(String, Role, Scope)>) -> AuthContext {
    if ingress == Ingress::AdminNetwork {
        AuthContext { identity: None, role: Role::Admin, scope: Scope::All, ingress, site_order: Vec::new() }
    } else if let Some((email, role, scope)) = identity {
        // Keep Admin exclusive to the configured admin networks even if a caller bypasses resolve_user.
        let role = match role { Role::Admin => Role::ReadOnly, role => role };
        AuthContext { identity: Some(email), role, scope, ingress, site_order: Vec::new() }
    } else {
        // Anonymous LAN gets fleet-wide read-only access; anonymous loopback is denied.
        let (role, scope) = match ingress {
            Ingress::Other => (Role::ReadOnly, Scope::All),
            _ => (Role::ReadOnly, Scope::Sites(Vec::new())),
        };
        AuthContext { identity: None, role, scope, ingress, site_order: Vec::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_boundaries_and_prefixes() {
        let cidr = Cidr::parse("100.64.0.0/10").unwrap();
        for (address, expected) in [
            (Ipv4Addr::new(100, 63, 255, 255), false), (Ipv4Addr::new(100, 64, 0, 0), true),
            (Ipv4Addr::new(100, 127, 255, 255), true), (Ipv4Addr::new(100, 128, 0, 0), false),
        ] {
            assert_eq!(cidr.contains(address), expected, "{address}");
        }
        let all = Cidr::parse("192.0.2.1/0").unwrap();
        assert!(all.contains(Ipv4Addr::UNSPECIFIED));
        assert!(all.contains(Ipv4Addr::BROADCAST));
        let host = Cidr::parse("192.0.2.1/32").unwrap();
        assert!(host.contains(Ipv4Addr::new(192, 0, 2, 1)));
        assert!(!host.contains(Ipv4Addr::new(192, 0, 2, 2)));
        assert!(Cidr::parse("100.127.255.255/10").unwrap().contains(Ipv4Addr::new(100, 64, 0, 0)));
        for invalid in ["", "192.0.2.1", "192.0.2.1/33", "192.0.2.1/-1", "192.0.2.1/", "192.0.2.1/x", "192.0.2.1/10/2", "999.0.0.1/10", "::1/32"] {
            assert!(Cidr::parse(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn ingress_uses_tcp_address() {
        let cidr = [Cidr::parse(&legacy_admin_cidr()).unwrap()];
        for (address, expected) in [
            ("127.0.0.1", Ingress::Loopback), ("127.23.45.67", Ingress::Loopback),
            ("::1", Ingress::Loopback),
            ("192.0.2.1", Ingress::Other), ("2001:db8::1", Ingress::Other),
        ] {
            assert_eq!(classify_ingress(address.parse().unwrap(), &cidr), expected);
        }
        let tailnet = Ipv4Addr::new(100, 64, 0, 1);
        assert_eq!(classify_ingress(tailnet.into(), &cidr), Ingress::AdminNetwork);
        assert_eq!(classify_ingress(tailnet.to_ipv6_mapped().into(), &cidr), Ingress::Other);
        let all = Cidr::parse("0.0.0.0/0").unwrap();
        assert_eq!(classify_ingress("127.0.0.1".parse().unwrap(), &[all]), Ingress::Loopback);
    }

    #[test]
    fn deprecated_cidr_alias_enables_its_range_without_trusting_proxy_headers() {
        let mut cfg: AuthConfig = toml::from_str("[tailnet]\nadmin_cidr = '203.0.113.0/24'").unwrap();
        cfg.configure(None, None).unwrap();
        assert_eq!(cfg.mode(), AuthMode::Network);
        assert!(!cfg.trusts_loopback_proxy());
        let ranges: Vec<_> = cfg.admin_cidrs().collect();
        let peer = "203.0.113.5".parse().unwrap();
        assert!(cfg.context(classify_ingress(peer, &ranges), None).is_admin());
        let peer = "198.51.100.5".parse().unwrap();
        assert!(!cfg.context(classify_ingress(peer, &ranges), None).is_admin());
    }

    #[test]
    fn legacy_cidr_alias_trusts_loopback_when_access_is_configured() {
        let mut cfg: AuthConfig = toml::from_str(
            "[tailnet]\n[cf_access]\nteam_domain = 'access.example.com'\naud = 'example'",
        ).unwrap();
        cfg.configure(None, None).unwrap();
        assert_eq!(cfg.mode(), AuthMode::Network);
        assert!(cfg.trusts_loopback_proxy());
    }

    #[test]
    fn explicit_auth_overrides_legacy_with_access_configured() {
        let mut cfg: AuthConfig = toml::from_str(
            "[tailnet]\n[cf_access]\nteam_domain = 'access.example.com'\naud = 'example'",
        ).unwrap();
        let settings = toml::from_str("mode = 'network'\ntrust_loopback_proxy = false").unwrap();
        cfg.configure(Some(settings), None).unwrap();
        assert_eq!(cfg.mode(), AuthMode::Network);
        assert!(!cfg.trusts_loopback_proxy());
        assert!(cfg.network_without_admins());
    }

    #[test]
    fn open_access_warning_applies_only_to_non_loopback_open_binds() {
        let mut cfg = AuthConfig::default();
        assert!(!cfg.open_access_warning("127.0.0.1:8080".parse().unwrap()));
        assert!(!cfg.open_access_warning("[::1]:8080".parse().unwrap()));
        assert!(cfg.open_access_warning("0.0.0.0:8080".parse().unwrap()));
        assert!(cfg.open_access_warning("[::]:8080".parse().unwrap()));
        cfg.configure(Some(AuthSettings { mode: AuthMode::Network, ..Default::default() }), None).unwrap();
        assert!(!cfg.open_access_warning("0.0.0.0:8080".parse().unwrap()));
    }

    #[test]
    fn resolves_users_without_granting_admin() {
        let cfg = AuthConfig {
            users: vec![
                UserCfg { email: "Owner@Example.com".into(), role: Role::SiteOwner, sites: vec!["site-c".into()] },
                UserCfg { email: "viewer@example.com".into(), role: Role::ReadOnly, sites: vec!["*".into()] },
                UserCfg { email: "admin@example.com".into(), role: Role::Admin, sites: vec!["site-c".into()] },
            ],
            ..AuthConfig::default()
        };
        assert_eq!(cfg.resolve_user("OWNER@example.COM"), Some((Role::SiteOwner, Scope::Sites(vec!["site-c".into()]))));
        assert_eq!(cfg.resolve_user("viewer@example.com"), Some((Role::ReadOnly, Scope::All)));
        assert_eq!(cfg.resolve_user("admin@example.com"), Some((Role::ReadOnly, Scope::Sites(vec!["site-c".into()]))));
        assert_eq!(cfg.resolve_user("unknown@example.com"), None);
    }

    #[test]
    fn site_order_lists_explicit_sites_and_drops_wildcard() {
        let cfg = AuthConfig {
            users: vec![
                // Owner: Site A (site-a) first, then everything else.
                UserCfg { email: "Owner@Example.com".into(), role: Role::ReadOnly, sites: vec!["site-a".into(), "*".into()] },
                UserCfg { email: "one@example.com".into(), role: Role::ReadOnly, sites: vec!["site-c".into()] },
                UserCfg { email: "all@example.com".into(), role: Role::ReadOnly, sites: vec!["*".into()] },
            ],
            ..AuthConfig::default()
        };
        // Wildcard is dropped; explicit order (and case-insensitive email) preserved.
        assert_eq!(cfg.site_order("owner@example.com"), vec!["site-a".to_string()]);
        // Scope is still fleet-wide for the owner — ordering never changes auth.
        assert_eq!(cfg.resolve_user("owner@example.com").unwrap().1, Scope::All);
        assert_eq!(cfg.site_order("one@example.com"), vec!["site-c".to_string()]);
        assert!(cfg.site_order("all@example.com").is_empty());
        assert!(cfg.site_order("unknown@example.com").is_empty());
    }

    #[test]
    fn admin_network_takes_precedence_over_identity() {
        let ctx = decide(Ingress::AdminNetwork, Some(("owner@example.com".into(), Role::SiteOwner, Scope::Sites(vec!["site-c".into()]))));
        assert_eq!(ctx.identity, None);
        assert!(ctx.is_admin());
        assert_eq!(ctx.scope, Scope::All);
        assert!(ctx.can_read_site("anywhere"));
        assert!(ctx.can_write_site("anywhere"));
        assert!(decide(Ingress::AdminNetwork, None).is_admin());
    }

    #[test]
    fn anonymous_loopback_is_default_deny() {
        let ctx = decide(Ingress::Loopback, None);
        assert_eq!(ctx.identity, None);
        assert_eq!(ctx.ingress, Ingress::Loopback);
        assert_eq!(ctx.role, Role::ReadOnly);
        assert_eq!(ctx.scope, Scope::Sites(Vec::new()));
        assert!(!ctx.visible_site("site-c"));
        assert!(!ctx.can_read_site("elsewhere"));
        assert!(!ctx.can_write_site("site-c"));
        assert!(!ctx.is_fleet_wide());
    }

    #[test]
    fn anonymous_lan_is_fleet_read_only() {
        let ctx = decide(Ingress::Other, None);
        assert_eq!(ctx.identity, None);
        assert_eq!(ctx.ingress, Ingress::Other);
        assert_eq!(ctx.role, Role::ReadOnly);
        assert_eq!(ctx.scope, Scope::All);
        assert!(ctx.is_fleet_wide());
        for site in ["site-c", "elsewhere", ""] {
            assert!(ctx.visible_site(site));
            assert!(ctx.can_read_site(site));
            assert!(!ctx.can_write_site(site));
        }
    }

    #[test]
    fn identified_owner_has_only_its_sites() {
        let ctx = decide(Ingress::Loopback, Some(("owner@example.com".into(), Role::SiteOwner, Scope::Sites(vec!["site-c".into()]))));
        assert_eq!(ctx.identity.as_deref(), Some("owner@example.com"));
        assert_eq!(ctx.role, Role::SiteOwner);
        assert!(ctx.visible_site("site-c"));
        assert!(ctx.can_write_site("site-c"));
        assert!(!ctx.can_read_site("elsewhere"));
        assert!(!ctx.can_write_site("elsewhere"));
        let viewer = decide(Ingress::Loopback, Some(("viewer@example.com".into(), Role::ReadOnly, Scope::All)));
        assert!(viewer.can_read_site("elsewhere"));
        assert!(!viewer.can_write_site("elsewhere"));
        let email_admin = decide(Ingress::Other, Some(("admin@example.com".into(), Role::Admin, Scope::All)));
        assert!(!email_admin.is_admin());
        assert!(!email_admin.can_write_site("site-c"));
    }

    #[test]
    fn config_defaults_and_invalid_cidr_are_safe() {
        let cfg: AuthConfig = toml::from_str("").unwrap();
        assert!(cfg.users.is_empty());
        assert!(cfg.cf_access.is_none());
        assert_eq!(cfg.mode(), AuthMode::Open);
        let cfg: AuthConfig = toml::from_str("[cf_access]\nteam_domain = 'example.cloudflareaccess.com'\naud = 'example'").unwrap();
        assert!(!cfg.cf_access.as_ref().unwrap().trust_unverified_headers);
        assert!(toml::from_str::<AuthConfig>("[[users]]\nemail = 'x'\nrole = 'invalid'").is_err());
        let mut cfg: AuthConfig = toml::from_str("[tailnet]\nadmin_cidr = 'broken'").unwrap();
        cfg.configure(None, None).unwrap();
        let cidr = cfg.admin_cidrs().next().unwrap();
        assert!(cidr.contains(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(!cidr.contains(Ipv4Addr::new(192, 168, 1, 1)));
    }

    #[test]
    fn set_users_validates_and_cleans() {
        let mut cfg = AuthConfig::default();
        // User roles cannot grant admin.
        assert!(cfg.set_users(vec![UserCfg { email: "a@example.com".into(), role: Role::Admin, sites: vec![] }]).is_err());
        // Malformed email and case-insensitive duplicates are rejected.
        assert!(cfg.set_users(vec![UserCfg { email: "nope".into(), role: Role::ReadOnly, sites: vec![] }]).is_err());
        assert!(cfg.set_users(vec![
            UserCfg { email: "X@example.com".into(), role: Role::ReadOnly, sites: vec![] },
            UserCfg { email: "x@example.com".into(), role: Role::ReadOnly, sites: vec![] },
        ]).is_err());
        // A rejected call leaves the existing set untouched.
        assert!(cfg.users.is_empty());
        // A valid call trims the email and drops blank site entries.
        cfg.set_users(vec![
            UserCfg { email: " owner@example.com ".into(), role: Role::ReadOnly, sites: vec!["*".into()] },
            UserCfg { email: "peter@example.com".into(), role: Role::SiteOwner, sites: vec!["site-c".into(), " ".into(), "".into()] },
        ]).unwrap();
        assert_eq!(cfg.users[0].email, "owner@example.com");
        assert_eq!(cfg.users[1].sites, vec!["site-c".to_string()]);
        assert_eq!(cfg.all_emails(), vec!["owner@example.com".to_string(), "peter@example.com".to_string()]);
    }

    #[test]
    fn save_round_trips_and_preserves_cf_access() {
        let mut cfg = AuthConfig {
            cf_access: Some(CfAccessCfg {
                team_domain: "team.cloudflareaccess.com".into(),
                aud: "aud123".into(),
                account_id: Some("acct".into()),
                app_id: Some("app".into()),
                trust_unverified_headers: false,
            }),
            ..AuthConfig::default()
        };
        cfg.set_users(vec![
            UserCfg { email: "owner@example.com".into(), role: Role::ReadOnly, sites: vec!["*".into()] },
            UserCfg { email: "peter@example.com".into(), role: Role::SiteOwner, sites: vec!["site-c".into()] },
        ]).unwrap();

        let dir = std::env::temp_dir().join(format!(
            "bess-auth-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("users.toml");
        cfg.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("User roles cannot grant admin"), "invariant header preserved on write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }

        let back = AuthConfig::load(&path).unwrap();
        assert_eq!(back.all_emails(), cfg.all_emails());
        assert_eq!(
            back.resolve_user("peter@example.com"),
            Some((Role::SiteOwner, Scope::Sites(vec!["site-c".into()])))
        );
        let cf = back.cf_access.unwrap();
        assert_eq!(cf.team_domain, "team.cloudflareaccess.com");
        assert_eq!(cf.account_id.as_deref(), Some("acct"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
