import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

// Tauri 在打包时写入 NSIS 标记，完成后还原 release 目录中的原文件。
// https://github.com/tauri-apps/tauri/blob/tauri-cli-v2.12.6/crates/tauri-bundler/src/bundle.rs#L90-L96
const release = readFileSync(process.argv[2]);
const installed = readFileSync(process.argv[3]);
const marker = Buffer.from("__TAURI_BUNDLE_TYPE_VAR_UNK");
const position = release.indexOf(marker);
assert.notEqual(position, -1, "Release executable is missing the Tauri bundle type marker");

const expected = createHash("sha256")
  .update(release.subarray(0, position))
  .update("__TAURI_BUNDLE_TYPE_VAR_NSS")
  .update(release.subarray(position + marker.length))
  .digest("hex");
const actual = createHash("sha256").update(installed).digest("hex");
assert.equal(actual, expected, "Installed executable does not match the NSIS build");
