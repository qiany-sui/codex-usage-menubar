import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const script = await readFile(new URL("../ui/app.js", import.meta.url), "utf8");
const evaluate = Object.getPrototypeOf(async function () {}).constructor;

function eventTarget(properties = {}) {
  const listeners = new Map();
  return {
    addEventListener(type, handler) { listeners.set(type, handler); },
    dispatch(type, event = {}) { return listeners.get(type)?.(event); },
    querySelector() {},
    querySelectorAll() { return []; },
    ...properties,
  };
}

function click(target, dataset, properties = {}) {
  const button = { ...properties, dataset };
  return target.dispatch("click", { target: { closest: () => button } });
}

async function mount({ preferences = {}, commands = {}, clipboard, fallbackCopy } = {}) {
  const calls = [];
  const events = new Map();
  const timers = new Map();
  const panel = eventTarget();
  let detailMarkup = "";
  const syncFields = { innerHTML: "" };
  const detailBody = eventTarget({ writes: 0, querySelector: (selector) => selector === "#sync-fields" ? syncFields : undefined });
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
  const document = eventTarget({
    querySelector(selector) {
      return { "#content": panel, "#details": modal, "#detail-title": detailHeading,
        "#detail-content": detailBody, "#detail-back": detailBack }[selector];
    },
    documentElement: { dataset: {}, classList: { toggle() {} } },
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
      core: { invoke: async (name, payload) => { calls.push([name, payload]); return commands[name]?.(payload); } },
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
  const ui = await evaluate("window", "document", "localStorage", "setTimeout", "clearTimeout", `${script}
    return {
      show(fixture, page) {
        state = fixture;
        render();
        return ({ overview, trend, history })[page](state.snapshot);
      },
      detail(fixture, target) {
        state = fixture;
        selection = target;
        showDetail();
        return document.querySelector('#detail-content').innerHTML;
      },
    };`)(window, document, localStorage, schedule, (id) => timers.delete(id));
  return { ...ui, panel, modal, document, calls, events, timers, detailBody, detailHeading, detailBackLabel, syncFields };
}

const ui = await mount({ preferences: { interfaceStyle: "aurora" } });

const dayKey = "2026-11-25";
const start = new Date(2026, 10, 25).getTime();
const end = new Date(2026, 10, 25, 12).getTime();
const usage = (inputTokens) => ({ inputTokens, cachedInputTokens: 0, outputTokens: 0 });
function snapshot(tokens, cycleTokens = tokens) {
  const today = {
    day: dayKey, displayedTokens: tokens, localUsage: usage(tokens), status: "localLive",
    modelUsage: [{ model: '<img src=x onerror="alert(1)">', usage: usage(tokens) }],
  };
  const currentCycle = {
    startsAt: start / 1000, endsAt: end / 1000, usage: usage(cycleTokens), displayedTokens: cycleTokens,
    status: "localLive", dailyUsage: [{ day: dayKey, startsAt: start / 1000, endsAt: end / 1000, displayedTokens: cycleTokens, status: "localLive" }],
  };
  return { today, quota: null, recentDays: [today], currentCycle, cycleHistory: [], status: "localLive" };
}
function device(id, name, used, isLocal, coverage, cycleTokens = used) {
  return { device: { id, name, platform: isLocal ? "macos" : "windows" }, isLocal, coverage,
    updatedAt: isLocal ? null : end / 1000, snapshot: snapshot(used, cycleTokens) };
}
const fullCoverage = [{ fromMs: start, toMs: end }];
const local = device("mac", "Nc 的 Mac", 100, true, fullCoverage, 83);
const remote = device("win", '<b onclick="alert(1)">Windows</b>', 50, false, fullCoverage, 37);
const twoDevices = {
  snapshot: snapshot(150, 120), devices: [local, remote], refreshing: false,
  observedAt: end / 1000, sync: { configured: true }, combinedAvailable: true, duplicateTokens: 0,
};

test("combined and device totals share the overview and all untrusted text is escaped", () => {
  const html = ui.show({ ...twoDevices, sync: { configured: true, error: "<script>alert(1)</script>" } }, "overview");
  assert.match(html, /今日已记录合计/);
  assert.match(html, /\b150\b/);
  assert.match(html, /Nc 的 Mac[\s\S]*\b100\b/);
  assert.match(html, /&lt;b onclick=&quot;alert\(1\)&quot;&gt;Windows&lt;\/b&gt;[\s\S]*\b50\b/);
  assert.match(html, /&lt;img src=x onerror=&quot;alert\(1\)&quot;&gt;/);
  assert.match(html, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/);
  assert.doesNotMatch(html, /<(?:img|script|b onclick)\b/);
});

test("missing or partial coverage does not display zero while fully covered zero is visible", () => {
  const missing = device("missing", "未同步机器", 0, false, []);
  const partial = device("partial", "同步中机器", 0, false, [{ fromMs: start + 1000, toMs: end }]);
  const idle = device("idle", "空闲机器", 0, false, fullCoverage);
  const html = ui.show({ ...twoDevices, devices: [missing, partial, idle] }, "overview");
  const row = (id) => html.match(new RegExp(`data-device="${id}"[^>]*>[\\s\\S]*?<div class="device-reading">([\\s\\S]*?)</div>`))?.[1] ?? "";
  assert.match(row("missing"), /未收到/);
  assert.match(row("partial"), /部分记录/);
  assert.doesNotMatch(row("missing") + row("partial"), />\s*0\s*</);
  assert.match(row("idle"), />\s*0\s*</);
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
  const selectedDay = ui.detail(conflict, { kind: "day", key: dayKey, deviceId: "mac" });
  assert.match(selectedDay, /100 Token[\s\S]*&lt;img/);
  const cycle = ui.detail(conflict, { kind: "cycle", key: String(start / 1000) });
  assert.match(cycle, /合计暂不可用[\s\S]*Nc 的 Mac[\s\S]*\b83\b/);
  const selectedCycle = ui.detail(conflict, { kind: "cycle", key: String(start / 1000), deviceId: "win" });
  assert.match(selectedCycle, /37 Token[\s\S]*周期内每日用量/);
  assert.doesNotMatch(selectedCycle, /50 Token|额度已用/);
});

test("duplicate records are identified and disabled mode labels local stats", () => {
  assert.match(ui.show({ ...twoDevices, duplicateTokens: 36 }, "overview"), /重复记录已去重[\s\S]*36 Token/);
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
    const fixture = { ...twoDevices, snapshot: s };
    assert.match(page.show(fixture, "overview"), /data-pace="75\.0"[\s\S]*时间剩余 75%[\s\S]*剩余日均可用 25%/);
    s.quota.resetsAt = now + 600;
    assert.match(page.show(fixture, "overview"), /重置前可用 76%/);
    s.quota.resetsAt = now - 600;
    assert.match(page.show(fixture, "overview"), /data-pace="0\.0"[\s\S]*时间剩余 0%/);
    s.quota.resetsAt = now + 3600;
    s.quota.startsAt = now + 600;
    assert.match(page.show(fixture, "overview"), /data-pace="100\.0"[\s\S]*时间剩余 100%/);
    s.quota.resetsAt = now + 600;
    assert.doesNotMatch(page.show(fixture, "overview"), /data-pace=|NaN/);
  }
});

test("positive input shows cache hit rate and clicking a Token value copies the raw count", async () => {
  let copied;
  const page = await mount({ clipboard: { async writeText(value) { copied = value; } } });
  const s = snapshot(1284000);
  s.today.localUsage = { inputTokens: 1120000, cachedInputTokens: 874000, outputTokens: 164000 };
  const html = page.show({ ...twoDevices, snapshot: s }, "overview");
  assert.match(html, /其中缓存[\s\S]*78%[\s\S]*data-copy="874000"/);
  assert.match(html, /aria-label="复制 874,000 Token"/);
  await click(page.panel, { copy: "874000" });
  assert.equal(copied, "874000");
  s.today.localUsage = usage(0);
  s.today.modelUsage = [];
  assert.doesNotMatch(page.show({ ...twoDevices, snapshot: s }, "overview"), /class="hit-rate"/);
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
  assert.match(page.panel.innerHTML, /class="day-tag">今天/);
  assert.doesNotMatch(page.panel.innerHTML, /\brow active\b/);
  await click(page.panel, { day: dayKey });
  assert.match(page.panel.innerHTML, /\brow active\b/);
  const writes = page.detailBody.writes;
  page.events.get("usage-snapshot")({ payload: { ...twoDevices } });
  assert.equal(page.detailBody.writes, writes, "identical data must preserve the existing detail DOM");
  page.modal.close();
  assert.doesNotMatch(page.panel.innerHTML, /\brow active\b/);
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
  assert.doesNotMatch(page.panel.innerHTML, /刚刚已更新/);
  assert.match(page.panel.innerHTML, /暂未更新/);
  reply = true;
  await click(page.panel, { action: "refresh" });
  assert.match(page.panel.innerHTML, /刚刚已更新/);
  const timeout = [...page.timers.values()].find(({ delay }) => delay === 1800);
  assert.ok(timeout);
  timeout.handler();
  page.events.get("usage-snapshot")({ payload: { ...twoDevices, refreshing: false } });
  assert.doesNotMatch(page.panel.innerHTML, /刚刚已更新/);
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

test("connection errors stay in settings and keep the current draft", async () => {
  const page = await mount({ commands: {
    sync_settings: () => ({ deviceName: "My Mac", serverUrl: "https://example.test", enabled: true, tokenConfigured: true }),
    test_sync_connection: () => { throw "认证失败，请检查令牌。"; },
  } });
  await click(page.panel, { action: "settings" });
  await new Promise(setImmediate);
  const fieldset = { disabled: false };
  const feedback = { textContent: "" };
  const form = {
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

test("quit requires confirmation and disarms after three seconds or leaving the overview", async () => {
  const page = await mount();
  page.events.get("usage-snapshot")({ payload: twoDevices });
  await click(page.panel, { action: "exit" });
  assert.match(page.panel.innerHTML, /确认退出/);
  assert.equal(page.calls.some(([name]) => name === "exit_usage"), false);
  const timeout = [...page.timers.values()].find(({ delay }) => delay === 3000);
  assert.ok(timeout);
  timeout.handler();
  assert.doesNotMatch(page.panel.innerHTML, /确认退出/);
  await click(page.panel, { action: "exit" });
  await click(page.panel, { view: "trend" });
  await click(page.panel, { view: "overview" });
  assert.doesNotMatch(page.panel.innerHTML, /确认退出/);
  await click(page.panel, { action: "exit" });
  await click(page.panel, { action: "exit" });
  assert.equal(page.calls.filter(([name]) => name === "exit_usage").length, 1);
});
