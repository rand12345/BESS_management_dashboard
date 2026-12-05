#![allow(dead_code)]

// A dedicated simulator crate root. These paths intentionally compile the
// same production modules as the live binary; `pub(crate)` is sufficient and
// no production API has to be widened merely for this report tool.
#[path = "../adapters/mod.rs"]
mod adapters;
#[path = "../app/mod.rs"]
mod app;
#[path = "../domain/mod.rs"]
mod domain;
#[path = "../ports/mod.rs"]
mod ports;
#[path = "../sim/mod.rs"]
mod sim;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let scenario = std::env::args().nth(1).unwrap_or_else(|| "s1".into());
    if scenario.eq_ignore_ascii_case("all") {
        println!("{}", sim::harness::run_all_and_write().await?);
        return Ok(());
    }
    let scenario = sim::harness::Scenario::parse(&scenario)?;
    let report = sim::harness::run_and_write(scenario).await?;
    println!("{report}");
    Ok(())
}
