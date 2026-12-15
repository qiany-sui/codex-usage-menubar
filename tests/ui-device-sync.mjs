import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

import { compact } from "../ui/format.js";
import { mountPanel } from "../ui/panel.js";
const index = await readFile(new URL("../ui/index.html", import.meta.url), "utf8");
const stylesheet = await readFile(new URL("../ui/style.css", import.meta.url), "utf8");

function eventTarget(properties = {}) {
  const listeners = new Map();
  return {
    addEventListener(type, handler) { listeners.set(type, handler); },
    dispatch(type, event = {}) { return listeners.get(type)?.(event); },
    contains() { return false; },
    querySelector() {},
    querySelectorAll() { return []; },
    ...properties,
  };
}

function click(target, dataset, properties = {}) {
  const button = { ...properties, dataset };
  return target.dispatch("click", { target: { closest: () => button } });
}

function control(dataset) {
  const attributes = new Map();
  return { dataset, disabled: false, classList: { toggle() {} },
    getAttribute: (name) => attributes.get(name),
    setAttribute: (name, value) => attributes.set(name, value),
    removeAttribute: (name) => attributes.delete(name),
  };
}

async function mount({ preferences = {}, commands = {}, clipboard, fallbackCopy } = {}) {
  const calls = [];
  const events = new Map();
  const timers = new Map();
  const viewButtons = ["overview", "trend", "history"].map((view) => control({ view }));
  const refreshButton = control({ action: "refresh" });
  const panel = eventTarget({
    contains() { return false; },
    querySelector: (selector) => selector === '[data-action="refresh"]' ? refreshButton : undefined,
    querySelectorAll: (selector) => selector === "[data-view]" ? viewButtons : [],
  });
  const panelPage = eventTarget();
  const panelStatus = { ...control({}), text: { textContent: "" }, querySelector() { return this.text; } };
  let detailMarkup = "";
  const syncFields = { innerHTML: "" };
  const syncState = { dataset: {} };
  const styleButtons = ["aurora", "orbit"].map((style) => control({ style }));
  const themeButtons = ["system", "light", "dark"].map((theme) => control({ theme }));
  const detailBody = eventTarget({
    writes: 0,
    querySelector: (selector) => ({ "#sync-fields": syncFields, "#settings-sync-state": syncState })[selector],
    querySelectorAll: (selector) => ({ "[data-style]": styleButtons, "[data-theme]": themeButtons })[selector] ?? [],
  });
  Object.defineProperty(detailBody, "innerHTML", {
    get: () => detailMarkup,
    set: (value) => { detailMarkup = value; detailBody.writes++; },
  });
  const detailHeading = { textContent: "" };
  const detailBackLabel = { textContent: "" };
  const detailBack = { hidden: true, querySelector: (selector) => selector === "span" ? detailBackLabel : undefined };
  const modal = eventTarget({
    open: false, scrollTop: 0, showModal() { this.open = true; },
    close() { this.open = false; this.dispatch("close"); },
  });
  const rootClasses = new Set();
  const document = eventTarget({
    querySelector(selector) {
      return { "#content": panel, "#details": modal, "#detail-title": detailHeading,
        "#detail-content": detailBody, "#detail-back": detailBack, "#detail-close": control({}),
        "#panel-page": panelPage, "#panel-status": panelStatus }[selector];
    },
    documentElement: { dataset: {}, classList: {
      toggle(name, enabled) { if (enabled) rootClasses.add(name); else rootClasses.delete(name); },
      contains: (name) => rootClasses.has(name),
    } },
  });
  if (fallbackCopy) {
    let selected;
    document.body = { append() {} };
    document.createElement = () => ({ select() { selected = this.value; }, remove() {} });
    document.execCommand = (command) => fallbackCopy(command, selected);
  }
  const window = {
    navigator: { clipboard },
    __TAURI__: {
      core: { invoke: async (name, payload) => { calls.push([name, payload]); return commands[name]?.(payload, events); } },
      event: { listen: async (name, handler) => { events.set(name, handler); } },
    },
  };
  commands.current_usage ??= () => ({ snapshot: null, refreshing: false });
  const localStorage = { getItem: (key) => preferences[key] ?? null, setItem: (key, value) => { preferences[key] = value; } };
  const schedule = (handler, delay) => {
    const id = Symbol();
    timers.set(id, { handler, delay });
    return id;
  };
  await mountPanel(eventTarget({ ...window, document, localStorage, setTimeout: schedule, clearTimeout: (id) => timers.delete(id) }));
  const ui = {
    show(fixture, page) {
      if (modal.open) modal.close();
      events.get("usage-snapshot")({ payload: fixture });
      click(panel, { view: page });
      return panelPage.innerHTML;
    },
    detail(fixture, target) {
      if (modal.open) modal.close();
      events.get("usage-snapshot")({ payload: fixture });
      click(panel, { [target.kind]: target.key, device: target.deviceId });
      return detailBody.innerHTML;
    },
  };
  return { ...ui, panel, panelPage, panelStatus, refreshButton, viewButtons, modal, document, calls,
    events, timers, detailBody, detailHeading, detailBackLabel, syncFields, styleButtons, themeButtons, syncState };
}

const ui = await mount({ preferences: { interfaceStyle: "aurora" } });

const dayKey = "2026-11-25";
const start = new Date(2026, 10, 25).getTime();
const end = new Date(2026, 10, 25, 12).getTime();
const usage = (inputTokens) => ({ inputTokens, cachedInputTokens: 0, outputTokens: 0 });
function snapshot(tokens, cycleTokens = tokens, coverage = "complete", duplicateTokens = 0) {
  const reading = { visible: tokens > 0 || coverage === "complete", coverage, duplicateTokens };
  const today = {
    reading, day: dayKey, displayedTokens: tokens, localUsage: usage(tokens), status: "localLive",
    modelUsage: [{ model: '<img src=x onerror="alert(1)">', usage: usage(tokens) }],
  };
  const currentCycle = {
    reading, startsAt: start / 1000, endsAt: end / 1000, usage: usage(cycleTokens), displayedTokens: cycleTokens,
    status: "localLive", dailyUsage: [{ reading, day: dayKey, startsAt: start / 1000, endsAt: end / 1000, displayedTokens: cycleTokens, status: "localLive" }],
  };
  return { today, quota: null, recentDays: [today], currentCycle, cycleHistory: [], status: "localLive" };
}
function device(id, name, used, isLocal, coverage, cycleTokens = used) {
  return { device: { id, name, platform: isLocal ? "macos" : "windows" }, isLocal,
    updatedAt: isLocal ? null : end / 1000, snapshot: snapshot(used, cycleTokens, coverage) };
}
const local = device("mac", "Nc 的 Mac", 100, true, "complete", 83);
const remote = device("win", '<b onclick="alert(1)">Windows</b>', 50, false, "complete", 37);
const twoDevices = {
  snapshot: snapshot(150, 120), devices: [local, remote], refreshing: false,
  observedAt: end / 1000, sync: { configured: true }, combinedAvailable: true,
};

test("preferences cannot prevent subscribing and reading usage", async () => {
  for (const preferences of [{}, new Proxy({}, { get() { throw Error("storage denied"); } })]) {
    const page = await mount({ preferences, commands: {
      legacy_interface_style() { throw Error("missing preferences"); },
      current_usage: () => twoDevices,
    } });
    assert.ok(page.events.has("usage-snapshot"));
    assert.match(page.panelPage.innerHTML, /data-copy="150"/);
  }
});

test("an older query or pushed snapshot cannot overwrite a newer revision", async () => {
  const page = await mount({ commands: { current_usage(_, events) {
    events.get("usage-snapshot")({ payload: { ...twoDevices, revision: 8 } });
    return { ...twoDevices, revision: 7, snapshot: snapshot(111) };
  } } });
  page.events.get("usage-snapshot")({ payload: { ...twoDevices, revision: 6, snapshot: snapshot(112) } });
  assert.match(page.panelPage.innerHTML, /class="token-copy today-value"[^>]*data-copy="150"/);
});

test("all unknown coverage never becomes a confirmed zero total", () => {
  const empty = { ...twoDevices, snapshot: snapshot(0, 0, "missing"), devices: [
    device("mac", "Mac", 0, true, "missing"), device("win", "Win", 0, false, "missing"),
  ] };
  for (const page of ["overview", "trend", "history"]) {
    assert.doesNotMatch(ui.show(empty, page), /data-copy="0"/);
  }
  assert.match(ui.show({ ...empty, snapshot: snapshot(0), devices: [device("mac", "Mac", 0, true, "complete")] }, "overview"),
    /class="token-copy today-value"[^>]*data-copy="0"/);
});

test("quota rounding gives complementary used and remaining percentages", () => {
  const quota = { usedPercent: 37.5, startsAt: start / 1000, resetsAt: end / 1000 + 10, fetchedAt: end / 1000 };
  const html = ui.show({ ...twoDevices, remainingPercent: 63, snapshot: { ...twoDevices.snapshot, quota } }, "overview");
  const remaining = Number(html.match(/class="amount">(\d+)/)[1]);
  const used = Number(html.match(/已使用 (\d+)%/)[1]);
  assert.equal(remaining + used, 100);
});

test("unreadable synchronization settings remain visible in local mode", () => {
  const html = ui.show({ ...twoDevices, sync: { configured: false, error: "无法读取设备同步设置" } }, "overview");
  assert.match(html, /无法读取设备同步设置/);
});

test("single-column grids can shrink around long model names", () => {
  const shrinkableGrids = [...stylesheet.matchAll(/([^{}]+)\{[^{}]*grid-template-columns:\s*minmax\(0, 1fr\);/g)]
    .flatMap((match) => match[1].split(",").map((selector) => selector.trim()));
  for (const selector of [".overview-items", ".page-scroll", ".model-list", ".history-list", "#detail-content"]) {
    assert.ok(shrinkableGrids.includes(selector), selector);
  }
});

test("the persistent segmented navigation updates its current page in all three directions", async () => {
  assert.deepEqual([...index.matchAll(/data-view="([^"]+)"/g)].map((match) => match[1]), ["overview", "trend", "history"]);
  assert.match(index, /<nav class="segments-nav"[\s\S]*概览[\s\S]*最近 7 天[\s\S]*历史周期/);
  const page = await mount();
  page.events.get("usage-snapshot")({ payload: twoDevices });
  for (const view of ["trend", "history", "overview"]) {
    await click(page.panel, { view });
    assert.equal(page.panel.className, view);
    assert.deepEqual(page.viewButtons.filter((button) => button.getAttribute("aria-current") === "page")
      .map((button) => button.dataset.view), [view]);
    assert.doesNotMatch(page.panelPage.innerHTML, /data-view=/);
  }
});

test("combined and device totals share the overview and all untrusted text is escaped", () => {
  const html = ui.show({ ...twoDevices, sync: { configured: true, error: "<script>alert(1)</script>" } }, "overview");
  assert.match(html, /今日已记录合计/);
  assert.match(html, /\b150\b/);
  assert.match(html, /Nc 的 Mac[\s\S]*\b100\b/);
  assert.match(html, /&lt;b onclick=&quot;alert\(1\)&quot;&gt;Windows&lt;\/b&gt;[\s\S]*\b50\b/);
  assert.match(html, /&lt;img src=x onerror=&quot;alert\(1\)&quot;&gt;/);
  assert.match(html, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/);
  assert.doesNotMatch(html, /<(?:img|script|b onclick)\b/);
  assert.match(html, /class="card today"[\s\S]*?<\/section>\s*<section class="device-section"/);
  assert.match(html, /class="sync-status warning"[^>]*title="同步异常 · &lt;script&gt;/);
  assert.equal((html.match(/class="device-tile openable-row"/g) ?? []).length, 2);
  assert.match(html, /title="本机" role="img" aria-label="本机"/);
  assert.match(html, /class="device-reading"[\s\S]*?title="占已记录合计">66\.7%/);
  assert.match(stylesheet, /\.device-grid\s*\{[^}]*grid-template-columns: repeat\(2, minmax\(0, 1fr\)\)[^}]*gap: 7px/);
  assert.match(stylesheet, /\.device-tile:only-child\s*\{\s*grid-column: 1 \/ -1/);
});

test("missing or partial coverage does not display zero while fully covered zero is visible", () => {
  const missing = device("missing", "未同步机器", 0, false, "missing");
  const partial = device("partial", "同步中机器", 0, false, "partial");
  const idle = device("idle", "空闲机器", 0, false, "complete");
  const html = ui.show({ ...twoDevices, devices: [missing, partial, idle] }, "overview");
  const row = (id) => html.match(new RegExp(`data-device="${id}"[^>]*>[\\s\\S]*?<div class="device-reading">([\\s\\S]*?)</div>`))?.[1] ?? "";
  assert.match(row("missing"), /未收到/);
  assert.match(row("partial"), /部分记录/);
  assert.doesNotMatch(row("missing") + row("partial"), />\s*0\s*</);
  assert.match(row("idle"), />\s*0\s*</);
  assert.equal((html.match(/class="device-tile openable-row"/g) ?? []).length, 3);
});

test("clicking a device tile progress area opens the device detail without intercepting copies", async () => {
  let copied;
  const page = await mount({ clipboard: { async writeText(value) { copied = value; } } });
  page.events.get("usage-snapshot")({ payload: twoDevices });
  const button = { dataset: { day: dayKey, device: "mac" } };
  const tile = { querySelector: (selector) => selector === ".row-open" ? button : undefined };
  await page.panel.dispatch("click", { target: { closest: (selector) => selector === ".openable-row" ? tile : null } });
  assert.match(page.detailHeading.textContent, /Nc 的 Mac/);
  await click(page.modal, { copy: "100" });
  assert.equal(copied, "100");
  assert.equal(page.modal.open, true);
});

test("conflict hides aggregate values while date and cycle device details remain available", () => {
  const conflict = { ...twoDevices, snapshot: snapshot(7981, 6782), combinedAvailable: false };
  for (const page of ["overview", "trend", "history"]) {
    const html = ui.show(conflict, page);
    assert.match(html, /合计暂不可用/);
    assert.doesNotMatch(html, /7981|6782|7,981|6,782|onerror/);
  }
  const day = ui.detail(conflict, { kind: "day", key: dayKey });
  assert.match(day, /合计暂不可用[\s\S]*Nc 的 Mac/);
  assert.doesNotMatch(day, /占已记录合计/);
  const selectedDay = ui.detail(conflict, { kind: "day", key: dayKey, deviceId: "mac" });
  assert.match(selectedDay, /100 Token[\s\S]*&lt;img/);
  const cycle = ui.detail(conflict, { kind: "cycle", key: String(start / 1000) });
  assert.match(cycle, /合计暂不可用[\s\S]*Nc 的 Mac[\s\S]*\b83\b/);
  const selectedCycle = ui.detail(conflict, { kind: "cycle", key: String(start / 1000), deviceId: "win" });
  assert.match(selectedCycle, /37 Token[\s\S]*周期内每日用量/);
  assert.doesNotMatch(selectedCycle, /50 Token|额度已用/);
});

test("duplicate records are identified and disabled mode labels local stats", () => {
  assert.match(ui.show({ ...twoDevices, snapshot:snapshot(150,120,"complete",36) }, "overview"), /重复记录已去重[\s\S]*36 Token/);
  const html = ui.show({ ...twoDevices, snapshot: local.snapshot, devices: [], sync: { configured: false }, combinedAvailable: false }, "overview");
  assert.match(html, /本机今日 Token/);
  assert.doesNotMatch(html, /今日已记录合计|合计暂不可用|Windows/);
});

test("first manifest failure keeps local detail and explains unavailable totals on all pages", () => {
  const first = { ...twoDevices, devices: [local], combinedAvailable: false, sync: { configured: true, awaitingFirstManifest: true, error: "sync authentication failed" } };
  for (const page of ["overview", "trend", "history"]) {
    assert.match(ui.show(first, page), /待首次同步/);
  }
  assert.match(ui.detail(first, { kind: "day", key: dayKey, deviceId: "mac" }), /100 Token/);
});

test("dates outside the display calendar use a placeholder and allow navigation", () => {
  const odd = snapshot(150);
  odd.currentCycle.endsAt = 1e15;
  const fixture = { ...twoDevices, snapshot: odd, devices: [local, { ...remote, updatedAt: 1e15 }] };
  assert.match(ui.show(fixture, "overview"), /服务端更新 —/);
  assert.doesNotMatch(ui.show(fixture, "history"), /NaN/);
  assert.match(ui.detail(fixture, { kind: "cycle", key: String(start / 1000) }), /至 —/);
});

test("both quota styles mark remaining time and skip malformed windows", async () => {
  const now = Math.floor(Date.now() / 1000);
  for (const interfaceStyle of ["aurora", "orbit"]) {
    const s = snapshot(150);
    s.quota = { startsAt: now - 86400, resetsAt: now + 3 * 86400, fetchedAt: now, usedPercent: 24 };
    const page = await mount({ preferences: { interfaceStyle } });
    const fixture = { ...twoDevices, snapshot: s, remainingPercent: 76 };
    assert.match(page.show(fixture, "overview"), /data-pace="75\.0"[\s\S]*时间剩余 75%[\s\S]*剩余日均可用 25%/);
    s.quota.resetsAt = now + 600;
    assert.match(page.show(fixture, "overview"), /重置前可用 76%/);
    s.quota.resetsAt = now - 600;
    const expired = page.show(fixture, "overview");
    assert.match(expired, /data-pace="0\.0"[\s\S]*时间剩余 0%/);
    assert.match(expired, /class="pace-badge warning">等待新额度<\/span>/);
    assert.doesNotMatch(expired, /节奏宽裕|重置前可用/);
    s.quota.resetsAt = now + 3600;
    s.quota.startsAt = now + 600;
    assert.match(page.show(fixture, "overview"), /data-pace="100\.0"[\s\S]*时间剩余 100%/);
    s.quota.resetsAt = now + 600;
    assert.doesNotMatch(page.show(fixture, "overview"), /data-pace=|NaN/);
  }
});

test("weekly pace badges and SVG arc use the same remaining-time reference", async () => {
  const now = Date.now() / 1000;
  const s = snapshot(150);
  s.quota = { startsAt: now - 86400, resetsAt: now + 86400, fetchedAt: now, usedPercent: 28 };
  const page = await mount({ preferences: { interfaceStyle: "orbit" } });
  const fixture = { ...twoDevices, snapshot: s, remainingPercent:72 };
  const markup = page.show(fixture, "overview");
  assert.match(markup, /节奏宽裕 \+22%/);
  assert.match(markup, /<svg class="quota-arc" viewBox="0 0 108 100"/);
  assert.match(markup, /A41 41 0 1 1 [^"]+" pathLength="100" stroke-linecap="round" stroke-dasharray="72 100"/);
  const marker = markup.match(/class="pace-dot" r="3\.5" cx="([^"]+)"\s+cy="([^"]+)" data-pace="50\.0"/);
  assert.ok(marker);
  assert.ok(Math.abs(Number(marker[1]) - 54) < 0.05 && Math.abs(Number(marker[2]) - 11) < 0.05);
  s.quota.usedPercent = 34.6;
  fixture.remainingPercent = 65;
  assert.match(page.show(fixture, "overview"), /节奏宽裕 \+15%/);
  s.quota.usedPercent = 50;
  fixture.remainingPercent = 50;
  assert.match(page.show(fixture, "overview"), /节奏均衡/);
  s.quota.usedPercent = 61.8;
  fixture.remainingPercent = 38;
  assert.match(page.show(fixture, "overview"), /消耗偏快 -12%/);
  s.quota.usedPercent = 94;
  fixture.remainingPercent = 6;
  assert.match(page.show(fixture, "overview"), /class="pace-badge warning">消耗偏快 -44%/);
  const original = await mount();
  assert.match(original.show(fixture, "overview"), /class="quota-track"[\s\S]*?class="quota-fill" data-progress="6"/);
});

test("a low quota stays green when pace is comfortable close to reset", async () => {
  const now = Math.floor(Date.now() / 1000);
  const s = snapshot(150);
  const resetsAt = now + 3600;
  s.quota = { startsAt: resetsAt - 7 * 86400, resetsAt, fetchedAt: now, usedPercent: 94 };
  for (const interfaceStyle of ["aurora", "orbit"]) {
    const page = await mount({ preferences: { interfaceStyle } });
    const fixture = { ...twoDevices, snapshot: s, remainingPercent:6 };
    const badge = () => page.show(fixture, "overview").match(/<span class="pace-badge[^"]*">[^<]+<\/span>/)?.[0];
    const low = () => page.document.documentElement.classList.contains("low");
    s.quota.usedPercent = 94;
    fixture.remainingPercent = 6;
    assert.equal(badge(), '<span class="pace-badge ahead">节奏宽裕 +5%</span>');
    assert.equal(low(), false);
    s.quota.usedPercent = 95;
    fixture.remainingPercent = 5;
    assert.equal(badge(), '<span class="pace-badge">节奏均衡</span>');
    assert.equal(low(), false);
  }
});

test("low quota is flagged for tight pace, long waits, and missing pace", async () => {
  const page = await mount();
  const now = Math.floor(Date.now() / 1000);
  const snapshotWithQuota = snapshot(150);
  const fixture = { ...twoDevices, snapshot: snapshotWithQuota };
  const cases = [
    [97, 3600, 86400, true],
    [95, 7200, 7 * 86400, false],
    [95, 3 * 3600, 7 * 86400, true],
    [90, 3600, null, true],
    [89, 3 * 3600, 86400, false],
    [95, -60, 7 * 86400, false],
  ];
  for (const [usedPercent, secondsLeft, duration, expected] of cases) {
    const resetsAt = now + secondsLeft;
    fixture.remainingPercent = 100 - usedPercent;
    snapshotWithQuota.quota = { usedPercent, resetsAt, fetchedAt: now };
    if (duration != null) snapshotWithQuota.quota.startsAt = resetsAt - duration;
    page.show(fixture, "overview");
    assert.equal(page.document.documentElement.classList.contains("low"), expected,
      `used ${usedPercent}%, ${secondsLeft}s until reset`);
  }
});

test("Token counts use grouping, tenths of 万 and hundredths of 亿 with carry", () => {
  for (const [value, expected] of [
    [0, "0"], [8_532, "8,532"], [9_999, "9,999"], [10_000, "1.0万"],
    [176_000, "17.6万"], [98_476_803, "9847.7万"], [99_999_499, "9999.9万"],
    [99_999_500, "1.00亿"], [100_000_000, "1.00亿"], [100_500_000, "1.01亿"],
    [123_456_789, "1.23亿"], [999_500_000, "10.00亿"],
  ]) assert.equal(compact(value), expected, String(value));
});

test("detail totals match the compact lists and keep the exact tooltip, accessible name and copy value", async () => {
  const copied = [];
  const page = await mount({ clipboard: { async writeText(value) { copied.push(value); } } });
  const tokens = 98_476_803;
  const fixture = { ...twoDevices, snapshot: snapshot(tokens), devices: [device("mac", "Mac", tokens, true, "complete")] };
  for (const view of ["overview", "trend", "history"]) {
    assert.match(page.show(fixture, view), /<strong>9847\.7万<\/strong>/);
  }
  for (const target of [{ kind: "day", key: dayKey }, { kind: "cycle", key: String(start / 1000) }]) {
    for (const deviceId of [undefined, "mac"]) {
      const detail = page.detail(fixture, { ...target, deviceId });
      const button = detail.match(/class="detail-total">\s*<button[^>]*>[\s\S]*?<\/button>/)?.[0] ?? "";
      assert.match(button, /<strong>9847\.7万 <small>Token<\/small><\/strong>/);
      assert.match(button, /title="复制 98,476,803 Token"/);
      assert.match(button, /aria-label="复制 98,476,803 Token"/);
      await click(page.modal, { copy: button.match(/data-copy="(\d+)"/)?.[1] });
    }
  }
  assert.deepEqual(copied, Array(4).fill("98476803"));
});

test("model totals, daily averages and duplicate counts keep exact hover values", () => {
  const data = snapshot(123_456_789, 123_456_789, "complete", 176_123);
  data.recentDays = Array.from({ length: 7 }, (_, i) => ({ ...data.today, day: "2026-11-" + (19 + i) }));
  const fixture = { ...twoDevices, snapshot: data };
  const overview = ui.show(fixture, "overview");
  assert.match(overview, /class="model-share"[^<]*<\/small><strong title="123,456,789 Token">1\.23亿<\/strong>/);
  assert.match(overview, /title="[^"]*176,123 Token。">[^<]*17\.6万 Token。/);
  const trend = ui.show(fixture, "trend");
  assert.match(trend, /class="trend-average" title="123,456,789 Token"><small>日均 Token<\/small><strong>1\.23亿<\/strong>/);
});

test("positive input shows cache hit rate and clicking a Token value copies the raw count", async () => {
  let copied;
  const page = await mount({ clipboard: { async writeText(value) { copied = value; } } });
  const s = snapshot(1284000);
  s.today.localUsage = { inputTokens: 1120000, cachedInputTokens: 874000, outputTokens: 164000 };
  const html = page.show({ ...twoDevices, snapshot: s }, "overview");
  assert.match(html, /其中缓存[\s\S]*78%[\s\S]*data-copy="874000"/);
  const composition = html.match(/<div class="token-composition"[^>]+>([\s\S]*?)<\/div>/)[1];
  const widths = [...composition.matchAll(/data-progress="([^"]+)"/g)].map((match) => Number(match[1]));
  assert.deepEqual(widths, [874000, 246000, 164000].map((tokens) => 100 * tokens / 1284000));
  assert.match(html, /aria-label="复制 874,000 Token"/);
  await click(page.panel, { copy: "874000" });
  assert.equal(copied, "874000");
  s.today.localUsage = usage(0);
  s.today.modelUsage = [];
  assert.doesNotMatch(page.show({ ...twoDevices, snapshot: s }, "overview"), /class="hit-rate"/);
});

test("trend columns follow seven dates and render reset segments and partial readings", async () => {
  const s = snapshot(150);
  s.today.quotaSegments = [
    { startsAt: start / 1000, endsAt: start / 1000 + 3600, startsWithReset: false, consumedPercent: 12 },
    { startsAt: start / 1000 + 3600, endsAt: end / 1000, startsWithReset: true, recordedConsumedPercent: 7 },
  ];
  const previous = Array.from({ length: 6 }, (_, i) => ({ ...s.today, day: `2026-11-${19 + i}`, displayedTokens: 25 * (i + 1), quotaSegments: null }));
  s.recentDays = [...previous, s.today];
  const page = await mount();
  const fixture = { ...twoDevices, snapshot: s };
  const markup = page.show(fixture, "trend");
  assert.equal((markup.match(/class="trend-column(?: is-today)?"/g) ?? []).length, 7);
  assert.match(markup, /class="trend-column is-today"[\s\S]*?data-progress="100"/);
  assert.deepEqual([...markup.matchAll(/data-day="([^"]+)"/g)].map((match) => match[1]), s.recentDays.map((day) => day.day).reverse());
  assert.match(markup, /12%[\s\S]*重置前[\s\S]*7%[\s\S]*重置后[\s\S]*data-note="incomplete"/);
  await click(page.panel, { day: dayKey });
  const detail = page.detailBody.innerHTML;
  assert.match(detail, /class="quota-timeline"[\s\S]*重置前[\s\S]*12%[\s\S]*重置后[\s\S]*7%[\s\S]*data-note="incomplete"/);
  assert.match(detail, /模型分布[\s\S]*class="progress-track model-progress"[\s\S]*设备分项[\s\S]*class="device-grid"/);
  for (const html of [index, markup, detail]) {
    const tags = html.match(/<[a-z](?:[^'">]|"[^"]*"|'[^']*')*>/gi) ?? [];
    const attributes = tags.flatMap((tag) => [...tag.matchAll(/\s+([\w:-]+)(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+))?/g)]
      .map((match) => match[1]));
    assert.ok(attributes.every((name) => !/^(style$|on)/i.test(name)));
  }
});

test("historical cycle usage shows a warning bar and retains the last reading and estimated boundary", () => {
  const s = snapshot(150);
  const cycle = s.currentCycle;
  cycle.lastRecordedQuota = { usedPercent: 92.5, fetchedAt: end / 1000 };
  cycle.boundaryIsEstimated = true;
  const fixture = { ...twoDevices, snapshot: s };
  assert.match(ui.show(fixture, "history"), /当前[\s\S]*data-note="boundary"[\s\S]*class="cycle-quota warning"[\s\S]*data-progress="92\.5"[\s\S]*92\.5%[\s\S]*data-note="incomplete"/);
  assert.match(ui.detail(fixture, { kind: "cycle", key: String(start / 1000) }), /边界估算[\s\S]*最后记录[\s\S]*92\.5%[\s\S]*周期内每日用量[\s\S]*cycle-day-progress/);
});

test("an older failed clipboard write cannot overwrite a newer copy through fallback", async () => {
  let rejectFirst;
  const firstWrite = new Promise((_, reject) => { rejectFirst = reject; });
  let copied;
  const page = await mount({
    clipboard: { writeText(value) {
      if (value === "100") return firstWrite;
      copied = value;
    } },
    fallbackCopy(command, value) {
      assert.equal(command, "copy");
      copied = value;
      return true;
    },
  });
  const firstCopy = click(page.panel, { copy: "100" });
  await click(page.panel, { copy: "200" });
  rejectFirst(new Error("clipboard write declined"));
  await firstCopy;
  assert.equal(copied, "200");
});

test("moving between pages or opening details keeps the panel size and clears the day highlight on close", async () => {
  const page = await mount();
  page.events.get("usage-snapshot")({ payload: twoDevices });
  await click(page.panel, { view: "trend" });
  assert.match(page.panelPage.innerHTML, /class="day-tag">今天/);
  assert.doesNotMatch(page.panelPage.innerHTML, /\brow active\b/);
  await click(page.panel, { day: dayKey });
  assert.match(page.panelPage.innerHTML, /\brow active\b/);
  const writes = page.detailBody.writes;
  page.events.get("usage-snapshot")({ payload: { ...twoDevices } });
  assert.equal(page.detailBody.writes, writes, "identical data must preserve the existing detail DOM");
  page.modal.close();
  assert.doesNotMatch(page.panelPage.innerHTML, /\brow active\b/);
  await click(page.panel, { view: "overview" });
  assert.deepEqual(page.calls.filter(([name]) => name === "resize_usage_panel"), [
    ["resize_usage_panel", { hasModelRows: true, hasDeviceRows: true }],
  ]);
});

test("refresh feedback only reports success for an acknowledged manual refresh", async () => {
  let reply = false;
  const page = await mount({ commands: { refresh_usage: () => reply } });
  page.events.get("usage-snapshot")({ payload: twoDevices });
  await click(page.panel, { action: "refresh" });
  assert.doesNotMatch(page.panelStatus.text.textContent, /刚刚已更新/);
  assert.match(page.panelStatus.text.textContent, /暂未更新/);
  reply = true;
  await click(page.panel, { action: "refresh" });
  assert.match(page.panelStatus.text.textContent, /刚刚已更新/);
  const timeout = [...page.timers.values()].find(({ delay }) => delay === 1800);
  assert.ok(timeout);
  timeout.handler();
  page.events.get("usage-snapshot")({ payload: { ...twoDevices, refreshing: false } });
  assert.doesNotMatch(page.panelStatus.text.textContent, /刚刚已更新/);
});

test("renaming the open device updates the heading without replacing the unchanged detail body", async () => {
  const page = await mount();
  page.events.get("usage-snapshot")({ payload: twoDevices });
  await click(page.panel, { cycle: String(start / 1000), device: "mac" });
  assert.equal(page.detailHeading.textContent, "Nc 的 Mac · 周期详情");
  const writes = page.detailBody.writes;
  const renamed = { ...local, device: { ...local.device, name: "新的设备名称" } };
  page.events.get("usage-snapshot")({ payload: { ...twoDevices, devices: [renamed, remote] } });
  assert.equal(page.detailHeading.textContent, "新的设备名称 · 周期详情");
  assert.equal(page.detailBody.writes, writes);
});

test("settings wait for native focus protection and release it when the panel is hidden", async () => {
  let allowPause;
  const pause = new Promise((resolve) => { allowPause = resolve; });
  const page = await mount({ commands: {
    set_panel_auto_hide_paused: ({ paused }) => paused ? pause : undefined,
    sync_settings: () => ({ deviceName: "My Mac", serverUrl: "https://example.test", enabled: true, tokenConfigured: true }),
  } });
  page.events.get("usage-snapshot")({ payload: { ...twoDevices, codexHome: '/Users/Nc/<draft>"&' } });
  await click(page.panel, { action: "settings" });
  assert.equal(page.modal.open, false);
  assert.equal(page.calls.some(([name]) => name === "sync_settings"), false);
  allowPause();
  await new Promise(setImmediate);
  assert.equal(page.modal.open, true);
  assert.match(page.detailBody.innerHTML, /title="\/Users\/Nc\/&lt;draft&gt;&quot;&amp;"/);
  assert.match(page.syncFields.innerHTML, /name="token" type="password"/);
  assert.doesNotMatch(page.syncFields.innerHTML, /name="token"[^>]*value=/);
  assert.match(page.syncFields.innerHTML, /测试连接/);
  page.events.get("usage-panel-hidden")();
  await new Promise(setImmediate);
  assert.equal(page.modal.open, false);
  assert.deepEqual(page.calls.filter(([name]) => name === "set_panel_auto_hide_paused"), [
    ["set_panel_auto_hide_paused", { paused: true }],
    ["set_panel_auto_hide_paused", { paused: false }],
  ]);
});

test("settings previews preserve the draft and store the existing orbit preference key", async () => {
  const preferences = { interfaceStyle: "aurora" };
  const page = await mount({ preferences, commands: {
    sync_settings: () => ({ deviceName: 'Mac <i>', serverUrl: "https://example.test", enabled: true, tokenConfigured: true }),
  } });
  page.events.get("usage-snapshot")({ payload: twoDevices });
  await click(page.panel, { action: "settings" });
  await new Promise(setImmediate);
  assert.equal(page.detailBackLabel.textContent, "概览");
  assert.equal((page.detailBody.innerHTML.match(/class="card prefs-section"/g) ?? []).length, 3);
  assert.match(page.detailBody.innerHTML, /data-style="aurora" aria-pressed="true"[\s\S]*preview-capsule[\s\S]*原生卡片/);
  assert.match(page.detailBody.innerHTML, /data-style="orbit" aria-pressed="false"[\s\S]*quota-arc[\s\S]*圆弧仪表/);
  assert.equal(page.syncState.dataset.enabled, "true");
  assert.equal(page.syncState.textContent, "已启用");
  assert.match(page.syncFields.innerHTML, /value="Mac &lt;i&gt;"/);
  assert.match(page.syncFields.innerHTML, /测试连接[\s\S]*取消[\s\S]*停用同步[\s\S]*type="submit"[^>]*>保存/);
  const writes = page.detailBody.writes;
  await click(page.modal, { style: "orbit" });
  assert.equal(preferences.interfaceStyle, "orbit");
  assert.equal(page.document.documentElement.dataset.style, "orbit");
  assert.equal(page.detailBody.writes, writes);
  assert.deepEqual(page.styleButtons.map((button) => button.getAttribute("aria-pressed")), ["false", "true"]);
  assert.equal(page.modal.open, true);
});

test("theme switches immediately and preserves the open settings form", async () => {
  const preferences = { interfaceStyle: "orbit" };
  const page = await mount({ preferences, commands: {
    sync_settings: () => ({ deviceName: "My Mac", serverUrl: "", enabled: false, tokenConfigured: false }),
  } });
  await click(page.panel, { action: "settings" });
  await new Promise(setImmediate);
  assert.equal(page.document.documentElement.dataset.theme, "system");
  const appearance = page.detailBody.innerHTML.split("</section>", 1)[0];
  assert.match(appearance, /id="theme-label">主题/);
  assert.deepEqual([...appearance.matchAll(/data-theme="([^"]+)" aria-pressed="([^"]+)">([^<]+)/g)].map((match) => match.slice(1)),
    [["system", "true", "跟随系统"], ["light", "false", "浅色"], ["dark", "false", "深色"]]);
  const writes = page.detailBody.writes;
  const form = page.syncFields.innerHTML;
  const calls = page.calls.length;
  for (const theme of ["dark", "light", "system"]) {
    await click(page.modal, { theme });
    assert.equal(page.document.documentElement.dataset.theme, theme);
    assert.equal(preferences.interfaceTheme, theme);
    assert.deepEqual(page.themeButtons.filter((button) => button.getAttribute("aria-pressed") === "true")
      .map((button) => button.dataset.theme), [theme]);
  }
  assert.equal(page.document.documentElement.dataset.style, "orbit");
  assert.equal(page.detailBody.writes, writes);
  assert.equal(page.syncFields.innerHTML, form);
  assert.equal(page.calls.length, calls);
  assert.equal(page.modal.open, true);
});

test("startup restores the saved theme and falls back to system for unknown values", async () => {
  for (const [saved, expected] of [["light", "light"], ["dark", "dark"], ["system", "system"], ["auto", "system"]]) {
    const page = await mount({ preferences: { interfaceTheme: saved } });
    assert.equal(page.document.documentElement.dataset.theme, expected, saved);
    page.show(twoDevices, "history");
    assert.equal(page.document.documentElement.dataset.theme, expected, saved);
  }
});

test("settings report the enabled status alongside the form", async () => {
  const page = await mount({ commands: {
    sync_settings: () => ({ deviceName: "My Mac", serverUrl: "https://example.test", enabled: true, tokenConfigured: true }),
  } });
  await click(page.panel, { action: "settings" });
  await new Promise(setImmediate);
  assert.equal(page.syncState.textContent, "已启用");
  assert.match(page.syncFields.innerHTML, /<form id="sync-form"[\s\S]*value="My Mac"/);
  assert.doesNotMatch(page.syncFields.innerHTML, /重试/);
  assert.equal(page.modal.open, true);
});

test("connection errors stay in settings and keep the current draft", async () => {
  const page = await mount({ commands: {
    sync_settings: () => ({ deviceName: "My Mac", serverUrl: "https://example.test", enabled: true, tokenConfigured: true }),
    test_sync_connection: () => { throw "认证失败，请检查令牌。"; },
  } });
  await click(page.panel, { action: "settings" });
  await new Promise(setImmediate);
  const fieldset = { disabled: false };
  const feedback = { textContent: "", classList: { add() {}, remove() {}, toggle() {} } };
  const form = {
    reportValidity: () => true,
    elements: { deviceName: { value: "Nc 的 Mac" }, serverUrl: { value: "https://sync.example.test" }, token: { value: "dummy-token" } },
    querySelector: (selector) => ({ fieldset, ".setting-feedback": feedback }[selector]),
  };
  await click(page.modal, { action: "settings-test" }, { form });
  page.events.get("usage-snapshot")({ payload: { ...twoDevices, codexHome: "/Users/Nc/.codex" } });
  assert.deepEqual(page.calls.find(([name]) => name === "test_sync_connection"), [
    "test_sync_connection", { input: { deviceName: "Nc 的 Mac", serverUrl: "https://sync.example.test", token: "dummy-token" } },
  ]);
  assert.equal(feedback.textContent, "认证失败，请检查令牌。");
  assert.equal(form.elements.token.value, "dummy-token");
  assert.equal(fieldset.disabled, false);
  assert.equal(page.modal.open, true);
});

test("a settings read error keeps focus protection until closing the retry dialog", async () => {
  const page = await mount({ commands: { sync_settings: () => { throw "读取设备同步设置失败。"; } } });
  await click(page.panel, { action: "settings" });
  await new Promise(setImmediate);
  assert.match(page.syncFields.innerHTML, /读取设备同步设置失败[\s\S]*重试/);
  assert.equal(page.modal.open, true);
  assert.deepEqual(page.calls.filter(([name]) => name === "set_panel_auto_hide_paused"), [
    ["set_panel_auto_hide_paused", { paused: true }],
  ]);
  await click(page.modal, { action: "settings-cancel" });
  assert.deepEqual(page.calls.filter(([name]) => name === "set_panel_auto_hide_paused").at(-1), [
    "set_panel_auto_hide_paused", { paused: false },
  ]);
});

test("back shortcuts navigate drill-down levels and work without interrupting editable controls", async () => {
  const page = await mount({ commands: { refresh_usage: () => true } });
  const key = (key, modifiers = {}) => page.document.dispatch("keydown", { key, preventDefault() {}, ...modifiers });
  page.events.get("usage-snapshot")({ payload: twoDevices });
  await key("r", { ctrlKey: true, target: { isContentEditable: true } });
  assert.equal(page.calls.some(([name]) => name === "refresh_usage"), false);
  await key("r", { ctrlKey: true });
  assert.equal(page.calls.some(([name]) => name === "refresh_usage"), true);
  await click(page.panel, { view: "history" });
  await click(page.panel, { cycle: String(start / 1000) });
  assert.equal(page.detailBackLabel.textContent, "历史周期");
  await click(page.modal, { cycle: String(start / 1000), device: "mac" });
  assert.match(page.detailHeading.textContent, /Nc 的 Mac/);
  assert.equal(page.detailBackLabel.textContent, "周期详情");
  await key("[", { metaKey: true });
  assert.equal(page.detailHeading.textContent, "当前周期详情");
  assert.equal(page.detailBackLabel.textContent, "历史周期");
  await key("Escape");
  assert.equal(page.modal.open, false);
  assert.equal(page.panel.className, "history");
  await key("ArrowLeft", { altKey: true });
  assert.equal(page.panel.className, "overview");
  await key("[", { metaKey: true });
  await key("ArrowLeft", { altKey: true });
  assert.equal(page.calls.filter(([name]) => name === "hide_usage").length, 0);
  await key("Escape");
  assert.equal(page.calls.filter(([name]) => name === "hide_usage").length, 1);
});

test("pointer dismissal clears the native focus return but Escape restores the opener", async () => {
  const page = await mount({ commands: {
    sync_settings: () => ({ deviceName: "My Mac", serverUrl: "", enabled: false, tokenConfigured: false }),
  } });
  let restored = 0;
  const gear = {
    dataset: { action: "settings" },
    isConnected: true,
    focus() { restored++; page.document.activeElement = gear; },
    blur() { page.document.activeElement = null; },
  };
  page.panel.contains = (element) => element === gear;
  const close = page.modal.close;
  page.modal.close = () => {
    page.document.activeElement = gear;
    close.call(page.modal);
  };
  const key = (key, modifiers = {}) => page.document.dispatch("keydown", { key, preventDefault() {}, ...modifiers });
  await key(",", { metaKey: true, target: { closest: (selector) => selector === "button" ? gear : null } });
  await new Promise(setImmediate);
  assert.equal(page.modal.open, true);
  page.document.dispatch("pointerdown");
  await click(page.modal, { action: "detail-close" });
  assert.equal(page.modal.open, false);
  assert.equal(restored, 0);
  assert.equal(page.document.activeElement, null);

  await click(page.panel, gear.dataset, gear);
  await new Promise(setImmediate);
  await key("Escape");
  assert.equal(page.modal.open, false);
  assert.equal(restored, 1);
  assert.equal(page.document.activeElement, gear);
});

test("quit requires confirmation and disarms after three seconds or leaving the overview", async () => {
  const page = await mount();
  page.events.get("usage-snapshot")({ payload: twoDevices });
  await click(page.panel, { action: "exit" });
  assert.match(page.panelPage.innerHTML, /确认退出/);
  assert.equal(page.calls.some(([name]) => name === "exit_usage"), false);
  const timeout = [...page.timers.values()].find(({ delay }) => delay === 3000);
  assert.ok(timeout);
  timeout.handler();
  assert.doesNotMatch(page.panelPage.innerHTML, /确认退出/);
  await click(page.panel, { action: "exit" });
  await click(page.panel, { view: "trend" });
  await click(page.panel, { view: "overview" });
  assert.doesNotMatch(page.panelPage.innerHTML, /确认退出/);
  await click(page.panel, { action: "exit" });
  await click(page.panel, { action: "exit" });
  assert.equal(page.calls.filter(([name]) => name === "exit_usage").length, 1);
});

test("a background update restores keyboard focus to the same date", async () => {
  const page = await mount();
  page.show(twoDevices, "trend");
  const open = { dataset: { day: dayKey }, className: "day-open", isConnected: false };
  let focused;
  const next = { ...open, focus() { focused = this; } };
  page.document.activeElement = open;
  page.panelPage.contains = (item) => item === open;
  page.panelPage.querySelectorAll = (selector) => selector.includes("button") ? [
    { ...next, dataset: { day: "2026-11-24" } }, next,
  ] : [];
  page.events.get("usage-snapshot")({ payload: { ...twoDevices, snapshot: snapshot(180) } });
  assert.equal(focused, next);
});

test("duplicate devices do not show misleading shares and unknown days have no average", async () => {
  const page = await mount();
  const overlap = { ...twoDevices, snapshot: snapshot(110,110,"complete",40) };
  assert.doesNotMatch(page.show(overlap, "overview"), /占已记录合计|device-progress/);
  assert.doesNotMatch(page.detail(overlap, { kind: "day", key: dayKey }), /占已记录合计|device-progress/);
  const history = snapshot(110);
  history.recentDays.unshift({ ...snapshot(0,0,"missing").today, day: "2026-11-24" });
  const trend = page.show({ ...twoDevices, snapshot: history }, "trend");
  assert.match(trend, /日均 Token<\/small><strong>—<\/strong>/);
  assert.doesNotMatch(trend, /data-copy="0"/);
});

test("a blocked local upload stays visible after a successful manifest check", async () => {
  const page = await mount();
  const body = page.show({ ...twoDevices, sync: { ...twoDevices.sync,
    lastManifestAt: end / 1000, uploadBlocked: true, pendingDays: 0 } }, "overview");
  assert.match(body, /本机上传受阻/);
  assert.match(body, /上次清单/);
  assert.doesNotMatch(body, /上次同步/);
});

test("seven visible partial days never show an unqualified daily average", async () => {
  const page = await mount();
  const data = snapshot(100, 100, "partial");
  data.recentDays = Array.from({ length: 7 }, (_, i) => ({ ...data.today, day: "2026-11-" + (19+i) }));
  assert.match(page.show({ ...twoDevices, snapshot: data }, "trend"), /日均 Token<\/small><strong>—<\/strong>/);
  data.recentDays = data.recentDays.map((day) => ({...day,reading:{...day.reading,coverage:"complete"}}));
  assert.match(page.show({ ...twoDevices, snapshot: data }, "trend"), /日均 Token<\/small><strong>100<\/strong>/);
});
