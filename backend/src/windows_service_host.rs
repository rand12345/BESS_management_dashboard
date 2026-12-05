use crate::{cli::Paths, run, run_runtime, Cli};
use clap::Parser;
use std::{ffi::OsString, time::Duration};
use tokio::sync::oneshot;
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};

const NAME: &str = "bess-dashboard";
define_windows_service!(ffi_service_main, service_main);

pub fn start() -> anyhow::Result<()> {
    service_dispatcher::start(NAME, ffi_service_main)?;
    Ok(())
}

fn service_main(_arguments: Vec<OsString>) {
    if let Err(error) = run_service() {
        tracing::error!(%error, "Windows service failed");
    }
}

fn run_service() -> anyhow::Result<()> {
    let (stop_tx, stop_rx) = oneshot::channel();
    let mut stop_tx = Some(stop_tx);
    let handle = service_control_handler::register(NAME, move |control| match control {
        ServiceControl::Stop => {
            if let Some(sender) = stop_tx.take() {
                let _ = sender.send(());
            }
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;
    let report = |state, controls, exit_code, wait_hint| {
        handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: controls,
            exit_code: ServiceExitCode::Win32(exit_code),
            checkpoint: u32::from(state == ServiceState::StopPending),
            wait_hint,
            process_id: None,
        })
    };
    report(
        ServiceState::Running,
        ServiceControlAccept::STOP,
        0,
        Duration::ZERO,
    )?;
    let result = run_runtime(async {
        let cli = Cli::parse();
        let stop = async {
            let _ = stop_rx.await;
            if let Err(error) = report(
                ServiceState::StopPending,
                ServiceControlAccept::empty(),
                0,
                Duration::from_secs(10),
            ) {
                tracing::warn!(%error, "Could not report StopPending");
            }
        };
        run(Paths::resolve(&cli)?, cli.bind, stop).await
    });
    report(
        ServiceState::Stopped,
        ServiceControlAccept::empty(),
        if result.is_ok() { 0 } else { 1064 }, // ERROR_EXCEPTION_IN_SERVICE
        Duration::ZERO,
    )?;
    result
}
