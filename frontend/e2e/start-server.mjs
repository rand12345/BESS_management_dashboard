import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const exe = process.platform === "win32" ? "bess-dashboard.exe" : "bess-dashboard";
const binary = resolve(process.env.BESS_BIN || join("../backend/target/release", exe));
const root = mkdtempSync(join(tmpdir(), "bess-e2e-"));
const env = { ...process.env, BESS_CONFIG_DIR: root, RUST_LOG: "info" };
for (const key of ["BESS_CONFIG", "BESS_BIND", "BESS_DATA_DIR", "BESS_SHADOW", "BESS_STATIC_DIR"]) delete env[key];
const server = spawn(binary, ["--bind", "127.0.0.1:0", "--data-dir", join(root, "data"), "run"], {
  cwd: root, env, stdio: "inherit",
});
server.on("error", (error) => console.error(`Could not start ${binary}: ${error.message}`));
server.on("close", (status) => {
  rmSync(root, { recursive: true, force: true });
  process.exitCode = status ?? 1;
});
process.on("SIGTERM", () => server.kill("SIGTERM"));
process.on("SIGINT", () => server.kill("SIGINT"));
