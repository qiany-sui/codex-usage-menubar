import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";

// 只读检查测试账号的真实索引结果，防止数据库被清空后又从原日志重建。
const db = new DatabaseSync(process.argv[2], { readOnly: true });
try {
  const rows = db.prepare("SELECT input_tokens, cached_input_tokens, output_tokens FROM usage_events").all();
  assert.deepEqual(rows.map(row => [row.input_tokens, row.cached_input_tokens, row.output_tokens]), [[314, 20, 15]]);
} finally {
  db.close();
}
