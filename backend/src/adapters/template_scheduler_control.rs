//! In-memory scheduler for the test-only template inverter.
use crate::{
    domain::{DataSource, IntendedScheduleGroup},
    ports::{SchedulerApplyResult, SchedulerCleanupResult, SchedulerControl, SchedulerReceipt},
};
use serde_json::Value;
use std::sync::{Arc, Mutex};

pub(super) fn build(source: &DataSource) -> Arc<dyn SchedulerControl> {
    let device = toml::Table::try_from(source).expect("validated template source");
    let device = device["device"]
        .as_str()
        .expect("validated template device");
    Arc::new(TemplateSchedulerControl::new(device))
}

pub(crate) struct TemplateSchedulerControl {
    device: String,
    groups: Mutex<Vec<Value>>,
}

impl TemplateSchedulerControl {
    pub(crate) fn new(device: &str) -> Self {
        Self {
            device: device.into(),
            groups: Mutex::default(),
        }
    }
}

#[async_trait::async_trait]
impl SchedulerControl for TemplateSchedulerControl {
    async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<Value>> {
        Ok(self.groups.lock().unwrap().clone())
    }

    async fn append_schedule_group_durable(
        &self,
        group: &IntendedScheduleGroup,
        dry_run: bool,
        persist_before_write: &(dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()>
              + Send
              + Sync),
    ) -> anyhow::Result<SchedulerApplyResult> {
        if dry_run {
            return Ok(SchedulerApplyResult::DryRun);
        }
        let mut groups = self.groups.lock().unwrap();
        let raw = serde_json::to_value(group)?;
        let index = groups.iter().position(|existing| existing == &raw);
        let receipt = SchedulerReceipt::new(
            raw.clone(),
            index.unwrap_or(groups.len()),
            self.receipt_target().unwrap(),
        );
        persist_before_write(&receipt)?;
        if index.is_some() {
            return Ok(SchedulerApplyResult::AlreadyPresent(receipt));
        }
        // The fake stores its normalized groups as JSON. A real adapter checks
        // overlapping groups before dispatch and reads back to verify ownership.
        groups.push(raw);
        Ok(SchedulerApplyResult::Applied(receipt))
    }

    async fn cleanup_schedule_group(
        &self,
        receipt: &SchedulerReceipt,
        dry_run: bool,
    ) -> anyhow::Result<SchedulerCleanupResult> {
        anyhow::ensure!(
            self.owns_receipt(receipt),
            "receipt belongs to another scheduler"
        );
        if dry_run {
            return Ok(SchedulerCleanupResult::DryRun);
        }
        let mut groups = self.groups.lock().unwrap();
        let matches = groups
            .iter()
            .enumerate()
            .filter_map(|(index, group)| self.receipt_matches(receipt, group).then_some(index))
            .collect::<Vec<_>>();
        match matches.as_slice() {
            [index] => {
                groups.remove(*index);
                Ok(SchedulerCleanupResult::Removed)
            }
            [] => Ok(SchedulerCleanupResult::AlreadyAbsent),
            _ => Ok(SchedulerCleanupResult::Ambiguous),
        }
    }

    fn device_sn(&self) -> &str {
        &self.device
    }

    fn receipt_target(&self) -> Option<String> {
        Some(format!("template_inverter:{}", self.device))
    }
}
