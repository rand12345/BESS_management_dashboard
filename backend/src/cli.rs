use crate::{
    adapters::{auth::AuthConfig, registry::TelemetrySourceFactory, toml_config::TomlConfig},
    domain::resolve_secret,
    ports::{AppConfig, ConfigRepo, HistoryBackend, HistoryCfg},
};
use anyhow::{ensure, Context};
use clap::{Parser, Subcommand};
use directories::ProjectDirs;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
};

pub const SIM_CONFIG: &str = include_str!("../../config/examples/minimal-sim.toml");
const ENV_EXAMPLE: &str = include_str!("../../.env.example");

#[derive(Parser)]
#[command(version = env!("BESS_BUILD_VERSION"), about = "BESS Management Dashboard")]
pub struct Cli {
    #[arg(long, global = true, env = "BESS_CONFIG", value_name = "PATH")]
    pub config: Option<PathBuf>,
    #[arg(long, global = true, env = "BESS_DATA_DIR", value_name = "PATH")]
    pub data_dir: Option<PathBuf>,
    #[arg(long, global = true, env = "BESS_BIND", value_name = "ADDR:PORT")]
    pub bind: Option<SocketAddr>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Start the dashboard (default).
    Run,
    /// Write a commented example configuration.
    Init {
        /// Replace an existing example or configuration.
        #[arg(long)]
        force: bool,
    },
    /// Validate the configuration and check its environment references.
    CheckConfig,
    /// Print the resolved configuration, data and log directories.
    Paths,
    /// Check whether the local dashboard is serving HTTP.
    Healthcheck,
    /// Make an online backup of the configured SQLite history database.
    Backup {
        #[arg(long, value_name = "FILE")]
        to: PathBuf,
        /// Replace an existing backup file.
        #[arg(long)]
        force: bool,
    },
    /// Run under the Windows Service Control Manager.
    #[cfg(windows)]
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
}

#[cfg(windows)]
#[derive(Subcommand)]
pub enum ServiceCommand {
    /// Start the registered Windows service.
    Run,
}

pub struct Paths {
    pub config: PathBuf,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub log_dir: PathBuf,
    explicit_config: bool,
}

impl Paths {
    pub fn resolve(cli: &Cli) -> anyhow::Result<Self> {
        let project = || {
            ProjectDirs::from("", "", "bess-dashboard")
                .context("Unable to resolve the OS configuration and data directories")
        };
        let cwd = std::env::current_dir()?;
        let docker = cfg!(unix) && Path::new("/config/config.toml").is_file();
        let local = cwd.join("config.toml");
        let config = match &cli.config {
            Some(path) => cwd.join(path),
            None if local.try_exists()? => local,
            None => match std::env::var_os("BESS_CONFIG_DIR") {
                Some(dir) => cwd.join(dir).join("config.toml"),
                None if docker => PathBuf::from("/config/config.toml"),
                None => project()?.config_dir().join("config.toml"),
            },
        };
        let data_dir = match &cli.data_dir {
            Some(path) => cwd.join(path),
            None if docker => PathBuf::from("/data"),
            None => project()?.data_dir().into(),
        };
        let config_dir = config
            .parent()
            .context("Configuration path has no parent directory")?
            .to_owned();
        let log_dir = data_dir.join("logs");
        Ok(Self {
            config,
            config_dir,
            data_dir,
            log_dir,
            explicit_config: cli.config.is_some(),
        })
    }

    pub fn users(&self) -> PathBuf {
        self.config_dir.join("users.toml")
    }

    pub fn demo(&self) -> anyhow::Result<bool> {
        Ok(!self.explicit_config && !self.config.try_exists()?)
    }

    pub fn sqlite_history_path(&self, history: &HistoryCfg) -> PathBuf {
        self.data_dir
            .join(history.path.as_deref().unwrap_or(Path::new("history.db")))
    }

    pub fn backup(&self, to: &Path, force: bool) -> anyhow::Result<()> {
        let config = if self.demo()? {
            TomlConfig::parse(SIM_CONFIG)?
        } else {
            TomlConfig {
                path: self.config.clone(),
            }
            .load()?
        };
        let history = config.history.unwrap_or_default();
        let backend = history.selected_backend();
        ensure!(
            backend == HistoryBackend::Sqlite,
            "Backup requires SQLite history"
        );
        validate_history(&history, backend)?;
        crate::adapters::sqlite::backup::backup(&self.sqlite_history_path(&history), to, force)?;
        println!("Backed up SQLite history to {}", to.display());
        Ok(())
    }

    pub fn print(&self) {
        println!("Config directory  {}", self.config_dir.display());
        println!("Config file       {}", self.config.display());
        println!("Data directory    {}", self.data_dir.display());
        println!("Log directory     {}", self.log_dir.display());
    }

    pub fn init(&self, force: bool) -> anyhow::Result<()> {
        let env = self.config_dir.join(".env.example");
        ensure!(
            self.config != env,
            "Configuration and environment example paths must be distinct"
        );
        let files = [(&self.config, SIM_CONFIG), (&env, ENV_EXAMPLE)];
        if !force {
            for (path, _) in files {
                ensure!(
                    !path.try_exists()?,
                    "{} already exists. Use --force to replace it.",
                    path.display()
                );
            }
        }
        fs::create_dir_all(&self.config_dir)?;
        for (path, contents) in files {
            let mut options = OpenOptions::new();
            options.write(true);
            if force {
                options.create(true).truncate(true);
            } else {
                options.create_new(true);
            }
            options
                .open(path)
                .with_context(|| format!("Writing {}", path.display()))?
                .write_all(contents.as_bytes())?;
            println!("{}", path.display());
        }
        Ok(())
    }

    pub fn check(&self, bind: Option<SocketAddr>) -> anyhow::Result<()> {
        let text = fs::read_to_string(&self.config)
            .with_context(|| format!("Reading {}", self.config.display()))?;
        let users = read_optional(&self.users())?;
        let secrets = read_optional(&self.config_dir.join("site-secrets.toml"))?;
        let missing = missing_environment([text.as_str(), &users, &secrets])?;
        ensure!(
            missing.is_empty(),
            "Missing environment variables: {}",
            missing.into_iter().collect::<Vec<_>>().join(", ")
        );
        let config = TomlConfig::parse(&text)?;
        bind_address(&config, bind)?;
        let history = config.history.clone().unwrap_or_default();
        validate_history(&history, history.selected_backend())?;
        validate_sources(&config)?;
        for site in &config.sites {
            if site.flex_policy().is_some()
                && crate::adapters::registry::SchedulerControlFactory::target(site).is_none()
            {
                eprintln!("Warning: site {:?} has an energy provider but no controllable inverter", site.id);
            }
            if let Some(vpp) = &site.vpp {
                vpp.validate().map_err(anyhow::Error::msg)?;
            }
        }
        let auth = self.auth(&config)?;
        if auth.network_without_admins() {
            eprintln!(
                "Warning: network mode has no admin_cidrs. Nobody can administer this instance."
            );
        }
        println!("Configuration OK");
        Ok(())
    }

    pub fn auth(&self, config: &AppConfig) -> anyhow::Result<AuthConfig> {
        let mut auth = AuthConfig::load(&self.users())?;
        if let Some(cf_access) = &config.cf_access {
            auth.cf_access = Some(cf_access.clone());
        }
        auth.configure(config.auth.clone(), config.tailnet.clone())?;
        Ok(auth)
    }

    pub async fn healthcheck(&self, bind: Option<SocketAddr>) -> anyhow::Result<()> {
        let mut address = match bind {
            Some(address) => address,
            None => {
                let config = if self.demo()? {
                    TomlConfig::parse(SIM_CONFIG)?
                } else {
                    TomlConfig {
                        path: self.config.clone(),
                    }
                    .load()?
                };
                bind_address(&config, None)?
            }
        };
        if address.ip().is_unspecified() {
            address.set_ip(if address.is_ipv4() {
                std::net::Ipv4Addr::LOCALHOST.into()
            } else {
                std::net::Ipv6Addr::LOCALHOST.into()
            });
        }
        let response = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(3))
            .build()?
            .get(format!("http://{address}/api/health"))
            .send()
            .await
            .context("Dashboard health endpoint is unreachable")?;
        ensure!(
            response.status().is_success(),
            "Health endpoint returned {}",
            response.status()
        );
        let status: serde_json::Value = response.json().await?;
        ensure!(status["status"] == "ok", "Unexpected health endpoint response");
        Ok(())
    }
}

pub fn bind_address(config: &AppConfig, bind: Option<SocketAddr>) -> anyhow::Result<SocketAddr> {
    bind.map_or_else(
        || {
            resolve_secret(&config.server.ws_addr)
                .parse()
                .context("Invalid [server] ws_addr")
        },
        Ok,
    )
}

pub fn validate_history(history: &HistoryCfg, backend: HistoryBackend) -> anyhow::Result<()> {
    if backend == HistoryBackend::Influx {
        let url = history
            .url
            .as_deref()
            .map(resolve_secret)
            .unwrap_or_default();
        let parsed = reqwest::Url::parse(&url).ok();
        ensure!(parsed.is_some_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some()),
                "[history] url must be an HTTP or HTTPS URL for influx");
        ensure!(
            !resolve_secret(history.influx_db()).trim().is_empty(),
            "[history] db must resolve to a non-empty database name for influx"
        );
    }
    if backend == HistoryBackend::Sqlite {
        ensure!(
            history
                .path
                .as_ref()
                .is_none_or(|path| !path.as_os_str().is_empty()),
            "[history] path must be a filename"
        );
        ensure!(
            history.retention_days != Some(0),
            "[history] retention_days must be positive"
        );
    }
    Ok(())
}

fn validate_sources(config: &AppConfig) -> anyhow::Result<()> {
    ensure!(
        config.server.poll_ms > 0,
        "[server] poll_ms must be positive"
    );
    TelemetrySourceFactory::validate(config)
}

fn read_optional(path: &Path) -> anyhow::Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("Reading {}", path.display())),
    }
}

fn missing_environment<'a>(
    files: impl IntoIterator<Item = &'a str>,
) -> anyhow::Result<BTreeSet<String>> {
    fn scan(value: &toml::Value, missing: &mut BTreeSet<String>) {
        match value {
            toml::Value::String(text) => {
                for reference in text.split("${").skip(1) {
                    let Some((name, _)) = reference.split_once('}') else {
                        continue;
                    };
                    let mut chars = name.chars();
                    if chars
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
                        && std::env::var(name).map_or(true, |value| value.is_empty())
                    {
                        missing.insert(name.into());
                    }
                }
            }
            toml::Value::Array(items) => items.iter().for_each(|item| scan(item, missing)),
            toml::Value::Table(fields) => fields.values().for_each(|item| scan(item, missing)),
            _ => {}
        }
    }

    let mut missing = BTreeSet::new();
    for text in files {
        let value: toml::Value =
            toml::from_str(text).map_err(|_| anyhow::anyhow!("Invalid TOML configuration"))?;
        scan(&value, &mut missing);
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn influx_history_defaults_to_bess_when_db_is_omitted() {
        let config =
            TomlConfig::parse("[history]\nbackend = 'influx'\nurl = 'http://127.0.0.1:8086'").unwrap();
        let mut history = config.history.unwrap();
        let backend = history.selected_backend();
        assert_eq!(history.influx_db(), "bess");
        validate_history(&history, backend).unwrap();

        history.db = Some("archive".into());
        assert_eq!(history.influx_db(), "archive");
        validate_history(&history, backend).unwrap();

        history.db = Some(" ".into());
        assert!(validate_history(&history, backend).is_err());
    }

    #[test]
    fn missing_env_lists_names_and_ignores_comments() {
        let missing = missing_environment([
            r#"nested = ["pre${BESS_UNSET_TEST_A}/${BESS_UNSET_TEST_B}", "${BESS_UNSET_TEST_A}"]
               # "${BESS_UNSET_TEST_COMMENT}""#,
        ])
        .unwrap();
        assert_eq!(
            missing.into_iter().collect::<Vec<_>>(),
            ["BESS_UNSET_TEST_A", "BESS_UNSET_TEST_B"]
        );
    }

    #[test]
    fn main_config_access_settings_enable_legacy_proxy_trust() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: dir.path().join("config.toml"),
            config_dir: dir.path().to_owned(),
            data_dir: dir.path().to_owned(),
            log_dir: dir.path().join("logs"),
            explicit_config: true,
        };
        fs::write(paths.users(), "[cf_access]\nteam_domain = 'sidecar.example.com'\naud = 'sidecar'").unwrap();
        let config = TomlConfig::parse(
            "[tailnet]\n[cf_access]\nteam_domain = 'access.example.com'\naud = 'main'",
        ).unwrap();
        let auth = paths.auth(&config).unwrap();
        assert!(auth.trusts_loopback_proxy());
        assert_eq!(auth.cf_access.unwrap().aud, "main");
    }

    #[test]
    fn network_config_without_ranges_warns_without_enabling_admin() {
        let config = TomlConfig::parse("[auth]\nmode='network'").unwrap();
        let mut auth = AuthConfig::default();
        auth.configure(config.auth, config.tailnet).unwrap();
        assert!(auth.network_without_admins());
        for ingress in [
            crate::adapters::auth::Ingress::Other,
            crate::adapters::auth::Ingress::Loopback,
        ] {
            assert!(!auth.context(ingress, None).is_admin());
        }
    }
}
