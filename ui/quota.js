import { clampPercent, escape, time, percentage, progressBar, recordHelp, fullDate } from "./format.js";

const remainingQuota = (quota) => Number.isFinite(quota?.usedPercent) ? clampPercent(100 - quota.usedPercent) : null;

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

export function quotaArc(remaining, pace) {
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

export function quotaCard(quota, { clock, remaining, pace, style, rounded }) {
  const hasQuota = remaining != null;
  const hasReset = Number.isFinite(quota?.resetsAt);
  const amount = hasQuota ? `${rounded}<small>%</small>` : "—";
  const reset = `<div class="reset"><strong>${countdown(quota?.resetsAt, clock)}</strong>
    <small>${hasReset ? time(quota.resetsAt) : "等待官方数据"}</small></div>`;
  const used = `<p class="used">${hasQuota ? `已使用 ${100 - rounded}%` : "暂无额度数据"}</p>`;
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

export function dayQuota(day) {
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

export function cycleQuota(cycle, expanded = false) {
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


export function quotaView(quota, clock) {
  const remaining = remainingQuota(quota);
  const pace = remaining == null ? null : quotaPace(quota, clock, remaining);
  const low = remaining != null && remaining <= 10 &&
    (!pace || remaining < pace.remainingTime || quota.resetsAt - clock > 2 * 3600);
  return { clock, remaining, pace, low };
}
