import { escape, icon, time, number, compact, shareOf, percentage, tokenButton, recordHelp, progressBar } from "./format.js";

const status = {
  localLive: "本机统计",
  stale: "数据可能已过期", unavailable: "暂无数据",
};
export const cycles = (snapshot) => [snapshot.currentCycle, ...snapshot.cycleHistory].filter(Boolean);
export const findDay = (snapshot, key) => [snapshot.today, ...snapshot.recentDays].find((entry) => entry.day === key);
export const findCycle = (snapshot, key) => cycles(snapshot).find((entry) => entry.startsAt === Number(key));

export function deviceReading(entry, record) {
  const reading = record?.reading;
  const note = reading?.coverage === "complete" ? "" : reading?.coverage === "partial" ? "部分记录"
    : entry.isLocal ? "未扫描" : "未收到";
  return { note, visible: Boolean(reading?.visible) };
}

export function deviceView(state) {
  const configured = () => Boolean(state.sync?.configured);
  const totalsAvailable = () => !configured() || Boolean(state.combinedAvailable);

  const totalVisible = (record) => totalsAvailable() && record.reading.visible;
  const totalStatus = (value) => configured() ? "已记录用量" : status[value] ?? "已记录用量";
  const unavailable = () => state.sync?.awaitingFirstManifest ? "仅本机，待首次同步"
    : totalsAvailable() ? "等待完整记录" : "合计暂不可用";

  const devices = () => state.devices ?? [];

  function deviceTiles(kind, key, total) {
    return devices().map((entry) => {
      const record = kind === "day" ? findDay(entry.snapshot, key) : findCycle(entry.snapshot, key);
      const tokens = record?.displayedTokens;
      const { note, visible } = deviceReading(entry, record);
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
        ${share == null ? "" : progressBar(share, "device-progress")}
      </div>`;
    }).join("");
  }

  function syncStatus() {
    const { configured: enabled, syncing, lastSuccessAt, lastManifestAt, uploadBlocked, error, pendingDays } = state.sync ?? {};
    if (!enabled) return "";
    const last = lastSuccessAt != null ? `上次同步 ${time(lastSuccessAt)}` : "";
    const pending = pendingDays > 0 ? `${pendingDays} 天待同步` : "";
    const primary = error ? "同步异常" : uploadBlocked ? "本机上传受阻" : syncing ? "正在同步…" : pending || last || "等待首次同步";
    const summary = !uploadBlocked && last && primary !== last ? `${primary} · ${last}` : primary;
    const description = [summary, error, pending !== primary && pending,
      uploadBlocked && "本机日志不完整，仅上传已确认的日期",
      uploadBlocked && lastManifestAt != null && `上次清单 ${time(lastManifestAt)}`].filter(Boolean).join(" · ");
    return `<span class="sync-status${error || uploadBlocked ? " warning" : ""}" role="status" title="${escape(description)}">
      ${icon("cloud")}<span>${escape(summary)}</span>
    </span>`;
  }

  function duplicateNotice(tokens) {
    if (!(tokens > 0)) return "";
    const message = (count) => `重复记录已去重，设备分项相加比合计多 ${count} Token。`;
    return `<p class="duplicate-note" title="${message(number.format(tokens))}">${message(compact(tokens))}</p>`;
  }

  function deviceSection(title, kind, key, record) {
    const total = totalVisible(record) ? record.displayedTokens : null;
    const duplicateTokens = total == null ? 0 : record.reading.duplicateTokens;
    if (!configured() || !devices().length) return "";
    return `<section class="device-section">
      <div class="section-heading"><h3>${title}</h3>${syncStatus()}</div>
      <div class="device-grid">${deviceTiles(kind, key, duplicateTokens > 0 ? null : total)}</div>
      ${duplicateNotice(duplicateTokens)}
    </section>`;
  }

  return { configured, totalsAvailable, totalStatus, unavailable, devices, totalVisible, deviceSection };
}
