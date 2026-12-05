pub(crate) mod adapters;
pub(crate) mod app;
mod cli;
pub(crate) mod domain;
pub(crate) mod ports;
#[cfg(windows)]
mod windows_service_host;
#[cfg(any(test, feature = "sim"))]
pub(crate) mod sim;

use adapters::{
    access_tracker::{now_ms, AccessTracker},
    admin::AdminApiState,
    cf_access_admin::CfAccessAdmin,
    influx::{access_store, InfluxStore},
    registry::{EnergyProviders, NarratorFactory},
    sqlite::SqliteStore,
    toml_config::TomlConfig,
    ws_api::{InstanceStatus, ServeParams, WsApi},
};
use app::Supervisor;
use clap::Parser;
use cli::{Cli, Command, Paths};
use domain::{resolve_secret, NotificationDispatcher};
use ports::{
    AccessLog, AccessPolicySync, AuthMode, ConfigRepo, ConfigStore, HistoryBackend, HistoryStore,
    InstanceMode,
};
use std::{
    io::IsTerminal,
    sync::{Arc, RwLock},
    time::Duration,
};

fn main() -> anyhow::Result<()> {
    let mut cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr)
        .init();
    match cli.command.take().unwrap_or(Command::Run) {
        Command::Init { force } => Paths::resolve(&cli)?.init(force),
        Command::CheckConfig => Paths::resolve(&cli)?.check(cli.bind),
        Command::Paths => {
            Paths::resolve(&cli)?.print();
            Ok(())
        }
        Command::Run => {
            let paths = Paths::resolve(&cli)?;
            run_runtime(async { run(paths, cli.bind, shutdown_signal()?).await })
        }
        Command::Healthcheck => run_runtime(Paths::resolve(&cli)?.healthcheck(cli.bind)),
        Command::Backup { to, force } => Paths::resolve(&cli)?.backup(&to, force),
        #[cfg(windows)]
        Command::Service { command: cli::ServiceCommand::Run } => windows_service_host::start(),
    }
}

fn run_runtime(task: impl std::future::Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(task);
    runtime.shutdown_timeout(Duration::from_millis(250));
    result
}

type HistoryAdapters = (Option<Arc<dyn HistoryStore>>, Option<Arc<dyn AccessLog>>);

async fn run(
    paths: Paths,
    bind: Option<std::net::SocketAddr>,
    signal: impl std::future::Future<Output = ()>,
) -> anyhow::Result<()> {
    let demo = paths.demo()?;
    let toml = TomlConfig {
        path: paths.config.clone(),
    };
    let mut config = if demo {
        tracing::warn!("DEMO MODE — run `bess-dashboard init` to create a configuration");
        TomlConfig::parse(cli::SIM_CONFIG)?
    } else {
        toml.load()?
    };
    anyhow::ensure!(
        config.server.poll_ms > 0,
        "[server] poll_ms must be positive"
    );
    let auth = if demo {
        adapters::auth::AuthConfig::default()
    } else {
        paths.auth(&config)?
    };
    let addr = cli::bind_address(&config, bind)?;
    let status = InstanceStatus {
        demo,
        auth_mode: auth.mode(),
        open_access_warning: auth.open_access_warning(addr),
    };
    if status.open_access_warning {
        tracing::warn!(bind = %addr, "OPEN ACCESS — anyone who can reach this server can control it");
    }
    if auth.network_without_admins() {
        tracing::warn!(
            "Network access mode has no admin_cidrs. Nobody can administer this instance."
        );
    }
    let policy_sync: Option<Arc<dyn AccessPolicySync>> = auth.cf_access.as_ref().and_then(|cf| {
        if status.auth_mode != AuthMode::Network {
            return None;
        }
        let (account, app) = (cf.account_id.as_deref()?, cf.app_id.as_deref()?);
        CfAccessAdmin::from_env(account, app)
            .map(|client| Arc::new(client) as Arc<dyn AccessPolicySync>)
    });

    let instance = InstanceMode::from_env();
    instance.apply(&mut config);
    let history_config = config.history.clone().unwrap_or_default();
    let backend = history_config.selected_backend();
    cli::validate_history(&history_config, backend)?;
    let (history, audit): HistoryAdapters = match backend {
        HistoryBackend::Sqlite => {
            let path = paths.sqlite_history_path(&history_config);
            tracing::info!(path = %path.display(), "SQLite history");
            let store = Arc::new(
                SqliteStore::open(
                    path,
                    instance.tag(),
                    history_config.retention_days.unwrap_or(400),
                )
                .await?,
            );
            (Some(store.clone()), Some(store))
        }
        HistoryBackend::Influx => {
            let url = resolve_secret(history_config.url.as_deref().unwrap_or_default());
            let db = resolve_secret(history_config.influx_db());
            let store = Arc::new(InfluxStore::new(url, db, instance.tag()));
            if access_store::prepare(&store).await.is_err() {
                access_store::warn_storage();
            }
            tracing::info!("InfluxDB history");
            (Some(store.clone()), Some(store))
        }
        HistoryBackend::None => (None, None),
    };
    let access = if let Some(audit) = audit {
        let tracker = Arc::new(AccessTracker::new(audit));
        if tracker.seed(now_ms()).await.is_err() {
            access_store::warn_storage();
        }
        Some(tracker)
    } else {
        None
    };
    let narrator = NarratorFactory::build(config.narrative.as_ref());
    let static_dir = config
        .server
        .ui_dir
        .as_ref()
        .map(|path| paths.config_dir.join(path))
        .or_else(|| std::env::var_os("BESS_STATIC_DIR").map(Into::into));
    let notifications =
        NotificationDispatcher::from_config(config.notify.as_ref()).for_instance(instance);
    let cfg = Arc::new(RwLock::new(config));
    let store: Arc<dyn ConfigStore> = Arc::new(toml);
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let mut api = WsApi::new(cfg.clone()).with_instance(status, shutdown);
    if let Some(access) = &access {
        api = api.with_access(access.clone());
    }
    let supervisor = Arc::new(
        Supervisor::new(
            cfg,
            api.clone(),
            store,
            history.clone(),
            notifications,
            instance,
        )
        .with_data_dir(paths.data_dir.clone()),
    );
    supervisor.reconcile();
    let serving = api.serve(ServeParams {
        addr,
        svc: supervisor.clone(),
        history: history.clone(),
        narrator,
        flex_events: supervisor.clone(),
        axle_event_sources: EnergyProviders::axle_events(),
        admin: AdminApiState {
            cfg: Arc::new(RwLock::new(auth)),
            users_path: paths.users(),
            policy_sync,
            access,
        },
        static_dir,
        request_policy: adapters::http_guard::RequestPolicy::from_env(),
    });
    tokio::pin!(serving);
    let result = tokio::select! {
        result = &mut serving => result,
        () = signal => {
            let _ = stop.send(true);
            let stopped = async {
                supervisor.stop().await;
                match tokio::time::timeout(Duration::from_secs(2), &mut serving).await {
                    Ok(result) => result,
                    Err(_) => {
                        tracing::warn!("HTTP shutdown deadline reached");
                        Ok(())
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(3), stopped).await.unwrap_or_else(|_| {
                tracing::warn!("Polling shutdown deadline reached");
                Ok(())
            })
        }
    };
    if let Some(history) = history {
        match tokio::time::timeout(Duration::from_secs(6), history.shutdown()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::error!(%error, "History shutdown failed"),
            Err(_) => tracing::error!("History writer shutdown deadline reached"),
        }
    }
    result
}

#[cfg(unix)]
fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! { _ = terminate.recv() => {}, _ = interrupt.recv() => {} }
    })
}

#[cfg(windows)]
fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    Ok(async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "Could not wait for Ctrl-C");
        }
    })
}
