import { escape, icon } from "./format.js";
import { quotaArc } from "./quota.js";

export const styles = { aurora: "原生卡片", orbit: "圆弧仪表" };
export const themes = { system: "跟随系统", light: "浅色", dark: "深色" };

export function settingsMarkup(state, style, theme) {
  const path = escape(state.codexHome ?? "未找到 Codex Home");
  const enabled = Boolean(state.sync?.configured);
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
      <span id="settings-sync-state" class="sync-state" data-enabled="${enabled}">${enabled ? "已启用" : "未启用"}</span>
    </div>
    <div id="sync-fields" role="region" aria-label="设备同步设置"></div>
  </section>`;
}

export function settingsFields(settings) {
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

export function settingsError(error) {
  return typeof error === "string" ? error : "暂时无法访问设备同步设置，请重试。";
}

export function toggleTokenVisibility(button) {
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


export function preference(window, key) {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function savePreference(window, key, value) {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // WebView 禁用存储时仍允许本次会话切换外观。
  }
}
