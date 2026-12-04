const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const content = document.querySelector("#content");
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
const status = {
  localLive: "本机统计",
  stale: "数据可能已过期", unavailable: "暂无数据",
};
const styles = { aurora: "极光卡片", orbit: "环形仪表" };
const pageLabels = { overview: "概览", trend: "最近 7 天", history: "历史周期" };
const recordNotes = {
  incomplete: ["记录不完整", "部分时段采样缺失，仅显示已记录的额度消耗。"],
  boundary: ["边界估算", "缺少精确的重置记录，周期起止时间可能有偏差。"],
  partial: ["部分记录", "只记录了部分时段，显示的用量可能少于实际值。"],
};
const iconPaths = {
  settings: '<path d="m9.6 3-.8 2.4-2 .9-2.3-.6-1.6 2.7 1.7 1.8v2.5l-1.7 1.8 1.6 2.7 2.3-.6 2 .9.8 2.4h3.2l.8-2.4 2-.9 2.3.6 1.6-2.7-1.7-1.8v-2.5l1.7-1.8-1.6-2.7-2.3.6-2-.9-.8-2.4Z"/><circle cx="11.2" cy="11.5" r="3"/>',
  refresh: '<path d="M20 10a8 8 0 1 0-.6 6M20 4v6h-6"/>',
  trend: '<path d="M4 4v16h16M8 16v-4m4 4V8m4 8v-6"/>',
  history: '<circle cx="12" cy="12" r="8.5"/><path d="M12 6.5V12h5"/>',
  aurora: '<rect x="3" y="5" width="18" height="14" rx="3"/><path d="M7 15v-3m5 3V9m5 6v-4"/>',
  orbit: '<circle cx="12" cy="12" r="8" opacity=".4"/><path d="M12 4a8 8 0 0 1 8 8"/>',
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
let detailMarkup;
let detailOpener;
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
const totalsAvailable = () => !configured() || state.combinedAvailable;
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

const time = (value, full = false) => {
  const local = new Date(value * 1000);
  return Number.isFinite(local.getTime()) ? (full ? fullDate : date).format(local) : "—";
};
const shortDay = (value) => value.slice(5).split("-").map(Number).join("/");
const shortDate = (value) => {
  const local = new Date(value * 1000);
  return Number.isFinite(local.getTime()) ? `${local.getMonth() + 1}/${local.getDate()}` : "—";
};
const clampPercent = (value) => Math.max(0, Math.min(100, value));
const remainingQuota = (quota) => Number.isFinite(quota?.usedPercent) ? clampPercent(100 - quota.usedPercent) : 0;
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

function deviceRows(kind, key, interval) {
  return devices().map((entry) => {
    const record = kind === "day" ? findDay(entry.snapshot, key) : findCycle(entry.snapshot, key);
    const tokens = record?.displayedTokens;
    const { note, visible } = deviceReading(entry, interval, tokens);
    const platform = entry.device.platform === "macos" ? "macOS" : "Windows";
    const activity = !entry.isLocal && entry.updatedAt != null ? ` · 服务端更新 ${time(entry.updatedAt)}` : "";
    return `<div class="device-row openable-row"><button type="button" class="device-description row-open"
      data-${kind}="${escape(key)}" data-device="${escape(entry.device.id)}">
      <span class="device-name" title="${escape(entry.device.name)}">${escape(entry.device.name)}</span>
      <small>${platform}${entry.isLocal ? '<span class="local-badge">本机</span>' : ""}${activity}</small></button>
      <div class="device-reading">${visible ? tokenButton(tokens) : ""}
        ${note === "部分记录" ? recordHelp("partial") : note || !visible ? `<small>${note || "记录不足"}</small>` : ""}</div>
      <i class="chevron" aria-hidden="true"></i></div>`;
  }).join("");
}

function syncStatus() {
  const { configured: enabled, syncing, lastSuccessAt, error, pendingDays } = state.sync ?? {};
  const parts = [];
  if (syncing) parts.push("正在同步…");
  if (error) parts.push(error);
  if (lastSuccessAt != null) parts.push(`${error ? "缓存数据 · " : ""}上次同步 ${time(lastSuccessAt, true)}`);
  if (pendingDays > 0) parts.push(`${pendingDays} 天待同步`);
  if (!parts.length && enabled) parts.push("等待首次同步");
  return parts.length ? `<p class="sync-status${error ? " warning" : ""}" role="status">${parts.map(escape).join("<br>")}</p>` : "";
}

function duplicateNotice(tokens) {
  return tokens > 0 ? `<p class="sync-status">重复记录已去重，设备分项相加比合计多 ${number.format(tokens)} Token。</p>` : "";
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

function usageMetrics(usage) {
  const values = [["输入", usage.inputTokens], ["其中缓存", usage.cachedInputTokens], ["输出", usage.outputTokens]];
  const hitRate = usage.inputTokens > 0 ? percentage(100 * (usage.cachedInputTokens / usage.inputTokens)) : "";
  return `<div class="metrics">${values.map(([label, value], index) => `
    <div class="metric"><div class="metric-label">${label}${index === 1 && hitRate ? `<span class="hit-rate" title="缓存命中率">${escape(hitRate)}</span>` : ""}</div>
      ${tokenButton(value, { className: index === 1 ? "copy-cache" : "" })}</div>`).join("")}</div>`;
}

function models(usage, collapsible) {
  if (!usage?.length) return "";
  const list = `<div class="model-list">${usage.map((entry) => `
    <details name="${collapsible ? "overview" : "detail"}-model" data-disclosure="model:${escape(entry.model ?? "")}">
      <summary><span>${escape(entry.model ?? "未知模型")}</span>
        <strong>${compact(entry.usage.inputTokens + entry.usage.outputTokens)}</strong><i class="chevron" aria-hidden="true"></i></summary>
      ${usageMetrics(entry.usage)}
    </details>`).join("")}</div>`;
  return collapsible ? `<details class="models" data-disclosure="models"><summary>按模型<i class="chevron" aria-hidden="true"></i></summary>${list}</details>` : list;
}

function dashboardHeader(snapshot) {
  const quota = snapshot?.quota;
  const stale = quota && Math.abs(Date.now() / 1000 - quota.fetchedAt) > 600;
  const warning = stale ? "额度为上次记录" : snapshot?.quotaRefreshFailed ? "暂时无法获取额度"
    : snapshot?.status === "stale" ? "部分用量未能更新" : "";
  const refreshing = state.refreshing || refreshRequest;
  const busy = refreshing || state.sync?.syncing;
  const subtitle = refreshFeedback?.text || (refreshing ? "正在刷新…" : warning || (configured() ? "设备用量" : "本机用量"));
  return `<header class="dashboard-header">
    <span class="terminal" aria-hidden="true">&gt;_</span>
    <div><h1>Codex Usage</h1>
      <p class="subtitle${(refreshFeedback ? refreshFeedback.warning : warning && !refreshing) ? " warning" : ""}" role="status">${subtitle}</p></div>
    <div class="top-actions">
      <button type="button" class="icon-button" data-action="settings" aria-label="设置" title="设置">${icon("settings")}</button>
      <button type="button" class="icon-button${busy ? " refreshing" : ""}" data-action="refresh" aria-label="刷新用量" title="刷新用量" ${busy ? "disabled" : ""}>${icon("refresh")}</button>
    </div>
  </header>`;
}

function quotaCard(quota) {
  const remaining = remainingQuota(quota);
  const clock = Date.now() / 1000;
  const hasQuota = Number.isFinite(quota?.usedPercent);
  const hasReset = Number.isFinite(quota?.resetsAt);
  const pace = hasQuota && quotaPace(quota, clock, remaining);
  const amount = hasQuota ? `${Math.round(remaining)}<small>%</small>` : "—";
  const reset = `<div class="reset"><strong>${countdown(quota?.resetsAt, clock)}</strong>
    <small>${hasReset ? time(quota.resetsAt) : "等待官方数据"}</small></div>`;
  const used = `<p class="used">${hasQuota ? `已使用 ${Math.round(100 - remaining)}%` : "暂无额度数据"}</p>`;
  const pacingNote = pace ? `<p class="pacing-note"><b>时间剩余 ${Math.round(pace.remainingTime)}%</b>${pace.hint ?
    `<span class="pace-divider" aria-hidden="true"> · </span><span class="pace-hint">${pace.hint}</span>` : ""}</p>` : "";
  const marker = pace ? `<i class="time-marker" data-pace="${pace.remainingTime.toFixed(1)}" aria-hidden="true"></i>` : "";
  if (style === "orbit") {
    return `<section class="quota-orbit">
      <div class="ring" data-progress="${remaining}"><div><p class="amount">${amount}</p><small>剩余额度</small></div>${marker}</div>
      <div><h2>周额度剩余</h2>${reset}${used}${pacingNote}</div>
    </section>`;
  }
  const segments = Array.from({ length: 25 }, (_, index) =>
    `<span><i data-progress="${clampPercent(remaining * 25 - index * 100)}"></i></span>`).join("");
  return `<section class="card quota-card">
    <div class="quota-heading">
      <div><h2>周额度剩余</h2><p class="amount">${amount}</p></div>
      ${reset}
    </div>
    <div class="segments" aria-hidden="true">${segments}${marker}</div>
    <div class="quota-caption">${pacingNote}${used}</div>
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
  const title = configured() ? "当前周期已记录 Token" : "本机当前周期 Token";
  const source = visible ? cycle ? totalStatus(cycle.status) : "暂无数据" : unavailable();
  return `<section class="cycle-summary">
    <div class="cycle-summary-content${cycle ? " has-jump openable-row" : ""}">
      ${cycle ? `<button type="button" class="cycle-open row-open" data-cycle="${escape(cycle.startsAt)}">
        <span>${title}</span><small>${source}</small></button>` : `<div><h2>${title}</h2><small>${source}</small></div>`}
      <div class="cycle-reading">${cycle && visible ? tokenButton(cycle.displayedTokens) : "<strong>—</strong>"}
        <small>额度已用 ${escape(percentage(cycle?.quotaUsedPercent))}</small></div>
      ${cycle ? '<span class="jump-chevron" aria-hidden="true">›</span>' : ""}
    </div>
  </section>`;
}

function overview(snapshot) {
  const footer = `<footer class="footer">
    <span>${snapshot?.quota ? "额度更新于 " + time(snapshot.quota.fetchedAt) : "等待官方额度"}</span>
    ${exitTimer ? `<div class="confirm-exit"><button type="button" data-action="exit-cancel">取消</button>
      <button type="button" class="affirm-exit" data-action="exit">确认退出？</button></div>`
      : '<button type="button" data-action="exit" aria-label="退出 Codex Usage">退出</button>'}
  </footer>`;
  if (!snapshot) {
    const loading = state.refreshing ? "正在读取本机用量…" : state.message || "暂时没有可显示的用量数据";
    return `${dashboardHeader(null)}<p class="empty" role="status">${escape(loading)}</p>${footer}`;
  }
  const { today, currentCycle, quota } = snapshot;
  const visible = totalsAvailable();
  const hasModels = visible && Boolean(today.modelUsage?.length);
  const separateCycle = hasModels || configured() || style === "orbit";
  return `${dashboardHeader(snapshot)}
    <div class="scroll-region"><div class="overview-scroll" data-scroll><div class="overview-items">
      ${state.message ? `<p class="notice" role="status">${escape(state.message)}
        ${state.message.startsWith("未找到 Codex Home") ? '<button type="button" data-action="choose">重新选择</button>' : ""}</p>` : ""}
      ${quotaCard(quota)}
      <section class="card today">
        <div class="today-heading">
          <div><h2>${configured() ? "今日已记录合计" : "本机今日 Token"}</h2>
            ${visible ? tokenButton(today.displayedTokens, { className: "today-value" })
              : `<p class="total-unavailable" role="status">${unavailable()}</p>`}</div>
          <button class="today-quota has-jump" type="button" data-day="${escape(today.day)}">
            <span>当日额度消耗</span>${dayQuota(today)}<span class="jump-chevron" aria-hidden="true">›</span>
          </button>
        </div>
        ${visible ? usageMetrics(today.localUsage) : ""}
        ${hasModels ? models(today.modelUsage, true) : ""}
        ${configured() && devices().length ? `<section class="device-list" aria-label="今日设备用量">${deviceRows("day", today.day, dayInterval(today.day))}</section>` : ""}
        ${syncStatus()}${visible ? duplicateNotice(state.duplicateTokens) : ""}
        ${!separateCycle ? cycleSummary(currentCycle) : ""}
      </section>
      ${separateCycle ? `<div class="card current-cycle">${cycleSummary(currentCycle)}</div>` : ""}
    </div></div><div class="scroll-fade" aria-hidden="true" hidden></div></div>
    <nav class="navigation" aria-label="用量页面">
      <button type="button" data-view="trend">${icon("trend")}最近 7 天<i class="chevron" aria-hidden="true"></i></button>
      <button type="button" data-view="history">${icon("history")}历史周期<i class="chevron" aria-hidden="true"></i></button>
    </nav>
    ${footer}`;
}

function subpageHeader(title, summary) {
  return `<header class="subpage-header">
    <button type="button" class="icon-button back" data-view="overview" aria-label="返回概览" title="返回概览"><i class="chevron" aria-hidden="true"></i></button>
    <h1>${title}</h1><span${refreshFeedback?.warning ? ' class="warning"' : ""} role="status">${refreshFeedback?.text ?? (refreshRequest ? "正在刷新…" : summary)}</span>
  </header>`;
}

function trend({ today, recentDays }) {
  const days = recentDays;
  const visible = totalsAvailable();
  const largest = visible ? Math.max(1, ...days.map((day) => day.displayedTokens)) : 1;
  const total = visible ? days.reduce((sum, day) => sum + day.displayedTokens, 0) : 0;
  const active = selection?.highlightedDay;
  return `${subpageHeader("最近 7 天", days.length ? `${shortDay(days[0].day)} – ${shortDay(days.at(-1).day)}` : "")}
    ${days.length ? `
      <section class="trend-summary">${visible ? `<span>${configured() ? "已记录合计" : "本机合计"} ${tokenButton(total)}</span><span>日均 <b>${compact(Math.trunc(total / days.length))}</b></span>` : `<span class="warning">${unavailable()}</span>`}</section>
      <div class="table-label day-columns"><span>日期</span><span>${configured() ? "已记录 Token" : "本机 Token"}</span><span>额度消耗 <button type="button" data-action="explanation" aria-label="额度消耗说明" title="额度消耗说明">ⓘ</button></span></div>
      <div class="rows" data-scroll>${[...days].reverse().map((day) => {
        const segments = day.quotaSegments ?? [];
        const partial = segments.some((part) => part.consumedPercent == null && part.recordedConsumedPercent != null)
          || (day.quotaConsumedPercent == null && day.recordedQuotaConsumedPercent != null);
        return `<div class="day-columns row${day.day === active ? " active" : ""} openable-row">
          <button type="button" class="row-open day-open" data-day="${escape(day.day)}" aria-label="查看 ${escape(day.day)} 的详情">
            ${escape(shortDay(day.day))}${day.day === today.day ? '<span class="day-tag">今天</span>' : ""}</button>
          ${visible ? `<span>${tokenButton(day.displayedTokens)}
            <span class="row-bar"><i data-progress="${100 * day.displayedTokens / largest}"></i></span></span>` : "<span>—</span>"}
          <span>${segments.length ? `分 ${segments.length} 段` : escape(percentage(day.quotaConsumedPercent ?? day.recordedQuotaConsumedPercent))}
            ${partial ? `<span class="quota-flag">${recordHelp("incomplete")}</span>` : ""}</span>
          <i class="chevron" aria-hidden="true"></i>
        </div>`;
      }).join("")}</div>
      <p class="hint">ⓘ 点按日期查看当日详情</p>` : '<p class="empty">暂无趋势数据</p>'}`;
}

function history(snapshot) {
  const entries = cycles(snapshot);
  const visible = totalsAvailable();
  const summary = snapshot.currentCycle ? `当前 + 最近 ${entries.length - 1} 个` : `最近 ${entries.length} 个`;
  return `${subpageHeader("历史周期", entries.length ? summary : "")}
    ${visible ? "" : `<p class="hint warning">${unavailable()}</p>`}
    ${entries.length ? `
      <div class="table-label cycle-columns"><span>周期</span><span>${configured() ? "已记录 Token" : "本机 Token"}</span><span>额度已用</span></div>
      <div class="rows" data-scroll>${entries.map((cycle) => {
        const current = cycle === snapshot.currentCycle;
        return `<div class="cycle-columns row${current ? " active" : ""} openable-row">
          <div class="cycle-description"><button type="button" class="row-open" data-cycle="${escape(cycle.startsAt)}">
            ${shortDate(cycle.startsAt)} – ${shortDate(cycle.endsAt)} ${current ? '<em>当前</em>' : ""}</button>
            <div class="cycle-notes">${visible ? `<small>${totalStatus(cycle.status)}</small>` : ""}${cycle.boundaryIsEstimated ? recordHelp("boundary") : ""}</div></div>
          ${visible ? tokenButton(cycle.displayedTokens) : "<span>—</span>"}
          <span>${escape(percentage(cycle.quotaUsedPercent ?? cycle.lastRecordedQuota?.usedPercent))}
            ${cycle.lastRecordedQuota && cycle.quotaUsedPercent == null ? `<span class="quota-flag">${recordHelp("incomplete")}</span>` : ""}</span>
          <i class="chevron" aria-hidden="true"></i>
        </div>`;
      }).join("")}</div>
      <p class="hint">点按周期查看详情 · — 表示额度记录不足</p>` : '<p class="empty">暂无周期历史</p>'}`;
}

function consumption(complete, recorded) {
  if (complete != null) return `额度消耗 ${escape(percentage(complete))}`;
  if (recorded != null) return `已记录消耗 ${escape(percentage(recorded))} ${recordHelp("incomplete")}`;
  return "额度记录不足";
}

function deviceNote(note) {
  return note === "部分记录" ? recordHelp("partial") : note || "记录不足";
}

function detailDevices(kind, key, interval) {
  return configured() && devices().length ? `<section class="detail-section detail-devices">
    <h3>设备分项</h3>${deviceRows(kind, key, interval)}${syncStatus()}
  </section>` : "";
}

function dayDetail(day, entry) {
  const interval = dayInterval(day.day);
  const shown = entry ? deviceReading(entry, interval, day.displayedTokens) : { visible: totalsAvailable() };
  const usage = shown.visible ? `<h3>${tokenButton(day.displayedTokens, { formatted: true })}${entry ? "" : ` · ${totalStatus(day.status)}`}</h3>
    ${shown.note ? `<p>${deviceNote(shown.note)}</p>` : ""}${usageMetrics(day.localUsage)}${models(day.modelUsage, false)}`
    : `<h3 class="warning">${entry ? deviceNote(shown.note) : unavailable()}</h3>`;
  return `<section class="detail-section">${usage}
    ${!entry && shown.visible ? duplicateNotice(duplicatesFor("day", day)) : ""}
  </section>
  ${entry ? "" : `${detailDevices("day", day.day, interval)}<section class="detail-section">
    <h3>当日额度消耗</h3>
    ${day.quotaSegments?.length ? day.quotaSegments.map((part) => `
      <div class="detail-row"><strong>${consumption(part.consumedPercent, part.recordedConsumedPercent)}</strong>
        <small>${time(part.startsAt)} 至 ${time(part.endsAt)}${part.startsWithReset ? " · 周期重置" : ""}</small></div>`).join("")
      : `<p>${consumption(day.quotaConsumedPercent, day.recordedQuotaConsumedPercent)}</p>`}
  </section>`}`;
}

function cycleDetail(cycle, entry) {
  const interval = cycleInterval(cycle);
  const shown = entry ? deviceReading(entry, interval, cycle.displayedTokens) : { visible: totalsAvailable() };
  const used = cycle.quotaUsedPercent != null ? `额度已用 ${escape(percentage(cycle.quotaUsedPercent))}` :
    cycle.lastRecordedQuota ? `最后记录 ${escape(percentage(cycle.lastRecordedQuota.usedPercent))} ${recordHelp("incomplete")}` : "额度记录不足";
  const title = shown.visible ? `${tokenButton(cycle.displayedTokens, { formatted: true })}${entry ? "" : ` · ${totalStatus(cycle.status)}`}`
    : entry ? deviceNote(shown.note) : unavailable();
  return `<section class="detail-section">
    <h3${shown.visible ? "" : ' class="warning"'}>${title}</h3>
    <p>${time(cycle.startsAt, true)} 至 ${time(cycle.endsAt, true)}${cycle.boundaryIsEstimated ? ` ${recordHelp("boundary")}` : ""}</p>
    ${entry && shown.visible && shown.note ? `<p>${deviceNote(shown.note)}</p>` : ""}
    ${entry ? "" : `<p>${used}</p>`}${shown.visible ? usageMetrics(cycle.usage) : ""}
    ${!entry && shown.visible ? duplicateNotice(duplicatesFor("cycle", cycle)) : ""}
  </section>
  ${entry ? "" : detailDevices("cycle", cycle.startsAt, interval)}
  ${cycle.dailyUsage?.length && (entry || shown.visible) ? `<section class="detail-section">
    <h3>周期内每日用量</h3>
    ${cycle.dailyUsage.map((day) => {
      const reading = entry ? deviceReading(entry, cycleInterval(day), day.displayedTokens) : { visible: true };
      const wholeDay = entry && findDay(entry.snapshot, day.day) ?
        `<button type="button" class="text-button" data-day="${escape(day.day)}" data-device="${escape(entry.device.id)}">全天明细</button>` : "";
      return `<div class="detail-row split">
        <span>${escape(day.day)}${entry ? `<small>${time(day.startsAt)} – ${time(day.endsAt)}</small>${wholeDay}` : `<small>${consumption(day.quotaConsumedPercent, day.recordedQuotaConsumedPercent)}</small>`}</span>
        <span>${reading.visible ? tokenButton(day.displayedTokens) : ""}<small>${entry ? reading.note && deviceNote(reading.note) : totalStatus(day.status)}</small></span>
      </div>`;
    }).join("")}</section>` : ""}`;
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
    if (position) restoreDisclosures(detailBody, position.disclosed);
    dialog.scrollTop = position?.scroll ?? 0;
  }
  if (!dialog.open) dialog.showModal();
}

function settingsMarkup() {
  const path = escape(state.codexHome ?? "未找到 Codex Home");
  return `<section class="prefs-section">
    <h3>本机目录</h3>
    <div class="path-control"><code id="settings-home-path" title="${path}">${path}</code>
      <button type="button" class="secondary-action" data-action="choose">更改目录…</button></div>
    <p id="settings-path-feedback" class="setting-feedback" role="status"></p>
  </section><section class="prefs-section">
    <h3>外观</h3>
    <div class="looks-switch" role="group" aria-label="界面样式">${Object.entries(styles).map(([key, label]) =>
      `<button type="button" data-style="${key}" aria-pressed="${key === style}">${icon(key)}${label}</button>`).join("")}</div>
  </section><section class="prefs-section">
    <h3>设备同步</h3>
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
        <button type="button" data-action="settings-test">测试连接</button>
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
  dialog.classList?.add("settings-dialog");
  dialogHeader("设置");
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
    if (settingsSession === session && dialog.open && fields) fields.innerHTML = settingsFields(settings);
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
    if (fields) fields.innerHTML = `<p class="setting-feedback" role="alert">${escape(settingsError(error))}</p>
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
  if (detailClose) detailClose.disabled = !testing;
  feedback.classList?.toggle("success", false);
  feedback.textContent = testing ? "正在测试连接…" : enabled ? "正在保存设置…" : "正在停用同步…";
  try {
    const result = await invoke(testing ? "test_sync_connection" : "save_sync_settings", {
      input: testing ? fields : { enabled, ...fields },
    });
    if (settingsSession !== session) return;
    if (testing) {
      feedback.classList?.toggle("success", true);
      feedback.textContent = result;
    } else closeDetails();
  } catch (error) {
    if (settingsSession === session) feedback.textContent = settingsError(error);
  } finally {
    session.operation = null;
    if (settingsSession === session) {
      fieldset.disabled = false;
      if (detailClose) detailClose.disabled = false;
    }
  }
}

function render() {
  const snapshot = state.snapshot;
  const needsModelSpace = Boolean(snapshot?.today.modelUsage?.length);
  const needsDeviceSpace = configured();
  if (needsModelSpace !== hasModelRows || needsDeviceSpace !== hasDeviceRows) {
    hasModelRows = needsModelSpace;
    hasDeviceRows = needsDeviceSpace;
    invoke("resize_usage_panel", { hasModelRows, hasDeviceRows }).catch(onError);
  }
  document.documentElement.dataset.style = style;
  document.documentElement.classList.toggle("low", Number.isFinite(snapshot?.quota?.usedPercent) && remainingQuota(snapshot.quota) <= 10);
  const markup = !snapshot || view === "overview" ? overview(snapshot) : { trend, history }[view](snapshot);
  if (markup !== panelMarkup || content.className !== view) {
    const disclosed = disclosureState(content);
    const scroll = content.querySelector("[data-scroll]")?.scrollTop ?? 0;
    panelMarkup = markup;
    content.className = view;
    content.innerHTML = markup;
    restoreDisclosures(content, disclosed);
    for (const item of content.querySelectorAll("[data-progress]")) item.style?.setProperty?.("--progress", item.dataset.progress + "%");
    for (const marker of content.querySelectorAll("[data-pace]")) {
      marker.style?.setProperty?.("--pace", marker.dataset.pace + "%");
      marker.style?.setProperty?.("--pace-angle", `${Number(marker.dataset.pace) * 3.6}deg`);
    }
    const scrollArea = content.querySelector("[data-scroll]");
    if (scrollArea) scrollArea.scrollTop = scroll;
    resizeObserver?.disconnect();
    const items = content.querySelector(".overview-items");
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

function onError() {
  state = { ...state, message: "无法读取用量。", refreshing: false };
  render();
}

function updateScrollFade() {
  const area = content.querySelector(".overview-scroll");
  const fade = content.querySelector(".scroll-fade");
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
  const scroller = content.querySelector("[data-scroll]");
  if (scroller) scroller.scrollTop = 0;
  render();
}

function closeDetails(restoreFocus = true) {
  const session = settingsSession;
  settingsSession = undefined;
  releaseAutoHide(session);
  const opener = detailOpener;
  detailOpener = undefined;
  if (selection?.kind === "settings") {
    const token = detailBody.querySelector('input[name="token"]');
    if (token) token.value = "";
    detailBody.innerHTML = "";
    dialog.classList?.remove("settings-dialog");
    if (detailClose) detailClose.disabled = false;
  }
  selection = null;
  detailMarkup = undefined;
  clearCopyFeedback();
  dismissRecordHelp();
  if (dialog.open) dialog.close();
  render();
  if (restoreFocus && opener) {
    const keys = ["action", "day", "cycle", "device"];
    const replacement = opener.isConnected ? opener : [...content.querySelectorAll("button")]
      .find((button) => keys.every((key) => button.dataset[key] === opener.dataset[key]));
    replacement?.focus?.({ preventScroll: true });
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
    const parent = { selection, position: detailPosition(), label };
    selection = { kind, key: day ?? cycle, deviceId: device, parent, highlightedDay: selection.highlightedDay };
    showDetail();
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
    } else closeDetails();
  } else if (view !== "overview") navigate("overview");
  else if (hideRoot) {
    clearExit();
    render();
    return invoke("hide_usage").catch(onError);
  }
}

function onKeydown(event) {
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
  else if (primary && key === ",") action = openSettings;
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

content.addEventListener("scroll", updateScrollFade, true);
content.addEventListener("toggle", updateScrollFade, true);
window.addEventListener?.("resize", updateScrollFade);

content.addEventListener("click", (event) => {
  const button = event.target.closest("button");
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
  if (event.target === dialog) return closeDetails();
  const button = event.target.closest("button");
  if (!button) return;
  const { action, day, cycle, style: chosenStyle, copy } = button.dataset;
  if (copy != null) return copyTokens(copy);
  if (chosenStyle) return changeStyle(chosenStyle);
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
