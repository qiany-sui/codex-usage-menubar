import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";

process.chdir(fileURLToPath(new URL("../", import.meta.url)));
const read = (file) => JSON.parse(readFileSync(file, "utf8"));
const output = (cmd, ...args) => execFileSync(cmd, args, { encoding: "utf8" }).trim();
const check = (cmd, ...args) => execFileSync(cmd, args, { stdio: "inherit" });

const version = read("package.json").version;
const lock = read("package-lock.json");
assert.equal(lock.version, version);
assert.equal(lock.packages[""].version, version);
const metadata = JSON.parse(output("cargo", "metadata", "--locked", "--format-version=1", "--no-deps"));
for (const pkg of metadata.packages) assert.equal(pkg.version, version, pkg.name);

const config = "src-tauri/tauri.macos.conf.json";
const build = read(config).bundle.macOS.bundleVersion;
assert.match(build, /^[1-9][0-9]*$/);
const base = process.argv[2] || process.env.BASE_SHA;
if (base && !/^0+$/.test(base)) {
  assert.match(base, /^[0-9a-f]{40}$/);
  const changed = output("git", "diff", "--name-only", base, "--", "ui/", "src-tauri/",
    "crates/usage-core/src/", "Cargo.toml", "Cargo.lock", "crates/usage-core/Cargo.toml");
  const shipsOnMac = changed.split("\n").some((file) => file &&
    !/(^|\/)(windows(\/|-)|tauri\.windows\.|tests\.rs$|refresh_cost\.rs$)/.test(file));
  if (shipsOnMac) {
    const previous = JSON.parse(output("git", "show", base + ":" + config)).bundle.macOS.bundleVersion;
    assert.ok(Number(build) > Number(previous), "macOS bundleVersion must increase for a new app build");
  }
}
console.log("Codex Usage", version, "macOS build", build);
check("cargo", "fmt", "--all", "--check");
for (const file of readdirSync("ui").filter((name) => name.endsWith(".js"))) {
  check(process.execPath, "--check", "ui/" + file);
}
check(process.execPath, "--test", "tests/ui-device-sync.mjs");
const watcher = process.platform === "darwin" ? ["--features", "codex-usage/macos-watcher"] : [];
check("cargo", "test", "--locked", "--workspace", ...watcher);
