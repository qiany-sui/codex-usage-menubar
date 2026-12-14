# 项目协作约定

## Git 分支管理

- 远端只保留 `main`。开发时可以创建本地临时分支，临时分支不推送到远端。
- 交付前先验证改动，再将临时分支合并到本地 `main`，随后只推送 `main`。
- 确认改动已合入 `main` 后，清理对应的本地临时分支和已有的远端临时分支。

## 架构边界

- 按设备累计用量。同一账号在本机切换 Codex Home 延续历史，重置目录监听、扫描范围和进行中的同步任务。设备 ID 只标识本机。
- `usage-core` 负责日志索引和周额度采集。`store` 处理持久化，`reconcile` 只做计算，`service` 管理快照与保留窗口，`presentation` 提供覆盖状态、去重结果和展示字段。保留 Swift SQLite v3 兼容、事件签名和同步 v1。
- 本机线程独占用量库。同步线程只上传本机数据，独立处理 HTTP 和缓存。合并时使用最新本机数据，丢弃旧配置的响应。局部文件通知不能推进整目录覆盖时间。
- 共享界面使用原生 ES 模块和严格 CSP。保持 macOS 与 Windows 的统计口径、外观偏好和手动退出语义一致。用户操作由界面处理，业务判断复用 Rust 输出。
- 当前行为以本文件、[README.md](README.md) 和回归测试为准。本地 `docs/superpowers/` 仅供查阅历史设计。

## 验证范围

- 统一入口为 `rtk proxy npm run verify`，检查产品版本、Rust 格式、全部前端模块语法、UI 测试和 Rust workspace。macOS 自动包含后台助手。发布时递增 `src-tauri/tauri.macos.conf.json` 的 `bundleVersion`，执行 `rtk proxy npm run verify -- <上次发布的完整提交 SHA>` 做对比。CI 使用推送前或 PR 基准提交。
- 修改 Rust 统计、存储或系统接入时，运行 `rtk cargo test --locked -p usage-core`，并复用现有 Swift 兼容性测试数据。
- 修改桌面应用或共享界面时，运行 `rtk cargo test --locked --workspace` 和 `rtk proxy node --check ui/app.js`，构建并打开受影响的页面。
- Windows 仅支持 x64。`Windows/Test-Package.ps1` 会实际安装、注册登录项并卸载，只允许在一次性 GitHub 托管环境中运行。原生测试和打包由 `.github/workflows/desktop.yml` 在 Windows x64 上执行，实机验收由 Nc 在 Windows 电脑上完成。

## 本机应用交付

本项目日常使用的应用安装在 `/Applications/Codex Usage.app`。修改桌面应用或用量统计的功能、界面或运行行为后，**默认必须完成构建、安装、启动台入口更新、重启和运行验证，才能报告交付完成**。从启动台点击 Codex Usage 图标，也必须打开本次交付的新版。只在构建目录生成新版或提供产物链接，不代表用户已经在使用新版；重启旧的已安装应用也不会自动更新。

纯文档修改、只读调查，以及用户明确要求仅修改代码或生成构建产物时，不需要安装和重启。

交付步骤：

1. 按上述验证范围完成测试，再构建本机签名的 Release App。
2. 核对构建产物和签名，再退出当前运行的 Codex Usage。仅操作该应用，不退出 Codex 桌面应用。
3. 将旧版备份到 Applications 目录之外，例如 `DerivedData/Install-Backups/<时间戳>/Codex Usage.app`。不要把改名后的旧版留在 `/Applications` 或 `~/Applications`，避免重复的启动台项目。
4. 用新版完整替换 `/Applications/Codex Usage.app`，保留现有用量数据库和用户偏好设置，并核验安装包签名。比较安装后的主程序、后台助手和 LaunchAgent 配置与本次 Release 产物，确保一致。若替换失败，恢复旧版并说明实际状态。
5. 更新并核验启动台中的 Codex Usage 入口，确保关联 `/Applications/Codex Usage.app` 的新版。若存在指向旧构建副本的失效或重复入口，定位并仅修复本应用的入口，保留其他应用和启动台布局。
6. 退出正在运行的 Codex Usage 后，从启动台点击其图标重新启动。核对实际运行进程的可执行文件路径为 `/Applications/Codex Usage.app/Contents/MacOS/Codex Usage`，并比较该可执行文件与本次 Release 产物的 SHA-256，确认启动台打开的是新版。
7. 打开受影响的页面，验证新增功能或修复结果。已允许后台助手运行时，核对系统载入的 LaunchAgent 使用本次安装的后台助手。若启动台或界面自动检查不可用，先完成安装、从明确安装路径启动和进程核验，并分别说明尚未完成的启动台或页面验证；直接启动安装路径不能替代启动台入口核验。

只有完成实际安装和重启后，才在交付说明中写“已安装并重启”；若被权限或其他问题阻止，应明确说明停在哪一步以及还需要什么操作。

### 交付命令

使用 `rtk proxy python3 -B scripts/macos-delivery.py <动作>` 分步执行。脚本不退出正在运行的应用，不自动点击图标或验收页面。

| 动作 | 执行时机和检查 |
| --- | --- |
| `build` / `inspect` | 完成下方 Release 构建并核对版本、签名与助手配置，或只检查已有产物 |
| `install` | 正常退出 Codex Usage 后执行。备份旧应用和 SQLite 库，验证副本后替换应用，比较文件摘要并注册，替换失败恢复原应用 |
| `launcher` | 只读核对唯一的启动台书签和 LaunchServices 目标 |
| `verify` | 从启动台点击图标后，核对应用、运行进程、已启用的助手和启动台入口 |

若助手已获准运行，`launchctl print gui/<uid>/com.local.CodexUsage.Watcher` 持续显示 `EX_CONFIG`，先核对应用签名、启动台目标、当前安装包及系统日志。仅当日志确认刚升级的本机签名助手出现 `Launch Constraint Violation` 时，正常退出 Codex Usage，用 `rtk proxy open '/Applications/Codex Usage.app' --args -companionHelperFingerprint refresh-registration` 临时触发本应用重新登记，再核对 `verify`。保留系统授权与其他登录项，不清空用户偏好。该命令不能替代启动台点击验收。

### Release 构建命令

```bash
rtk npm ci
rtk proxy env APPLE_SIGNING_IDENTITY=- npm run tauri -- build --ci --bundles app -- --locked
```

产物：`target/release/bundle/macos/Codex Usage.app`。用于本机安装的版本保留本机签名。Windows 构建命令见 [README.md](README.md)。
