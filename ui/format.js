export const number = new Intl.NumberFormat("zh-CN");
const date = new Intl.DateTimeFormat("zh-CN", {
  month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
});
export const fullDate = new Intl.DateTimeFormat("zh-CN", {
  year: "numeric", month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
});
export const clockTime = new Intl.DateTimeFormat("zh-CN", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const recordNotes = {
  incomplete: ["记录不完整", "部分时段采样缺失，仅显示已记录的额度消耗。"],
  boundary: ["边界估算", "缺少精确的重置记录，周期起止时间可能有偏差。"],
  partial: ["部分记录", "只记录了部分时段，显示的用量可能少于实际值。"],
};
const iconPaths = {
  laptop: '<rect x="4" y="5" width="16" height="11" rx="2"/><path d="M2 19h20"/>',
  monitor: '<rect x="3" y="4" width="18" height="13" rx="2"/><path d="M12 17v4m-4 0h8"/>',
  cloud: '<path d="M7 18h11a4 4 0 1 0-.6-8 6 6 0 0 0-11.6 2.1A3 3 0 0 0 7 18Z"/>',
  folder: '<path d="M3 8a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"/>',
  check: '<path d="m5 12 4 4L19 6"/>',
  copy: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 5a1 1 0 0 0-1-1H6a2 2 0 0 0-2 2v9a1 1 0 0 0 1 1"/>',
  eye: '<path d="M2 12s3.5-6 10-6 10 6 10 6-3.5 6-10 6S2 12 2 12Z"/><circle cx="12" cy="12" r="2.5"/>',
  eyeOff: '<path d="m3 3 18 18M10 6a11 11 0 0 1 2 0c6.5 0 10 6 10 6a13 13 0 0 1-3 3.3M15 17.6a9 9 0 0 1-3 .4C5.5 18 2 12 2 12a14 14 0 0 1 4-4.1"/>',
};
export function escape(value) {
  return String(value).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;").replaceAll("'", "&#39;");
}

export function icon(name) {
  return `<svg class="line-icon" viewBox="0 0 24 24" aria-hidden="true">${iconPaths[name]}</svg>`;
}

export function tokenButton(value, { showUnit = false, className = "" } = {}) {
  if (!Number.isFinite(value)) return "—";
  const exact = `${number.format(value)} Token`;
  return `<button type="button" class="token-copy${className ? ` ${className}` : ""}" data-copy="${String(value)}" title="复制 ${exact}" aria-label="复制 ${exact}">
    <strong>${compact(value)}${showUnit ? " <small>Token</small>" : ""}</strong>${icon("copy")}</button>`;
}

export function recordHelp(key) {
  const [label, description] = recordNotes[key];
  return `<span class="record-help" data-note="${key}"><button type="button" class="record-flag" data-action="record-help"
    aria-expanded="false" aria-label="${label}。${description}">${label} <span aria-hidden="true">ⓘ</span></button>
    <span class="record-tip" aria-hidden="true">${description}</span></span>`;
}

export function compact(value) {
  const magnitude = Math.abs(value);
  if (magnitude < 10_000) return number.format(value);
  const sign = value < 0 ? "-" : "";
  const tenThousands = Math.round(magnitude / 1_000) / 10;
  if (tenThousands < 10_000) return `${sign}${tenThousands.toFixed(1)}万`;
  return `${sign}${(Math.round(magnitude / 1_000_000) / 100).toFixed(2)}亿`;
}

export function percentage(value) {
  if (value == null) return "—";
  if (value > 0 && value < 0.1) return "<0.1%";
  return `${Number(value.toFixed(1))}%`;
}

export const time = (value, format = date) => {
  const local = new Date(value * 1000);
  return Number.isFinite(local.getTime()) ? format.format(local) : "—";
};
export const shortDay = (value) => value.slice(5).split("-").map(Number).join("/");
export const shortDate = (value) => {
  const local = new Date(value * 1000);
  return Number.isFinite(local.getTime()) ? `${local.getMonth() + 1}/${local.getDate()}` : "—";
};
export const clampPercent = (value) => Math.max(0, Math.min(100, value));
export const shareOf = (value, total) => total > 0 ? 100 * value / total : null;

export function progressBar(value, className = "") {
  return `<span class="progress-track${className ? " " + className : ""}" aria-hidden="true"><i data-progress="${clampPercent(value)}"></i></span>`;
}

function tokenComposition(usage) {
  const cached = Math.max(0, Math.min(usage.inputTokens, usage.cachedInputTokens));
  const amounts = [cached, usage.inputTokens - cached, usage.outputTokens];
  const labels = ["其中缓存", "非缓存输入", "输出"];
  const total = usage.inputTokens + usage.outputTokens;
  const shares = amounts.map((value) => shareOf(value, total) ?? 0);
  const description = labels.map((label, index) => `${label} ${percentage(shares[index])}`).join(" · ");
  return `<div class="token-composition" role="img" aria-label="${escape(description)}" title="${escape(description)}">
    ${shares.map((share) => `<i data-progress="${clampPercent(share)}"></i>`).join("")}
  </div>`;
}

export function usageMetrics(usage, reading, withComposition = false) {
  const values = [["输入", usage.inputTokens], ["其中缓存", usage.cachedInputTokens], ["输出", usage.outputTokens]];
  const hitRate = usage.inputTokens > 0 && (usage.cachedInputTokens > 0 || reading.coverage === "complete") ? percentage(100 * (usage.cachedInputTokens / usage.inputTokens)) : "";
  return `${withComposition ? tokenComposition(usage) : ""}<div class="metrics">${values.map(([label, value], index) => `
    <div class="metric"><div class="metric-label"><i aria-hidden="true"></i>${label}${index === 1 && hitRate ? `<span class="hit-rate" title="缓存命中率">${escape(hitRate)}</span>` : ""}</div>
      ${value > 0 || reading.coverage === "complete" ? tokenButton(value, { className: index === 1 ? "copy-cache" : "" }) : "—"}</div>`).join("")}</div>`;
}

export function models({ modelUsage: usage, reading }, collapsible) {
  if (!usage?.length) return "";
  const modelTokens = usage.map((entry) => entry.usage.inputTokens + entry.usage.outputTokens);
  const total = modelTokens.reduce((sum, tokens) => sum + tokens, 0);
  const list = `<div class="model-list">${usage.map((entry, index) => {
    const share = shareOf(modelTokens[index], total);
    const name = escape(entry.model ?? "未知模型");
    return `<details name="${collapsible ? "overview" : "detail"}-model" data-disclosure="model:${escape(entry.model ?? "")}">
      <summary><span class="model-name" title="${name}">${name}</span>
        ${share == null ? "" : progressBar(share, "model-progress")}
        <small class="model-share">${escape(percentage(share))}</small><strong title="${number.format(modelTokens[index])} Token">${compact(modelTokens[index])}</strong>
        <i class="chevron" aria-hidden="true"></i></summary>
      ${usageMetrics(entry.usage, reading)}
    </details>`;
  }).join("")}</div>`;
  return collapsible ? `<details class="models" data-disclosure="models"><summary>按模型<i class="chevron" aria-hidden="true"></i></summary>${list}</details>` : list;
}
