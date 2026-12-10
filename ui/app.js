const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const content = document.querySelector("#content");
const panelPage = document.querySelector("#panel-page");
const panelStatus = document.querySelector("#panel-status");
const statusText = panelStatus.querySelector("span");
const refreshButton = content.querySelector('[data-action="refresh"]');
const viewButtons = content.querySelectorAll("[data-view]");
const dialog = document.querySelector("#details");
const detailHeading = document.querySelector("#detail-title");
const detailBody = document.querySelector("#detail-content");
const detailBack = document.querySelector("#detail-back");
const detailClose = document.querySelector("#detail-close");
const number = new Intl.NumberFormat("zh-CN");
const date = new Intl.DateTimeFormat("zh-CN", {
  month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
});
const fullDate = new Intl.DateTimeFormat("zh-CN", {
  year: "numeric", month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
});
const clockTime = new Intl.DateTimeFormat("zh-CN", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const status = {
  localLive: "本机统计",
  stale: "数据可能已过期", unavailable: "暂无数据",
};
const styles = { aurora: "原生卡片", orbit: "圆弧仪表" };
const themes = { system: "跟随系统", light: "浅色", dark: "深色" };
const pageLabels = { overview: "概览", trend: "最近 7 天", history: "历史周期" };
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
let style = "aurora";
let view = "overview";
let state = { snapshot: null, message: null, refreshing: true };
let selection = null;
let hasModelRows = false;
let hasDeviceRows = false;
let panelMarkup;
let renderedView;
let detailMarkup;
let detailOpener;
let usedPointer = false;
let pinnedHelp;
let copyFeedback;
let refreshRequest;
let refreshFeedback;
let refreshFeedbackTimer;
let exitTimer;
let settingsSession;
let autoHideQueue = Promise.resolve();
let resizeObserver;

const configured = () => Boolean(state.sync?.configured);
const totalsAvailable = () => !configured() || Boolean(state.combinedAvailable);
const totalStatus = (value) => configured() ? "已记录用量" : status[value] ?? "已记录用量";
const unavailable = () => state.sync?.awaitingFirstManifest ? "仅本机，待首次同步" : "合计暂不可用";

function escape(value) {
  return String(value).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;").replaceAll("'", "&#39;");
}

function icon(name) {
  return `<svg class="line-icon" viewBox="0 0 24 24" aria-hidden="true">${iconPaths[name]}</svg>`;
}

function tokenButton(value, { formatted = false, className = "" } = {}) {
  if (!Number.isFinite(value)) return "—";
  const exact = `${number.format(value)} Token`;
  return `<button type="button" class="token-copy${className ? ` ${className}` : ""}" data-copy="${String(value)}" title="复制 ${exact}" aria-label="复制 ${exact}">
    <strong>${formatted ? exact : compact(value)}</strong>${icon("copy")}</button>`;
}

function recordHelp(key) {
  const [label, description] = recordNotes[key];
  return `<span class="record-help" data-note="${key}"><button type="button" class="record-flag" data-action="record-help"
    aria-expanded="false" aria-label="${label}。${description}">${label} <span aria-hidden="true">ⓘ</span></button>
    <span class="record-tip" aria-hidden="true">${description}</span></span>`;
}

function compact(value) {
  const magnitude = Math.abs(value);
  if (magnitude < 10_000) return String(value);
  const large = magnitude >= 100_000_000;
  const tenths = Math.round(magnitude / (large ? 10_000_000 : 1000));
  return `${value < 0 ? "-" : ""}${(tenths / 10).toFixed(1)}${large ? "亿" : "万"}`;
}

function percentage(value) {
  if (value == null) return "—";
  if (value > 0 && value < 0.1) return "<0.1%";
  return `${Number(value.toFixed(1))}%`;
}

const time = (value, format = date) => {
  const local = new Date(value * 1000);
  return Number.isFinite(local.getTime()) ? format.format(local) : "—";
};
const shortDay = (value) => value.slice(5).split("-").map(Number).join("/");
const shortDate = (value) => {
  const local = new Date(value * 1000);
  return Number.isFinite(local.getTime()) ? `${local.getMonth() + 1}/${local.getDate()}` : "—";
};
const clampPercent = (value) => Math.max(0, Math.min(100, value));
const shareOf = (value, total) => total > 0 ? 100 * value / total : null;
const remainingQuota = (quota) => Number.isFinite(quota?.usedPercent) ? clampPercent(100 - quota.usedPercent) : null;
const cycles = (snapshot) => [snapshot.currentCycle, ...snapshot.cycleHistory].filter(Boolean);
const findDay = (snapshot, key) => [snapshot.today, ...snapshot.recentDays].find((entry) => entry.day === key);
const findCycle = (snapshot, key) => cycles(snapshot).find((entry) => entry.startsAt === Number(key));
const devices = () => state.devices ?? [];
const asOf = () => Math.floor((state.observedAt ?? Date.now() / 1000) * 1000);

function dayInterval(value) {
  const [year, month, day] = value.split("-").map(Number);
  const from = new Date(year, month - 1, day).getTime();
  const ending = new Date(year, month - 1, day + 1).getTime();
  return [from, Math.min(ending, asOf())];
}

function cycleInterval(cycle) {
  return [Math.ceil(cycle.startsAt * 1000), Math.min(Math.floor(cycle.endsAt * 1000), asOf())];
}

function coverage(entry, [from, to], tokens) {
  let scanned = from;
  let overlaps = false;
  for (const part of entry.coverage) {
    if (part.toMs <= from || part.fromMs >= to) continue;
    overlaps = true;
    if (part.fromMs <= scanned) scanned = Math.max(scanned, part.toMs);
  }
  if (to > from && scanned >= to) return "";
  if (overlaps || tokens > 0) return "部分记录";
  return entry.isLocal ? "未扫描" : "未收到";
}

function deviceReading(entry, interval, tokens) {
  const note = coverage(entry, interval, tokens);
  return { note, visible: tokens != null && (tokens > 0 || !note) };
}

function progressBar(value, className = "") {
  return `<span class="progress-track${className ? " " + className : ""}" aria-hidden="true"><i data-progress="${clampPercent(value)}"></i></span>`;
}

function deviceTiles(kind, key, interval, total) {
  return devices().map((entry) => {
    const record = kind === "day" ? findDay(entry.snapshot, key) : findCycle(entry.snapshot, key);
    const tokens = record?.displayedTokens;
    const { note, visible } = deviceReading(entry, interval, tokens);
    const mac = entry.device.platform === "macos";
    const activity = !entry.isLocal && entry.updatedAt != null ? ` · 服务端更新 ${time(entry.updatedAt)}` : "";
    const name = escape(entry.device.name);
    const share = visible ? shareOf(tokens, total) : null;
    return `<div class="device-tile openable-row">
      <button type="button" class="device-description row-open" data-${kind}="${escape(key)}" data-device="${escape(entry.device.id)}">
        <span class="device-icon" title="${mac ? "macOS" : "Windows"}${activity}">${icon(mac ? "laptop" : "monitor")}</span>
        <span class="device-name" title="${name}">${name}</span>
        ${entry.isLocal ? '<span class="local-badge" title="本机" role="img" aria-label="本机"></span>' : ""}
        <i class="chevron" aria-hidden="true"></i>
      </button>
      <div class="device-reading">${visible ? tokenButton(tokens) : ""}
        ${note === "部分记录" ? recordHelp("partial") : note || !visible ? `<small>${note || "记录不足"}</small>` :
          share != null ? `<small title="占已记录合计">${escape(percentage(share))}</small>` : ""}</div>
      ${progressBar(share ?? 0, "device-progress")}
    </div>`;
  }).join("");
}

function syncStatus() {
  const { configured: enabled, syncing, lastSuccessAt, error, pendingDays } = state.sync ?? {};
  if (!enabled) return "";
  const last = lastSuccessAt != null ? `上次同步 ${time(lastSuccessAt)}` : "";
  const pending = pendingDays > 0 ? `${pendingDays} 天待同步` : "";
  const primary = error ? "同步异常" : syncing ? "正在同步…" : pending || last || "等待首次同步";
  const summary = last && primary !== last ? `${primary} · ${last}` : primary;
  const description = [summary, error, pending !== primary && pending].filter(Boolean).join(" · ");
  return `<span class="sync-status${error ? " warning" : ""}" role="status" title="${escape(description)}">
    ${icon("cloud")}<span>${escape(summary)}</span>
  </span>`;
}

function duplicateNotice(tokens) {
  if (!(tokens > 0)) return "";
  const message = `重复记录已去重，设备分项相加比合计多 ${number.format(tokens)} Token。`;
  return `<p class="duplicate-note" title="${message}">${message}</p>`;
}

function deviceSection(title, kind, key, interval, total, duplicateTokens) {
  if (!configured() || !devices().length) return "";
  return `<section class="device-section">
    <div class="section-heading"><h3>${title}</h3>${syncStatus()}</div>
    <div class="device-grid">${deviceTiles(kind, key, interval, total)}</div>
    ${duplicateNotice(duplicateTokens)}
  </section>`;
}

function duplicatesFor(kind, record) {
  const key = kind === "day" ? record.day : record.startsAt;
  const sum = devices().reduce((total, entry) => {
    const detail = kind === "day" ? findDay(entry.snapshot, key) : findCycle(entry.snapshot, key);
    return total + (detail?.displayedTokens ?? 0);
  }, 0);
  return sum - record.displayedTokens;
}

function countdown(resetsAt, clock) {
  if (!Number.isFinite(resetsAt)) return "暂无重置时间";
  const seconds = resetsAt - clock;
  if (seconds <= 0) return "重置时间已过，等待新额度";
  if (seconds < 60) return "即将重置";
  const minutes = Math.floor(seconds / 60);
  const hours = Math.floor(minutes / 60);
  const days = Math.floor(hours / 24);
  if (days) return `${days} 天${hours % 24 ? ` ${hours % 24} 小时` : ""}后重置`;
  return hours ? `${hours} 小时后重置` : `${minutes} 分钟后重置`;
}

function quotaPace(quota, clock, remaining) {
  const { startsAt, resetsAt } = quota ?? {};
  const duration = resetsAt - startsAt;
  if (![startsAt, resetsAt, clock, duration].every(Number.isFinite) || duration <= 0) return null;
  const elapsed = clampPercent(100 * ((clock - startsAt) / duration));
  const daysLeft = (resetsAt - clock) / 86400;
  const hint = daysLeft >= 1 ? `剩余日均可用 ${Math.round(remaining / daysLeft)}%`
    : daysLeft > 0 ? `重置前可用 ${Math.round(remaining)}%` : "";
  return { remainingTime: 100 - elapsed, hint };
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

function usageMetrics(usage, withComposition = false) {
  const values = [["输入", usage.inputTokens], ["其中缓存", usage.cachedInputTokens], ["输出", usage.outputTokens]];
  const hitRate = usage.inputTokens > 0 ? percentage(100 * (usage.cachedInputTokens / usage.inputTokens)) : "";
  return `${withComposition ? tokenComposition(usage) : ""}<div class="metrics">${values.map(([label, value], index) => `
    <div class="metric"><div class="metric-label"><i aria-hidden="true"></i>${label}${index === 1 && hitRate ? `<span class="hit-rate" title="缓存命中率">${escape(hitRate)}</span>` : ""}</div>
      ${tokenButton(value, { className: index === 1 ? "copy-cache" : "" })}</div>`).join("")}</div>`;
}

function models(usage, collapsible) {
  if (!usage?.length) return "";
  const modelTokens = usage.map((entry) => entry.usage.inputTokens + entry.usage.outputTokens);
  const total = modelTokens.reduce((sum, tokens) => sum + tokens, 0);
  const list = `<div class="model-list">${usage.map((entry, index) => {
    const share = shareOf(modelTokens[index], total);
    const name = escape(entry.model ?? "未知模型");
    return `<details name="${collapsible ? "overview" : "detail"}-model" data-disclosure="model:${escape(entry.model ?? "")}">
      <summary><span class="model-name" title="${name}">${name}</span>
        ${share == null ? "" : progressBar(share, "model-progress")}
        <small class="model-share">${escape(percentage(share))}</small><strong>${compact(modelTokens[index])}</strong>
        <i class="chevron" aria-hidden="true"></i></summary>
      ${usageMetrics(entry.usage)}
    </details>`;
  }).join("")}</div>`;
  return collapsible ? `<details class="models" data-disclosure="models"><summary>按模型<i class="chevron" aria-hidden="true"></i></summary>${list}</details>` : list;
}

function updateDashboardHeader(snapshot, clock) {
  const quota = snapshot?.quota;
  const stale = quota && (clock >= quota.resetsAt || Math.abs(clock - quota.fetchedAt) > 600);
  const warning = stale ? "额度为上次记录" : snapshot?.quotaRefreshFailed ? "暂时无法获取额度"
    : snapshot?.status === "stale" ? "部分用量未能更新" : !snapshot && !state.refreshing ? "暂无数据" : "";
  const refreshing = Boolean(state.refreshing || refreshRequest);
  const busy = Boolean(refreshing || state.sync?.syncing);
  const label = refreshing ? "正在刷新…" : refreshFeedback?.text ?? (warning || (configured() ? "多设备用量" : "本机用量"));
  if (statusText.textContent !== label) {
    statusText.textContent = label;
    panelStatus.title = label;
  }
  panelStatus.classList.toggle("warning", !refreshing && Boolean(refreshFeedback?.warning ?? warning));
  panelStatus.classList.toggle("busy", refreshing);
  refreshButton.classList.toggle("refreshing", busy);
  refreshButton.disabled = busy;
}

function quotaArc(remaining, pace) {
  const path = 'd="M18.493 72.5 A41 41 0 1 1 89.507 72.5" pathLength="100" stroke-linecap="round"';
  const angle = (150 + 2.4 * (pace?.remainingTime ?? 0)) * Math.PI / 180;
  return `<svg class="quota-arc" viewBox="0 0 108 100" aria-hidden="true">
    <path class="arc-track" ${path}/>
    ${remaining > 0 ? `<path class="arc-fill" ${path} stroke-dasharray="${remaining} 100"/>` : ""}
    ${pace ? `<circle class="pace-dot" r="3.5" cx="${(54 + 41 * Math.cos(angle)).toFixed(3)}"
      cy="${(52 + 41 * Math.sin(angle)).toFixed(3)}" data-pace="${pace.remainingTime.toFixed(1)}"/>` : ""}
  </svg>`;
}

function paceBadge(remaining, pace) {
  if (!pace) return "";
  if (pace.remainingTime <= 0) return '<span class="pace-badge warning">等待新额度</span>';
  const difference = remaining - pace.remainingTime;
  const ahead = difference >= 5;
  const behind = difference < -5;
  const label = ahead ? `节奏宽裕 +${Math.round(difference)}%`
    : behind ? `消耗偏快 -${Math.round(-difference)}%` : "节奏均衡";
  return `<span class="pace-badge${ahead ? " ahead" : behind ? " warning" : ""}">${escape(label)}</span>`;
}

function quotaCard(quota, { clock, remaining, pace }) {
  const hasQuota = remaining != null;
  const hasReset = Number.isFinite(quota?.resetsAt);
  const amount = hasQuota ? `${Math.round(remaining)}<small>%</small>` : "—";
  const reset = `<div class="reset"><strong>${countdown(quota?.resetsAt, clock)}</strong>
    <small>${hasReset ? time(quota.resetsAt) : "等待官方数据"}</small></div>`;
  const used = `<p class="used">${hasQuota ? `已使用 ${Math.round(100 - remaining)}%` : "暂无额度数据"}</p>`;
  const pacingNote = pace ? `<p class="pacing-note"><b>时间剩余 ${Math.round(pace.remainingTime)}%</b>${pace.hint ?
    `<span class="pace-divider" aria-hidden="true"> · </span><span class="pace-hint">${pace.hint}</span>` : ""}</p>` : "";
  const amountLabel = `<p class="amount">${amount}</p>`;
  return `<section class="card quota-card">
    <div class="section-heading"><h2>本周剩余额度</h2>${paceBadge(remaining, pace)}</div>
    ${style === "orbit" ? `<div class="quota-orbit">
      <div class="quota-dial">${quotaArc(remaining, pace)}${amountLabel}</div>
      <div class="orbit-reading">${reset}${used}${pacingNote}</div>
    </div>` : `<div class="quota-amount">${amountLabel}${reset}</div>
      <div class="quota-track" aria-hidden="true">
        <i class="quota-fill" data-progress="${remaining ?? 0}"></i>
        ${pace ? `<i class="time-marker" data-pace="${pace.remainingTime.toFixed(1)}"></i>` : ""}
      </div>
      <div class="quota-caption">${pacingNote}${used}</div>`}
  </section>`;
}

function dayQuota(day) {
  const segments = day.quotaSegments ?? [];
  if (segments.length > 2) return `<strong>${segments.length} 段</strong><small>按重置分段</small>`;
  if (segments.length) return `<span class="quota-parts">${segments.map((part) => `<span>
    <strong>${escape(percentage(part.consumedPercent ?? part.recordedConsumedPercent))}</strong>
    <small>${part.startsWithReset ? "重置后" : "重置前"}</small>
    ${part.consumedPercent == null && part.recordedConsumedPercent != null ? '<small class="warning">已记录</small>' : ""}
  </span>`).join("")}</span>`;
  return `<strong>${escape(percentage(day.quotaConsumedPercent ?? day.recordedQuotaConsumedPercent))}</strong>
    ${day.quotaConsumedPercent == null && day.recordedQuotaConsumedPercent != null ? '<small class="warning">已记录</small>' : ""}`;
}

function cycleSummary(cycle) {
  const visible = totalsAvailable();
  const source = visible ? cycle ? totalStatus(cycle.status) : "暂无数据" : unavailable();
  const label = `<span>当前周期累计</span><small${visible ? "" : ' class="warning"'}>${source}</small>`;
  return `<section class="card current-cycle${cycle ? " openable-row" : ""}">
    ${cycle ? `<button type="button" class="cycle-open row-open" data-cycle="${escape(cycle.startsAt)}">${label}</button>`
      : `<div class="cycle-open">${label}</div>`}
    ${cycle && visible ? tokenButton(cycle.displayedTokens) : "<strong>—</strong>"}
    <small>额度已用 ${escape(percentage(cycle?.quotaUsedPercent))}</small>
    ${cycle ? '<i class="chevron" aria-hidden="true"></i>' : ""}
  </section>`;
}

function overview(snapshot, quotaPresentation) {
  const footer = `<footer class="footer">
    <span${snapshot?.quota ? ` title="${time(snapshot.quota.fetchedAt, fullDate)}"` : ""}>${snapshot?.quota ?
      "额度更新于 " + time(snapshot.quota.fetchedAt, clockTime) : "等待官方额度"}</span>
    ${exitTimer ? `<div class="confirm-exit"><button type="button" data-action="exit-cancel">取消</button>
      <button type="button" class="affirm-exit" data-action="exit">确认退出？</button></div>`
      : '<button type="button" data-action="exit" aria-label="退出 Codex Usage">退出</button>'}
  </footer>`;
  if (!snapshot) {
    const loading = state.refreshing ? "正在读取本机用量…" : state.message || "暂时没有可显示的用量数据";
    return `<p class="empty" role="status">${escape(loading)}</p>${footer}`;
  }
  const { today, currentCycle, quota } = snapshot;
  const visible = totalsAvailable();
  const hasModels = visible && Boolean(today.modelUsage?.length);
  return `<div class="scroll-region"><div class="overview-scroll" data-scroll><div class="overview-items">
      ${state.message ? `<p class="notice" role="status">${escape(state.message)}
        ${state.message.startsWith("未找到 Codex Home") ? '<button type="button" data-action="choose">重新选择</button>' : ""}</p>` : ""}
      ${quotaCard(quota, quotaPresentation)}
      <section class="card today">
        <div class="today-heading">
          <div><h2>${configured() ? "今日已记录合计" : "本机今日 Token"}</h2>
            ${visible ? tokenButton(today.displayedTokens, { className: "today-value" })
              : `<p class="total-unavailable" role="status">${unavailable()}</p>`}</div>
          <button class="today-quota" type="button" data-day="${escape(today.day)}">
            <span class="today-quota-label">当日额度消耗<i class="chevron" aria-hidden="true"></i></span>${dayQuota(today)}
          </button>
        </div>
        ${visible ? usageMetrics(today.localUsage, true) : ""}
        ${hasModels ? models(today.modelUsage, true) : ""}
      </section>
      ${deviceSection("同步设备", "day", today.day, dayInterval(today.day), visible ? today.displayedTokens : null, visible ? state.duplicateTokens : 0)}
      ${cycleSummary(currentCycle)}
    </div></div><div class="scroll-fade" aria-hidden="true" hidden></div></div>
    ${footer}`;
}

function trend({ today, recentDays }) {
  const days = recentDays;
  if (!days.length) return '<p class="empty">暂无趋势数据</p>';
  const visible = totalsAvailable();
  const largest = visible ? Math.max(1, ...days.map((day) => day.displayedTokens)) : 1;
  const total = visible ? days.reduce((sum, day) => sum + day.displayedTokens, 0) : 0;
  const active = selection?.highlightedDay;
  return `<div class="page-scroll" data-scroll>
    <section class="card trend-summary">
      ${visible ? `<div class="section-heading">
        <div><h2>${configured() ? "7 天已记录合计" : "7 天本机合计"}</h2>${tokenButton(total, { className: "today-value" })}</div>
        <div class="trend-average"><small>日均 Token</small><strong>${compact(Math.trunc(total / days.length))}</strong></div>
      </div>
      <div class="trend-chart" role="group" aria-label="最近 7 天 Token">
        ${days.map((day) => {
          const label = `${day.day === today.day ? "今天" : shortDay(day.day)} · ${number.format(day.displayedTokens)} Token`;
          return `<div class="trend-column${day.day === today.day ? " is-today" : ""}" title="${escape(label)}" role="img" aria-label="${escape(label)}">
            <span class="trend-bar" aria-hidden="true"><i data-progress="${clampPercent(shareOf(day.displayedTokens, largest))}"></i></span>
            <small aria-hidden="true">${escape(shortDay(day.day))}</small>
          </div>`;
        }).join("")}
      </div>` : `<p class="total-unavailable" role="status">${unavailable()}</p>`}
    </section>
    <section class="card trend-list" aria-label="最近 7 天明细">
      <div class="table-label day-columns"><span>日期</span><span>${configured() ? "已记录 Token" : "本机 Token"}</span>
        <span>额度消耗 <button type="button" data-action="explanation" aria-label="额度消耗说明" title="额度消耗说明">ⓘ</button></span></div>
      <div class="rows">${[...days].reverse().map((day) => {
        const segments = day.quotaSegments ?? [];
        const partial = segments.some((part) => part.consumedPercent == null && part.recordedConsumedPercent != null)
          || (day.quotaConsumedPercent == null && day.recordedQuotaConsumedPercent != null);
        return `<div class="day-columns row${day.day === active ? " active" : ""} openable-row">
          <button type="button" class="row-open day-open" data-day="${escape(day.day)}" aria-label="查看 ${escape(day.day)} 的详情">
            ${escape(shortDay(day.day))}${day.day === today.day ? '<span class="day-tag">今天</span>' : ""}</button>
          ${visible ? tokenButton(day.displayedTokens) : "<span>—</span>"}
          <span class="day-quota">${dayQuota(day)}
            ${partial ? `<span class="quota-flag">${recordHelp("incomplete")}</span>` : ""}</span>
          <i class="chevron" aria-hidden="true"></i>
        </div>`;
      }).join("")}</div>
    </section>
  </div>`;
}

function cycleQuota(cycle, expanded = false) {
  const last = cycle.quotaUsedPercent == null ? cycle.lastRecordedQuota : null;
  const used = cycle.quotaUsedPercent ?? last?.usedPercent;
  if (used == null) return expanded ? '<p class="muted">额度记录不足</p>' : '<span class="muted" title="额度记录不足">—</span>';
  const label = last ? "最后记录" : "额度已用";
  return `<div class="cycle-quota${used > 90 ? " warning" : ""}">
    ${expanded ? `<small>${label}</small>` : ""}
    <div class="cycle-quota-reading"${last ? ` title="${label} · ${time(last.fetchedAt, fullDate)}"` : ""}>
      ${progressBar(used)}<strong>${escape(percentage(used))}</strong>
    </div>
    ${last ? recordHelp("incomplete") : ""}
  </div>`;
}

function history(snapshot) {
  const entries = cycles(snapshot);
  const visible = totalsAvailable();
  return `<div class="page-scroll" data-scroll>
    ${visible ? "" : `<p class="notice" role="status">${unavailable()}</p>`}
    ${entries.length ? `
      <div class="table-label cycle-columns"><span>周期</span><span>${configured() ? "已记录 Token" : "本机 Token"}</span><span>额度已用</span></div>
      <div class="history-list">${entries.map((cycle) => {
        const current = cycle === snapshot.currentCycle;
        return `<div class="card cycle-columns row${current ? " active" : ""} openable-row">
          <div class="cycle-description"><button type="button" class="row-open" data-cycle="${escape(cycle.startsAt)}">
            ${shortDate(cycle.startsAt)} – ${shortDate(cycle.endsAt)}${current ? '<span class="day-tag">当前</span>' : ""}</button>
            <div class="cycle-notes">${visible ? `<small>${totalStatus(cycle.status)}</small>` : ""}${cycle.boundaryIsEstimated ? recordHelp("boundary") : ""}</div></div>
          ${visible ? tokenButton(cycle.displayedTokens) : "<span>—</span>"}
          ${cycleQuota(cycle)}
          <i class="chevron" aria-hidden="true"></i>
        </div>`;
      }).join("")}</div>` : '<p class="empty">暂无周期历史</p>'}
  </div>`;
}

function consumption(complete, recorded) {
  if (complete != null) return `额度消耗 ${escape(percentage(complete))}`;
  if (recorded != null) return `已记录消耗 ${escape(percentage(recorded))} ${recordHelp("incomplete")}`;
  return "额度记录不足";
}

function deviceNote(note) {
  return note === "部分记录" ? recordHelp("partial") : note || "记录不足";
}

function detailTotal(tokens, source, reading) {
  return reading.visible ? `<div class="detail-total">
    ${tokenButton(tokens, { formatted: true })}
    ${reading.note ? deviceNote(reading.note) : source ? `<span class="source-tag">${source}</span>` : ""}
  </div>` : `<p class="total-unavailable" role="status">${reading.note ? deviceNote(reading.note) : unavailable()}</p>`;
}

function dayConsumption(day) {
  const segments = day.quotaSegments ?? [];
  return `<section class="card detail-section">
    <h3>当日额度消耗</h3>
    ${segments.length ? `<ol class="quota-timeline">
      ${segments.map((part) => `<li>
        <div class="section-heading"><span>${part.startsWithReset ? "重置后" : "重置前"}</span>
          <strong>${escape(percentage(part.consumedPercent ?? part.recordedConsumedPercent))}</strong></div>
        <div class="segment-meta"><small>${time(part.startsAt)} – ${time(part.endsAt)}</small>
          ${part.consumedPercent == null && part.recordedConsumedPercent != null ? recordHelp("incomplete") :
            part.consumedPercent == null ? "<small>额度记录不足</small>" : ""}</div>
      </li>`).join("")}
    </ol>` : `<p class="single-consumption">${consumption(day.quotaConsumedPercent, day.recordedQuotaConsumedPercent)}</p>`}
  </section>`;
}

function dayDetail(day, entry) {
  const interval = dayInterval(day.day);
  const shown = entry ? deviceReading(entry, interval, day.displayedTokens) : { visible: totalsAvailable() };
  const total = shown.visible ? day.displayedTokens : null;
  return `<section class="card detail-section detail-hero">
    ${detailTotal(day.displayedTokens, entry ? "设备记录" : totalStatus(day.status), shown)}
    ${shown.visible ? usageMetrics(day.localUsage, true) : ""}
  </section>
  ${entry ? "" : dayConsumption(day)}
  ${shown.visible && day.modelUsage?.length ? `<section class="card detail-section"><h3>模型分布</h3>${models(day.modelUsage, false)}</section>` : ""}
  ${entry ? "" : deviceSection("设备分项", "day", day.day, interval, total, shown.visible ? duplicatesFor("day", day) : 0)}`;
}

function cycleDetail(cycle, entry) {
  const interval = cycleInterval(cycle);
  const shown = entry ? deviceReading(entry, interval, cycle.displayedTokens) : { visible: totalsAvailable() };
  const total = shown.visible ? cycle.displayedTokens : null;
  return `<section class="card detail-section detail-hero">
    <p class="cycle-dates">${time(cycle.startsAt, fullDate)} 至 ${time(cycle.endsAt, fullDate)}
      ${cycle.boundaryIsEstimated ? recordHelp("boundary") : ""}</p>
    ${detailTotal(cycle.displayedTokens, entry ? "设备记录" : totalStatus(cycle.status), shown)}
    ${entry ? "" : cycleQuota(cycle, true)}${shown.visible ? usageMetrics(cycle.usage) : ""}
  </section>
  ${entry ? "" : deviceSection("设备分项", "cycle", cycle.startsAt, interval, total, shown.visible ? duplicatesFor("cycle", cycle) : 0)}
  ${cycle.dailyUsage?.length && (entry || shown.visible) ? `<section class="card detail-section">
    <h3>周期内每日用量</h3>
    <div class="cycle-days">${cycle.dailyUsage.map((day) => {
      const reading = entry ? deviceReading(entry, cycleInterval(day), day.displayedTokens) : { visible: true };
      const wholeDay = entry && findDay(entry.snapshot, day.day) ?
        `<button type="button" class="text-button" data-day="${escape(day.day)}" data-device="${escape(entry.device.id)}">全天明细</button>` : "";
      return `<div class="cycle-day">
        <div><strong>${escape(day.day)}</strong>
          <small>${entry ? `${time(day.startsAt)} – ${time(day.endsAt)}` :
            consumption(day.quotaConsumedPercent, day.recordedQuotaConsumedPercent)}</small>${wholeDay}
        </div>
        <div class="cycle-day-reading">${reading.visible ? tokenButton(day.displayedTokens) : ""}
          <small>${entry ? reading.note && deviceNote(reading.note) : totalStatus(day.status)}</small>
          ${reading.visible && total > 0 ? progressBar(shareOf(day.displayedTokens, total), "cycle-day-progress") : ""}
        </div>
      </div>`;
    }).join("")}</div></section>` : ""}`;
}

function disclosureState(scope) {
  return new Set([...scope.querySelectorAll("details[open]")].map((item) => item.dataset.disclosure));
}

function restoreDisclosures(scope, disclosed) {
  for (const item of scope.querySelectorAll("details")) item.open = disclosed.has(item.dataset.disclosure);
}

function detailPosition() {
  return { scroll: dialog.scrollTop, disclosed: disclosureState(detailBody) };
}

function dialogHeader(title, backLabel = "") {
  if (detailHeading.textContent !== title) {
    detailHeading.textContent = title;
    detailHeading.title = title;
  }
  if (!detailBack) return;
  detailBack.hidden = !backLabel;
  const text = detailBack.querySelector("span");
  if (text && text.textContent !== backLabel) text.textContent = backLabel;
}

function showDetail(position, backgroundRefresh = false) {
  if (!selection || selection.kind === "settings") return;
  const entry = selection.deviceId ? devices().find((item) => item.device.id === selection.deviceId) : null;
  const snapshot = selection.deviceId ? entry?.snapshot : state.snapshot;
  const missing = '<p>此设备或日期已不在当前记录中。</p>';
  let title, markup;
  if (selection.kind === "explanation") {
    title = "额度消耗说明";
    markup = '<p>每段按各自周期额度计算，Token 为全天总量。</p><p>已记录消耗仅包含可确认的增量。</p>';
  } else if (selection.kind === "day") {
    const day = snapshot && findDay(snapshot, selection.key);
    title = entry ? `${entry.device.name} · ${selection.key}` : selection.key;
    markup = day ? dayDetail(day, entry) : missing;
  } else {
    const cycle = snapshot && findCycle(snapshot, selection.key);
    title = entry ? `${entry.device.name} · 周期详情` : cycle && cycle === snapshot.currentCycle ? "当前周期详情" : "历史周期详情";
    markup = cycle ? cycleDetail(cycle, entry) : missing;
  }
  dialogHeader(title, selection.parent?.label ?? pageLabels[view]);
  if (!backgroundRefresh || detailMarkup !== markup) {
    detailMarkup = markup;
    detailBody.innerHTML = markup;
    applyProgress(detailBody);
    if (position) restoreDisclosures(detailBody, position.disclosed);
    dialog.scrollTop = position?.scroll ?? 0;
  }
  if (!dialog.open) dialog.showModal();
}

function settingsMarkup() {
  const path = escape(state.codexHome ?? "未找到 Codex Home");
  const theme = document.documentElement.dataset.theme;
  return `<section class="card prefs-section">
    <h3>外观</h3>
    <div class="looks-switch" role="group" aria-label="界面样式">${Object.entries(styles).map(([key, label]) =>
      `<button type="button" data-style="${key}" aria-pressed="${key === style}">
        <span class="style-preview" aria-hidden="true">
          ${key === "aurora" ? '<span class="preview-capsule"><i></i></span>' : quotaArc(72)}
          <span class="style-check">${icon("check")}</span>
        </span>
        <span>${label}</span>
      </button>`).join("")}</div>
    <div class="theme-row">
      <span id="theme-label">主题</span>
      <div class="theme-switch" role="group" aria-labelledby="theme-label">${Object.entries(themes).map(([key, label]) =>
        `<button type="button" data-theme="${key}" aria-pressed="${key === theme}">${label}</button>`).join("")}</div>
    </div>
  </section><section class="card prefs-section">
    <h3>本机目录</h3>
    <div class="path-control"><div class="path-capsule">${icon("folder")}<code id="settings-home-path" title="${path}">${path}</code></div>
      <button type="button" class="secondary-action" data-action="choose" aria-label="更改本机目录">更改…</button></div>
    <p id="settings-path-feedback" class="setting-feedback error" role="status"></p>
  </section><section class="card prefs-section">
    <div class="section-heading"><h3>设备同步</h3>
      <span id="settings-sync-state" class="sync-state" data-enabled="${configured()}">${configured() ? "已启用" : "未启用"}</span>
    </div>
    <div id="sync-fields" role="region" aria-label="设备同步设置"></div>
  </section>`;
}

function settingsFields(settings) {
  return `<form id="sync-form" class="sync-form">
    <fieldset>
      <label>设备名称<input name="deviceName" type="text" value="${escape(settings.deviceName)}" required></label>
      <label>同步服务器<input name="serverUrl" type="url" value="${escape(settings.serverUrl)}" placeholder="https://example.test/api/codex-usage" autocapitalize="off" spellcheck="false" required></label>
      <div class="token-field"><label for="sync-token">专用同步令牌</label>
        <input id="sync-token" name="token" type="password" autocomplete="new-password" autocapitalize="off" spellcheck="false" ${settings.tokenConfigured ? 'placeholder="已保存，可留空沿用"' : "required"}>
        <button type="button" class="icon-button" data-action="settings-token" aria-label="显示令牌" title="显示令牌" aria-pressed="false">${icon("eye")}</button></div>
      <p class="setting-help">${settings.tokenConfigured ? "同一服务器留空沿用令牌。更换服务器时请重新填写。" : "在要同步的设备上填写相同服务器地址和专用令牌。"}</p>
      <p class="setting-feedback" role="status"></p>
      <div class="setting-actions">
        <button type="button" class="secondary-action" data-action="settings-test">测试连接</button>
        <button type="button" data-action="settings-cancel">取消</button>
        ${settings.enabled ? '<button type="button" data-action="settings-disable">停用同步</button>' : ""}
        <button type="submit" class="primary">${settings.enabled ? "保存" : "保存并启用"}</button>
      </div>
    </fieldset>
  </form>`;
}

function setAutoHidePaused(paused) {
  const command = autoHideQueue.then(() => invoke("set_panel_auto_hide_paused", { paused }));
  autoHideQueue = command.catch(() => {});
  return command;
}

function releaseAutoHide(session) {
  if (!session?.needsRelease) return;
  session.needsRelease = false;
  setAutoHidePaused(false).catch(() => {});
}

function showSettingsShell() {
  if (selection?.kind === "settings") return;
  selection = { kind: "settings" };
  detailMarkup = undefined;
  dialogHeader("设置", pageLabels[view]);
  detailBody.innerHTML = settingsMarkup();
  if (!dialog.open) dialog.showModal();
  dialog.scrollTop = 0;
  render();
}

function openSettings(opener) {
  if (settingsSession) return;
  clearExit();
  clearCopyFeedback();
  dismissRecordHelp();
  detailOpener = opener ?? detailOpener;
  settingsSession = {};
  void loadSyncSettings(settingsSession);
}

async function loadSyncSettings(session) {
  if (session.loading) return;
  session.loading = true;
  try {
    if (!session.paused) {
      session.needsRelease = true;
      await setAutoHidePaused(true);
      if (settingsSession !== session) return;
      session.paused = true;
    }
    showSettingsShell();
    const fields = detailBody.querySelector("#sync-fields");
    if (fields) fields.innerHTML = '<p class="setting-help" role="status">正在读取同步设置…</p>';
    const settings = await invoke("sync_settings");
    if (settingsSession === session && dialog.open && fields) {
      fields.innerHTML = settingsFields(settings);
      const syncState = detailBody.querySelector("#settings-sync-state");
      if (syncState) {
        syncState.dataset.enabled = String(settings.enabled);
        syncState.textContent = settings.enabled ? "已启用" : "未启用";
      }
    }
  } catch (error) {
    if (settingsSession !== session) return;
    if (!session.paused) {
      releaseAutoHide(session);
      showSettingsShell();
    } else if (!dialog.open) {
      closeDetails();
      onError();
      return;
    }
    const fields = detailBody.querySelector("#sync-fields");
    if (fields) fields.innerHTML = `<p class="setting-feedback error" role="alert">${escape(settingsError(error))}</p>
      <button type="button" class="text-button" data-action="settings-retry">重试</button>`;
  } finally {
    session.loading = false;
  }
}

function settingsError(error) {
  return typeof error === "string" ? error : "暂时无法访问设备同步设置，请重试。";
}

function refreshSettingsPath() {
  const path = detailBody.querySelector("#settings-home-path");
  const text = state.codexHome ?? "未找到 Codex Home";
  if (path && path.textContent !== text) {
    path.textContent = text;
    path.title = text;
  }
  const feedback = detailBody.querySelector("#settings-path-feedback");
  if (feedback && state.message?.startsWith("请选择包含 sessions")) feedback.textContent = state.message;
}

async function chooseHome() {
  const feedback = detailBody.querySelector("#settings-path-feedback");
  if (feedback) feedback.textContent = "";
  try {
    await invoke("select_codex_home");
  } catch {
    if (feedback) feedback.textContent = "无法打开目录选择器，请重试。";
    else onError();
  }
}

function changeStyle(chosen) {
  if (!Object.hasOwn(styles, chosen)) return;
  style = chosen;
  localStorage.setItem?.("interfaceStyle", style);
  for (const button of detailBody.querySelectorAll("[data-style]")) {
    button.setAttribute("aria-pressed", String(button.dataset.style === style));
  }
  render();
}

function changeTheme(chosen) {
  if (!Object.hasOwn(themes, chosen)) return;
  document.documentElement.dataset.theme = chosen;
  localStorage.setItem?.("interfaceTheme", chosen);
  for (const button of detailBody.querySelectorAll("[data-theme]")) {
    button.setAttribute("aria-pressed", String(button.dataset.theme === chosen));
  }
}

function toggleTokenVisibility(button) {
  const token = button.form?.elements.token;
  if (!token) return;
  const show = token.type === "password";
  token.type = show ? "text" : "password";
  const label = show ? "隐藏令牌" : "显示令牌";
  button.setAttribute("aria-label", label);
  button.setAttribute("aria-pressed", String(show));
  button.title = label;
  button.innerHTML = icon(show ? "eyeOff" : "eye");
}

async function submitSyncSettings(form, action) {
  const session = settingsSession;
  const testing = action === "test";
  if (!session || session.operation || (testing && form.reportValidity?.() === false)) return;
  const restoreFocus = !usedPointer;
  const enabled = action === "save";
  const values = form.elements;
  const fields = {
    deviceName: values.deviceName.value,
    serverUrl: values.serverUrl.value,
    token: enabled || testing ? values.token.value : "",
  };
  const fieldset = form.querySelector("fieldset");
  const feedback = form.querySelector(".setting-feedback");
  session.operation = action;
  fieldset.disabled = true;
  detailBack.disabled = detailClose.disabled = !testing;
  feedback.classList?.remove("success", "error");
  feedback.textContent = testing ? "正在测试连接…" : enabled ? "正在保存设置…" : "正在停用同步…";
  try {
    const result = await invoke(testing ? "test_sync_connection" : "save_sync_settings", {
      input: testing ? fields : { enabled, ...fields },
    });
    if (settingsSession !== session) return;
    if (testing) {
      feedback.classList?.toggle("success", true);
      feedback.textContent = result;
    } else closeDetails(restoreFocus);
  } catch (error) {
    if (settingsSession === session) {
      feedback.classList?.add("error");
      feedback.textContent = settingsError(error);
    }
  } finally {
    session.operation = null;
    if (settingsSession === session) {
      fieldset.disabled = false;
      detailBack.disabled = detailClose.disabled = false;
    }
  }
}

function render() {
  const snapshot = state.snapshot;
  const quota = snapshot?.quota;
  const clock = Date.now() / 1000;
  const remaining = remainingQuota(quota);
  const pace = remaining == null ? null : quotaPace(quota, clock, remaining);
  const low = remaining != null && remaining <= 10 &&
    (!pace || remaining < pace.remainingTime || quota.resetsAt - clock > 2 * 3600);
  const needsModelSpace = totalsAvailable() && Boolean(snapshot?.today.modelUsage?.length);
  const needsDeviceSpace = configured() && devices().length > 0;
  if (needsModelSpace !== hasModelRows || needsDeviceSpace !== hasDeviceRows) {
    hasModelRows = needsModelSpace;
    hasDeviceRows = needsDeviceSpace;
    invoke("resize_usage_panel", { hasModelRows, hasDeviceRows }).catch(onError);
  }
  document.documentElement.dataset.style = style;
  document.documentElement.classList.toggle("low", low);
  updateDashboardHeader(snapshot, clock);
  const pageChanged = renderedView !== view;
  if (pageChanged) {
    renderedView = view;
    content.className = view;
    for (const button of viewButtons) {
      if (button.dataset.view === view) button.setAttribute("aria-current", "page");
      else button.removeAttribute("aria-current");
    }
  }
  const markup = view === "overview" ? overview(snapshot, { clock, remaining, pace }) : snapshot ? { trend, history }[view](snapshot)
    : '<p class="empty">暂无用量数据</p>';
  if (markup !== panelMarkup || pageChanged) {
    const disclosed = pageChanged ? new Set() : disclosureState(panelPage);
    const scroll = pageChanged ? 0 : panelPage.querySelector("[data-scroll]")?.scrollTop ?? 0;
    panelMarkup = markup;
    panelPage.innerHTML = markup;
    restoreDisclosures(panelPage, disclosed);
    applyProgress(panelPage);
    const scrollArea = panelPage.querySelector("[data-scroll]");
    if (scrollArea) scrollArea.scrollTop = scroll;
    resizeObserver?.disconnect();
    const items = panelPage.querySelector(".overview-items");
    if (scrollArea && items && typeof window.ResizeObserver === "function") {
      resizeObserver ??= new window.ResizeObserver(updateScrollFade);
      resizeObserver.observe(scrollArea);
      resizeObserver.observe(items);
    }
  }
  updateScrollFade();
  if (dialog.open && selection?.kind === "settings") refreshSettingsPath();
  else if (dialog.open) showDetail(detailPosition(), true);
}

function applyProgress(scope) {
  for (const item of scope.querySelectorAll("[data-progress]")) item.style.setProperty("--progress", item.dataset.progress + "%");
  for (const marker of scope.querySelectorAll(".time-marker[data-pace]")) marker.style.setProperty("--pace", marker.dataset.pace + "%");
}

function onError() {
  state = { ...state, message: "无法读取用量。", refreshing: false };
  render();
}

function updateScrollFade() {
  const area = panelPage.querySelector(".overview-scroll");
  const fade = panelPage.querySelector(".scroll-fade");
  if (area && fade) fade.hidden = area.scrollTop + area.clientHeight >= area.scrollHeight - 1;
}

function clearCopyFeedback() {
  if (!copyFeedback) return;
  clearTimeout(copyFeedback.timer);
  if (copyFeedback.output) copyFeedback.output.textContent = "";
  copyFeedback = undefined;
}

function copyWithFallback(value) {
  const host = dialog.open ? dialog : document.body;
  if (!host?.append || !document.createElement || !document.execCommand) return false;
  const focused = document.activeElement;
  const input = document.createElement("textarea");
  input.className = "clipboard-input";
  input.value = value;
  input.readOnly = true;
  input.tabIndex = -1;
  host.append(input);
  try {
    input.select();
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    input.remove();
    focused?.focus?.({ preventScroll: true });
  }
}

async function copyTokens(value) {
  clearCopyFeedback();
  const output = document.querySelector(dialog.open ? "#detail-copy-status" : "#panel-copy-status");
  const request = { output };
  copyFeedback = request;
  if (output) output.textContent = "正在复制…";
  let copied;
  const clipboard = window.navigator?.clipboard;
  try {
    if (clipboard?.writeText) {
      await clipboard.writeText(value);
      copied = true;
    } else copied = copyWithFallback(value);
  } catch {
    if (copyFeedback !== request) return;
    copied = copyWithFallback(value);
  }
  if (copyFeedback !== request) return;
  if (output) output.textContent = copied ? `已复制 ${number.format(Number(value))} Token` : "复制失败，请重试。";
  request.timer = setTimeout(clearCopyFeedback, 1600);
}

function clearRefreshFeedback() {
  clearTimeout(refreshFeedbackTimer);
  refreshFeedback = undefined;
  refreshFeedbackTimer = undefined;
}

async function refreshManually() {
  if (refreshRequest || state.refreshing || state.sync?.syncing) return;
  const request = {};
  refreshRequest = request;
  clearRefreshFeedback();
  render();
  let text, warning;
  try {
    const updated = await invoke("refresh_usage");
    text = updated === true ? "刚刚已更新" : "暂未更新";
    warning = updated !== true;
  } catch {
    text = "刷新失败";
    warning = true;
  }
  if (refreshRequest !== request) return;
  refreshRequest = undefined;
  refreshFeedback = { text, warning };
  refreshFeedbackTimer = setTimeout(() => { clearRefreshFeedback(); render(); }, 1800);
  render();
}

function clearExit() {
  clearTimeout(exitTimer);
  exitTimer = undefined;
}

function cancelExit(restoreFocus = false) {
  clearExit();
  render();
  if (restoreFocus) content.querySelector('[data-action="exit"]')?.focus?.({ preventScroll: true });
}

function requestExit() {
  if (exitTimer) {
    cancelExit();
    return invoke("exit_usage").catch(onError);
  }
  exitTimer = setTimeout(() => cancelExit(document.activeElement?.dataset?.action === "exit"), 3000);
  render();
  content.querySelector('[data-action="exit"]')?.focus?.({ preventScroll: true });
}

function dismissRecordHelp() {
  pinnedHelp?.setAttribute("aria-expanded", "false");
  pinnedHelp = undefined;
}

function toggleRecordHelp(button) {
  const wasOpen = pinnedHelp === button;
  dismissRecordHelp();
  if (!wasOpen) {
    pinnedHelp = button;
    button.setAttribute("aria-expanded", "true");
  }
}

function navigate(page) {
  clearExit();
  clearCopyFeedback();
  dismissRecordHelp();
  view = page;
  render();
}

function restoreOpener(scope, opener) {
  if (!opener) return;
  const keys = ["action", "day", "cycle", "device"];
  const replacement = opener.isConnected ? opener : [...scope.querySelectorAll("button")]
    .find((button) => keys.every((key) => button.dataset[key] === opener.dataset[key]));
  replacement?.focus?.({ preventScroll: true });
}

function closeDetails(restoreFocus = !usedPointer) {
  const session = settingsSession;
  settingsSession = undefined;
  releaseAutoHide(session);
  const opener = detailOpener;
  detailOpener = undefined;
  if (selection?.kind === "settings") {
    const token = detailBody.querySelector('input[name="token"]');
    if (token) token.value = "";
    detailBody.innerHTML = "";
    detailBack.disabled = detailClose.disabled = false;
  }
  selection = null;
  detailMarkup = undefined;
  clearCopyFeedback();
  dismissRecordHelp();
  const wasOpen = dialog.open;
  if (wasOpen) dialog.close();
  render();
  if (restoreFocus) restoreOpener(content, opener);
  else if (wasOpen && content.contains(document.activeElement)) {
    // WebKit 关闭弹窗时也会尝试还原焦点。
    document.activeElement.blur();
  }
}

function showRecord(button) {
  const { day, cycle, device } = button.dataset;
  const kind = day ? "day" : cycle ? "cycle" : "explanation";
  clearExit();
  clearCopyFeedback();
  dismissRecordHelp();
  if (dialog.open && selection) {
    const label = selection.kind === "cycle" ? "周期详情" : "当日详情";
    const parent = { selection, position: detailPosition(), label, opener: button };
    selection = { kind, key: day ?? cycle, deviceId: device, parent, highlightedDay: selection.highlightedDay };
    showDetail();
    if (!usedPointer) detailBack.focus?.({ preventScroll: true });
  } else {
    detailOpener = button;
    selection = { kind, key: day ?? cycle, deviceId: device, highlightedDay: view === "trend" ? day : undefined };
    render();
    showDetail();
  }
}

const savingSync = () => settingsSession?.operation && settingsSession.operation !== "test";

function goBack(hideRoot = false) {
  if (savingSync()) return;
  if (dialog.open || settingsSession) {
    const parent = selection?.parent;
    if (parent) {
      clearCopyFeedback();
      dismissRecordHelp();
      selection = parent.selection;
      showDetail(parent.position);
      if (!usedPointer) restoreOpener(detailBody, parent.opener);
      else if (document.activeElement === detailBack) detailBack.blur();
    } else closeDetails();
  } else if (view !== "overview") navigate("overview");
  else if (hideRoot) {
    clearExit();
    render();
    return invoke("hide_usage").catch(onError);
  }
}

function onKeydown(event) {
  usedPointer = false;
  if (event.defaultPrevented || event.isComposing) return;
  if (event.key === "Escape") {
    event.preventDefault();
    if (!event.repeat) return goBack(true);
    return;
  }
  const target = event.target;
  if (target?.isContentEditable || target?.closest?.("input, textarea, select")) return;
  const { key, metaKey, ctrlKey, altKey, shiftKey } = event;
  if (event.repeat && key === "Enter" && target?.dataset?.action === "exit") event.preventDefault();
  if (shiftKey) return;
  const primary = (metaKey || ctrlKey) && !altKey;
  let action;
  if (primary && key.toLowerCase() === "r") action = refreshManually;
  else if (primary && key === ",") action = () => openSettings(target?.closest?.("button") ?? content.querySelector('[data-action="settings"]'));
  else if (!ctrlKey && ((metaKey && !altKey && key === "[") || (altKey && !metaKey && key === "ArrowLeft"))) action = goBack;
  if (action) {
    event.preventDefault();
    if (!event.repeat) return action();
  }
}

function panelHidden() {
  clearExit();
  refreshRequest = undefined;
  clearRefreshFeedback();
  closeDetails(false);
}

function clickedButton(target) {
  return target.closest("button") ?? target.closest(".openable-row")?.querySelector(".row-open");
}

content.addEventListener("scroll", updateScrollFade, true);
content.addEventListener("toggle", updateScrollFade, true);
window.addEventListener?.("resize", updateScrollFade);

content.addEventListener("click", (event) => {
  const button = clickedButton(event.target);
  if (!button) return;
  const { view: page, day, cycle, action, copy } = button.dataset;
  if (page) return navigate(page);
  if (copy != null) return copyTokens(copy);
  if (action === "record-help") return toggleRecordHelp(button);
  if (action === "settings") return openSettings(button);
  if (day || cycle || action === "explanation") return showRecord(button);
  if (action === "refresh") return refreshManually();
  if (action === "choose") return chooseHome();
  if (action === "exit") return requestExit();
  if (action === "exit-cancel") return cancelExit(true);
});

document.addEventListener("click", (event) => {
  if (!event.target.closest?.('[data-action="record-help"]')) dismissRecordHelp();
});
document.addEventListener("pointerdown", () => { usedPointer = true; }, true);
document.addEventListener("keydown", onKeydown);

dialog.addEventListener("close", () => {
  if (!dialog.open && (selection || settingsSession)) closeDetails();
});
dialog.addEventListener("cancel", (event) => {
  event.preventDefault();
  goBack();
});
dialog.addEventListener("click", (event) => {
  if (savingSync()) return;
  const button = clickedButton(event.target);
  if (!button) return;
  const { action, day, cycle, style: chosenStyle, theme: chosenTheme, copy } = button.dataset;
  if (copy != null) return copyTokens(copy);
  if (chosenStyle) return changeStyle(chosenStyle);
  if (chosenTheme) return changeTheme(chosenTheme);
  if (action === "record-help") return toggleRecordHelp(button);
  if (action === "choose") return chooseHome();
  if (action === "detail-close" || action === "settings-cancel") return closeDetails();
  if (action === "detail-back") return goBack();
  if (action === "settings-retry") return loadSyncSettings(settingsSession);
  if (action === "settings-token") return toggleTokenVisibility(button);
  if (action === "settings-test") return submitSyncSettings(button.form, "test");
  if (action === "settings-disable") return submitSyncSettings(button.form, "disable");
  if (day || cycle) return showRecord(button);
});
dialog.addEventListener("submit", (event) => {
  if (event.target.id !== "sync-form") return;
  event.preventDefault();
  return submitSyncSettings(event.target, "save");
});

try {
  const savedTheme = localStorage.getItem("interfaceTheme");
  document.documentElement.dataset.theme = Object.hasOwn(themes, savedTheme) ? savedTheme : "system";
  const saved = localStorage.getItem("interfaceStyle");
  const migrated = saved ?? await invoke("legacy_interface_style");
  if (Object.hasOwn(styles, migrated)) {
    style = migrated;
    if (saved == null) localStorage.setItem?.("interfaceStyle", style);
  }
  await listen("usage-snapshot", ({ payload }) => { state = payload; render(); });
  await listen("usage-panel-hidden", panelHidden);
  state = await invoke("current_usage");
  render();
} catch {
  onError();
}
