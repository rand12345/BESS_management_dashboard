//! Generic Modbus-TCP telemetry source, driven entirely by a TOML register
//! map — no per-model Rust. Reconnects lazily on connection error.
use crate::domain::Telemetry;
use crate::ports::{RegSpec, SourceErr, TelemetrySource};
use std::net::SocketAddr;
use tokio_modbus::client::tcp::connect_slave;
use tokio_modbus::client::Context;
use tokio_modbus::prelude::{Reader, Slave};

pub struct ModbusSource {
    addr: SocketAddr,
    slave: Slave,
    regs: Vec<RegSpec>,
    ctx: Option<Context>,
}

impl ModbusSource {
    pub fn new(addr: SocketAddr, unit: u8, regs: Vec<RegSpec>) -> Self {
        Self {
            addr,
            slave: Slave(unit),
            regs,
            ctx: None,
        }
    }
}

impl TelemetrySource for ModbusSource {
    async fn read(&mut self) -> Result<Telemetry, SourceErr> {
        if self.ctx.is_none() {
            self.ctx = Some(
                connect_slave(self.addr, self.slave)
                    .await
                    .map_err(|e| SourceErr::Conn(e.to_string()))?,
            );
        }
        let mut ctx = self.ctx.take().expect("connected");
        let regs = self.regs.clone();
        let mut fields = Vec::with_capacity(regs.len());
        for r in &regs {
            match ctx.read_holding_registers(r.address, r.kind.words()).await {
                Ok(Ok(w)) if w.len() >= r.kind.words() as usize => {
                    fields.push((r.field.clone(), r.kind.decode(&w) * r.scale))
                }
                Ok(Ok(_)) => return self.fail(SourceErr::Decode(format!("short @{}", r.address))),
                Ok(Err(e)) => {
                    self.ctx = Some(ctx); // protocol exception, keep connection
                    return Err(SourceErr::Decode(e.to_string()));
                }
                Err(e) => return Err(SourceErr::Conn(e.to_string())), // drop ctx -> reconnect
            }
        }
        self.ctx = Some(ctx);
        Ok(Telemetry::from_fields(fields))
    }
}

impl ModbusSource {
    fn fail(&mut self, e: SourceErr) -> Result<Telemetry, SourceErr> {
        self.ctx = None;
        Err(e)
    }
}

pub(super) fn prepare_source(
    table: toml::Table,
    models: &std::collections::BTreeMap<String, crate::ports::ModelMap>,
) -> anyhow::Result<super::registry::StartSource> {
    let crate::domain::DataSource::ModbusTcp { host, port, unit, map } = table.try_into()? else {
        anyhow::bail!("modbus_tcp requires host, port and map");
    };
    let registers = super::registry::model_map(models, &map)?.registers.clone();
    let address = format!("{host}:{port}").parse()
        .map_err(|_| anyhow::anyhow!("Invalid Modbus TCP address"))?;
    Ok(Box::new(move |_| Ok(Box::new(ModbusSource::new(address, unit, registers)))))
}
