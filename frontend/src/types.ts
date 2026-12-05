// Mirrors the backend `ServerMsg` / wire contract (domain/wire.rs). The `hello`
// topology is sanitized: it carries NO data sources/credentials.
export type Telemetry = {
  pv_power_w?: number;
  battery_soc_pct?: number;
  inverter_power_w?: number;
  extra?: Record<string, number>;
  /** Inverter status as text, e.g. FoxESS `runningState` / `currentFault`. */
  status?: Record<string, string>;
};

export type Battery = {
  id: string;
  name: string;
  manufacturer: string;
  model: string;
};

export type Inverter = {
  id: string;
  name: string;
  manufacturer: string;
  model: string;
  /// True if the inverter polls its own telemetry (not a Generic placeholder).
  has_source: boolean;
  control_supported: boolean;
  batteries: Battery[];
};

export type Site = { id: string; name: string; inverters: Inverter[] };

// A telemetry reading addressed by site → inverter → optional battery. When
// `battery` is set the reading belongs to that battery; otherwise the inverter.
export type Snapshot = {
  site: string;
  inverter: string;
  battery?: string;
  online: boolean;
  ts: number;
  telemetry: Telemetry;
};

export type ServerMsg =
  | { type: "hello"; sites: Site[] }
  | ({ type: "snapshot" } & Snapshot);
