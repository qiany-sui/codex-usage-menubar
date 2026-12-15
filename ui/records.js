import { escape, time, fullDate, clockTime, tokenButton, recordHelp, percentage, shortDay, shortDate,
  usageMetrics, models, clampPercent, shareOf, number, compact, progressBar } from "./format.js";
import { quotaCard, dayQuota, cycleQuota } from "./quota.js";
import { cycles, findDay, deviceReading, deviceView } from "./devices.js";

export function usageView(state) {
  const { configured, totalsAvailable, totalStatus, unavailable, devices, totalVisible, deviceSection } = deviceView(state);

  function cycleSummary(cycle) {
    const visible = cycle ? totalVisible(cycle) : totalsAvailable();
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

  function overview(snapshot, quotaPresentation, exitTimer) {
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
    const visible = totalVisible(today);
    const hasModels = visible && Boolean(today.modelUsage?.length);
    return `<div class="scroll-region"><div class="overview-scroll" data-scroll><div class="overview-items">
        ${state.message ? `<p class="notice" role="status">${escape(state.message)}
          ${state.notice === "missingHome" ? '<button type="button" data-action="choose">重新选择</button>' : ""}</p>` : ""}
        ${!configured() && state.sync?.error ? `<p class="notice" role="status">${escape(state.sync.error)}</p>` : ""}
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
          ${visible ? usageMetrics(today.localUsage, today.reading, true) : ""}
          ${hasModels ? models(today, true) : ""}
        </section>
        ${deviceSection("同步设备", "day", today.day, today)}
        ${cycleSummary(currentCycle)}
      </div></div><div class="scroll-fade" aria-hidden="true" hidden></div></div>
      ${footer}`;
  }

  function trend({ today, recentDays }, active) {
    const days = recentDays;
    if (!days.length) return '<p class="empty">暂无趋势数据</p>';
    const known = days.filter(totalVisible);
    const visible = known.length > 0;
    const complete = known.length === 7 && known.every((day) => day.reading.coverage === "complete");
    const largest = visible ? Math.max(1, ...known.map((day) => day.displayedTokens)) : 1;
    const total = visible ? known.reduce((sum, day) => sum + day.displayedTokens, 0) : 0;
    const average = complete ? Math.trunc(total / days.length) : null;
    return `<div class="page-scroll" data-scroll>
      <section class="card trend-summary">
        ${visible ? `<div class="section-heading">
          <div><h2>${configured() ? "7 天已记录合计" : "7 天本机合计"}</h2>${total > 0 || complete ? tokenButton(total, { className: "today-value" }) : "<strong>—</strong>"}</div>
          <div class="trend-average"${complete ? ` title="${number.format(average)} Token"` : ""}><small>日均 Token</small><strong>${complete ? compact(average) : "—"}</strong></div>
        </div>
        <div class="trend-chart" role="group" aria-label="最近 7 天 Token">
          ${days.map((day) => {
            const reading = totalVisible(day) ? `${number.format(day.displayedTokens)} Token` : "记录不足";
            const label = `${day.day === today.day ? "今天" : shortDay(day.day)} · ${reading}`;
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
            ${totalVisible(day) ? tokenButton(day.displayedTokens) : "<span>—</span>"}
            <span class="day-quota">${dayQuota(day)}
              ${partial ? `<span class="quota-flag">${recordHelp("incomplete")}</span>` : ""}</span>
            <i class="chevron" aria-hidden="true"></i>
          </div>`;
        }).join("")}</div>
      </section>
    </div>`;
  }

  function history(snapshot) {
    const entries = cycles(snapshot);
    const available = totalsAvailable();
    return `<div class="page-scroll" data-scroll>
      ${available ? "" : `<p class="notice" role="status">${unavailable()}</p>`}
      ${entries.length ? `
        <div class="table-label cycle-columns"><span>周期</span><span>${configured() ? "已记录 Token" : "本机 Token"}</span><span>额度已用</span></div>
        <div class="history-list">${entries.map((cycle) => {
          const current = cycle === snapshot.currentCycle;
          const visible = totalVisible(cycle);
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
      ${tokenButton(tokens, { showUnit: true })}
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
    const shown = entry ? deviceReading(entry, day) : { visible: totalVisible(day) };
    return `<section class="card detail-section detail-hero">
      ${detailTotal(day.displayedTokens, entry ? "设备记录" : totalStatus(day.status), shown)}
      ${shown.visible ? usageMetrics(day.localUsage, day.reading, true) : ""}
    </section>
    ${entry ? "" : dayConsumption(day)}
    ${shown.visible && day.modelUsage?.length ? `<section class="card detail-section"><h3>模型分布</h3>${models(day, false)}</section>` : ""}
    ${entry ? "" : deviceSection("设备分项", "day", day.day, day)}`;
  }

  function cycleDetail(cycle, entry) {
    const shown = entry ? deviceReading(entry, cycle) : { visible: totalVisible(cycle) };
    const total = shown.visible ? cycle.displayedTokens : null;
    return `<section class="card detail-section detail-hero">
      <p class="cycle-dates">${time(cycle.startsAt, fullDate)} 至 ${time(cycle.endsAt, fullDate)}
        ${cycle.boundaryIsEstimated ? recordHelp("boundary") : ""}</p>
      ${detailTotal(cycle.displayedTokens, entry ? "设备记录" : totalStatus(cycle.status), shown)}
      ${entry ? "" : cycleQuota(cycle, true)}${shown.visible ? usageMetrics(cycle.usage, cycle.reading) : ""}
    </section>
    ${entry ? "" : deviceSection("设备分项", "cycle", cycle.startsAt, cycle)}
    ${cycle.dailyUsage?.length && (entry || shown.visible) ? `<section class="card detail-section">
      <h3>周期内每日用量</h3>
      <div class="cycle-days">${cycle.dailyUsage.map((day) => {
        const reading = entry ? deviceReading(entry, day) : { visible: totalVisible(day) };
        const wholeDay = entry && findDay(entry.snapshot, day.day) ?
          `<button type="button" class="text-button" data-day="${escape(day.day)}" data-device="${escape(entry.device.id)}">全天明细</button>` : "";
        return `<div class="cycle-day">
          <div><strong>${escape(day.day)}</strong>
            <small>${entry ? `${time(day.startsAt)} – ${time(day.endsAt)}` :
              consumption(day.quotaConsumedPercent, day.recordedQuotaConsumedPercent)}</small>${wholeDay}
          </div>
          <div class="cycle-day-reading">${reading.visible ? tokenButton(day.displayedTokens) : ""}
            <small>${entry ? reading.note && deviceNote(reading.note) : reading.visible ? totalStatus(day.status) : "记录不足"}</small>
            ${reading.visible && total > 0 ? progressBar(shareOf(day.displayedTokens, total), "cycle-day-progress") : ""}
          </div>
        </div>`;
      }).join("")}</div></section>` : ""}`;
  }

  return { overview, trend, history, dayDetail, cycleDetail, configured, devices, totalVisible };
}
