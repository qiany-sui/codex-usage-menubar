import { escape, number } from "./format.js";
import { findDay, findCycle } from "./devices.js";
import { quotaView } from "./quota.js";
import { usageView } from "./records.js";
import { styles, themes, preference, savePreference, settingsMarkup, settingsFields,
  settingsError, toggleTokenVisibility } from "./settings.js";

export async function mountPanel(window) {
  const { document } = window;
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
  const pageLabels = { overview: "概览", trend: "最近 7 天", history: "历史周期" };

  let style = "aurora";
  let styleChanged = false;
  let view = "overview";
  let state = { snapshot: null, message: null, refreshing: true };
  let screen = usageView(state);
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

  function updateDashboardHeader(snapshot) {
    const warning = state.quotaStale ? "额度为上次记录" : snapshot?.quotaRefreshFailed ? "暂时无法获取额度"
      : snapshot?.status === "stale" ? "部分用量未能更新" : !snapshot && !state.refreshing ? "暂无数据" : "";
    const refreshing = Boolean(state.refreshing || refreshRequest);
    const busy = Boolean(refreshing || state.sync?.syncing);
    const label = refreshing ? "正在刷新…" : refreshFeedback?.text ?? (warning || (screen.configured() ? "多设备用量" : "本机用量"));
    if (statusText.textContent !== label) {
      statusText.textContent = label;
      panelStatus.title = label;
    }
    panelStatus.classList.toggle("warning", !refreshing && Boolean(refreshFeedback?.warning ?? warning));
    panelStatus.classList.toggle("busy", refreshing);
    refreshButton.classList.toggle("refreshing", busy);
    refreshButton.disabled = busy;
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
    const entry = selection.deviceId ? screen.devices().find((item) => item.device.id === selection.deviceId) : null;
    const snapshot = selection.deviceId ? entry?.snapshot : state.snapshot;
    const missing = '<p>此设备或日期已不在当前记录中。</p>';
    let title, markup;
    if (selection.kind === "explanation") {
      title = "额度消耗说明";
      markup = '<p>每段按各自周期额度计算，Token 为全天总量。</p><p>已记录消耗仅包含可确认的增量。</p>';
    } else if (selection.kind === "day") {
      const day = snapshot && findDay(snapshot, selection.key);
      title = entry ? `${entry.device.name} · ${selection.key}` : selection.key;
      markup = day ? screen.dayDetail(day, entry) : missing;
    } else {
      const cycle = snapshot && findCycle(snapshot, selection.key);
      title = entry ? `${entry.device.name} · 周期详情` : cycle && cycle === snapshot.currentCycle ? "当前周期详情" : "历史周期详情";
      markup = cycle ? screen.cycleDetail(cycle, entry) : missing;
    }
    dialogHeader(title, selection.parent?.label ?? pageLabels[view]);
    if (!backgroundRefresh || detailMarkup !== markup) {
      const focused = backgroundRefresh && detailBody.contains(document.activeElement) ? document.activeElement : null;
      detailMarkup = markup;
      detailBody.innerHTML = markup;
      applyProgress(detailBody);
      if (position) restoreDisclosures(detailBody, position.disclosed);
      dialog.scrollTop = position?.scroll ?? 0;
      restoreOpener(detailBody, focused);
    }
    if (!dialog.open) dialog.showModal();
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
    detailBody.innerHTML = settingsMarkup(state, style, document.documentElement.dataset.theme);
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
      fields.innerHTML = '<p class="setting-help" role="status">正在读取同步设置…</p>';
      const settings = await invoke("sync_settings");
      if (settingsSession === session && dialog.open) {
        fields.innerHTML = settingsFields(settings);
        const syncState = detailBody.querySelector("#settings-sync-state");
        syncState.dataset.enabled = String(settings.enabled);
        syncState.textContent = settings.enabled ? "已启用" : "未启用";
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
      fields.innerHTML = `<p class="setting-feedback error" role="alert">${escape(settingsError(error))}</p>
        <button type="button" class="text-button" data-action="settings-retry">重试</button>`;
    } finally {
      session.loading = false;
    }
  }

  function refreshSettingsPath() {
    const path = detailBody.querySelector("#settings-home-path");
    const text = state.codexHome ?? "未找到 Codex Home";
    if (path && path.textContent !== text) {
      path.textContent = text;
      path.title = text;
    }
    const feedback = detailBody.querySelector("#settings-path-feedback");
    if (feedback && state.notice === "invalidHome") feedback.textContent = state.message;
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
    styleChanged = true;
    savePreference(window, "interfaceStyle", style);
    for (const button of detailBody.querySelectorAll("[data-style]")) {
      button.setAttribute("aria-pressed", String(button.dataset.style === style));
    }
    render();
  }

  function changeTheme(chosen) {
    if (!Object.hasOwn(themes, chosen)) return;
    document.documentElement.dataset.theme = chosen;
    savePreference(window, "interfaceTheme", chosen);
    for (const button of detailBody.querySelectorAll("[data-theme]")) {
      button.setAttribute("aria-pressed", String(button.dataset.theme === chosen));
    }
  }

  async function submitSyncSettings(form, action) {
    const session = settingsSession;
    const testing = action === "test";
    if (!session || session.operation || (testing && !form.reportValidity())) return;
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
    feedback.classList.remove("success", "error");
    feedback.textContent = testing ? "正在测试连接…" : enabled ? "正在保存设置…" : "正在停用同步…";
    try {
      const result = await invoke(testing ? "test_sync_connection" : "save_sync_settings", {
        input: testing ? fields : { enabled, ...fields },
      });
      if (settingsSession !== session) return;
      if (testing) {
        feedback.classList.toggle("success", true);
        feedback.textContent = result;
      } else closeDetails(restoreFocus);
    } catch (error) {
      if (settingsSession === session) {
        feedback.classList.add("error");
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
    const presentation = quotaView(quota, clock);
    const needsModelSpace = Boolean(snapshot?.today.modelUsage?.length) && screen.totalVisible(snapshot.today);
    const needsDeviceSpace = screen.configured() && screen.devices().length > 0;
    if (needsModelSpace !== hasModelRows || needsDeviceSpace !== hasDeviceRows) {
      hasModelRows = needsModelSpace;
      hasDeviceRows = needsDeviceSpace;
      invoke("resize_usage_panel", { hasModelRows, hasDeviceRows }).catch(onError);
    }
    document.documentElement.dataset.style = style;
    document.documentElement.classList.toggle("low", presentation.low);
    updateDashboardHeader(snapshot);
    const pageChanged = renderedView !== view;
    if (pageChanged) {
      renderedView = view;
      content.className = view;
      for (const button of viewButtons) {
        if (button.dataset.view === view) button.setAttribute("aria-current", "page");
        else button.removeAttribute("aria-current");
      }
    }
    const markup = view === "overview" ? screen.overview(snapshot, { ...presentation, style, rounded: state.remainingPercent }, exitTimer)
      : snapshot ? screen[view](snapshot, selection?.highlightedDay)
      : '<p class="empty">暂无用量数据</p>';
    if (markup !== panelMarkup || pageChanged) {
      const focused = !pageChanged && panelPage.contains(document.activeElement) ? document.activeElement : null;
      const disclosed = pageChanged ? new Set() : disclosureState(panelPage);
      const scroll = pageChanged ? 0 : panelPage.querySelector("[data-scroll]")?.scrollTop ?? 0;
      panelMarkup = markup;
      panelPage.innerHTML = markup;
      restoreDisclosures(panelPage, disclosed);
      applyProgress(panelPage);
      const scrollArea = panelPage.querySelector("[data-scroll]");
      if (scrollArea) scrollArea.scrollTop = scroll;
      restoreOpener(panelPage, focused);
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
    applyState({ ...state, message: "无法读取用量。", notice: null, refreshing: false });
  }

  function updateScrollFade() {
    const area = panelPage.querySelector(".overview-scroll");
    const fade = panelPage.querySelector(".scroll-fade");
    if (area && fade) fade.hidden = area.scrollTop + area.clientHeight >= area.scrollHeight - 1;
  }

  function clearCopyFeedback() {
    if (!copyFeedback) return;
    window.clearTimeout(copyFeedback.timer);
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
    request.timer = window.setTimeout(clearCopyFeedback, 1600);
  }

  function clearRefreshFeedback() {
    window.clearTimeout(refreshFeedbackTimer);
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
    refreshFeedbackTimer = window.setTimeout(() => { clearRefreshFeedback(); render(); }, 1800);
    render();
  }

  function clearExit() {
    window.clearTimeout(exitTimer);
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
    exitTimer = window.setTimeout(() => cancelExit(document.activeElement?.dataset?.action === "exit"), 3000);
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
    const disclosure = (node) => node.closest?.("details")?.dataset.disclosure;
    const replacement = opener.isConnected ? opener : [...scope.querySelectorAll("button, summary")]
      .find((button) => button.className === opener.className
        && disclosure(button) === disclosure(opener)
        && keys.every((key) => button.dataset[key] === opener.dataset[key]));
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
  window.addEventListener("resize", updateScrollFade);

  content.addEventListener("click", (event) => {
    const button = clickedButton(event.target);
    if (!button) return;
    const { view: page, day, cycle, action, copy } = button.dataset;
    if (page && Object.hasOwn(pageLabels, page)) return navigate(page);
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

  function applyState(next) {
    if (state.revision != null && (next.revision == null || next.revision < state.revision)) return;
    state = next;
    screen = usageView(state);
    render();
  }

  const savedTheme = preference(window, "interfaceTheme");
  document.documentElement.dataset.theme = Object.hasOwn(themes, savedTheme) ? savedTheme : "system";
  const saved = preference(window, "interfaceStyle");
  if (Object.hasOwn(styles, saved)) style = saved;

  // 订阅先于初始查询。旧版偏好的迁移失败或返回较慢都不应阻塞用量。
  const subscription = listen("usage-snapshot", ({ payload }) => applyState(payload));
  const hidden = listen("usage-panel-hidden", panelHidden).catch(() => {});
  const migration = saved == null ? invoke("legacy_interface_style").then((migrated) => {
    if (!styleChanged && Object.hasOwn(styles, migrated)) {
      changeStyle(migrated);
    }
  }).catch(() => {}) : null;
  try {
    await subscription.catch(() => {});
    applyState(await invoke("current_usage"));
  } catch {
    if (state.revision == null) onError();
  }
  await Promise.all([hidden, migration]);
}
