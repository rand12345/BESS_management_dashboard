//! Adapters: concrete infra implementing the ports.
pub mod admin;
pub mod auth;
pub mod axle;
pub mod cf_access;
pub mod cf_access_admin;
pub mod foxess;
pub mod http_guard;
pub mod influx;
pub mod cost_octopus;
pub mod modbus;
pub mod mqtt;
pub mod octopus;
pub mod ollama;
pub mod rest_api;
pub mod toml_config;
pub mod ws_api;

pub mod site_secrets;
#[cfg(test)]
mod cost_config_tests;

pub mod access_tracker;

pub mod sqlite;

#[cfg(feature = "embed-ui")]
mod embedded_ui;

#[cfg(test)]
mod history_contract;

mod anthropic;
mod narrative_http;
mod openai_compatible;
pub mod registry;
mod simulated;
#[cfg(test)]
mod template_inverter;

#[cfg(any(test, feature = "plugin-template"))]
mod template_energy_provider;
#[cfg(test)]
pub(crate) mod template_scheduler_control;
