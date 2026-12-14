import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { usageView } from "../ui/records.js";

// 输入由桌面测试通过真实扫描、展示层和 IPC 序列化生成。
const views = JSON.parse(readFileSync(process.argv[2], "utf8"));
for (const [name, state] of Object.entries(views)) {
  const page = usageView(state);
  const overview = page.overview(state.snapshot, { clock: state.observedAt });
  const trend = page.trend(state.snapshot);
  const summary = trend.split('class="trend-chart"')[0];
  for (const section of [overview, summary]) {
    assert.equal(section.includes('data-copy="0"'), name === "empty", name);
    assert.equal(section.includes('data-copy="20"'), name === "partial", name);
  }
  if (name === "invalid") {
    assert.match(trend, /data-copy="0"/, "其它完整日期仍可复制零");
    assert.doesNotMatch(trend, /日均 Token<\/small><strong>0/);
  }
}
