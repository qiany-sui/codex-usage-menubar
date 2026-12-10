# Codex Usage

Codex Usage 是一个在本机运行的用量工具。macOS 菜单栏和 Windows 任务栏托盘使用同一套紧凑的 Tauri 面板与 Rust 统计核心。可查看今日 Token、周额度、最近 7 天趋势、当前额度周期和最近 8 个已结束周期。收起面板后会继续后台刷新，点击「退出」可结束采集。

查看官方额度需要安装并登录 [Codex CLI](https://github.com/openai/codex)。应用会查找 PATH、官方安装位置和支持的 npm 安装布局。自定义 CLI 路径可通过 `CODEX_CLI_PATH` 指定。官方暂时不可用时仍会显示本机用量与最近成功读取的额度。

首次启动时，应用会尝试使用已选择的目录、Codex 返回的目录、`CODEX_HOME` 和用户目录下的 `.codex`。可以右键点击菜单栏或托盘图标，选择「选择目录…」，再选择包含 `sessions` 或 `archived_sessions` 的 Codex Home。

## macOS

支持 Apple Silicon 和 macOS 13 及以上。双击 `Codex Usage.app`，也可通过菜单栏图标随时打开用量窗口。

构建需要 Rust、Node.js 和 Xcode Command Line Tools。在项目根目录运行：

```bash
rtk npm ci
rtk proxy env APPLE_SIGNING_IDENTITY=- npm run tauri -- build --ci --bundles app -- --locked
```

本机签名产物位于 `target/release/bundle/macos/Codex Usage.app`。调试可以运行 `rtk npm run tauri -- dev`。升级本机应用时，按 [AGENTS.md](AGENTS.md) 执行备份、安装和启动台核验。

## Windows 11 x64

运行 x64 安装程序 `*-setup.exe`，安装后可通过开始菜单和任务栏右下角的托盘打开应用。Windows 需要 WebView2。系统缺少运行时时，安装程序会尝试安装。

Windows 托盘直接显示周额度剩余的整数百分比，例如 `62` 表示剩余 `62%`；悬停可查看完整说明。数字采用透明背景，并跟随任务栏深浅色变化。尚未取得额度时显示应用图标。

在 GitHub Actions 的 **Desktop build** 中下载 `Codex-Usage-windows-x64`，或在安装 [Tauri Windows 构建依赖](https://v2.tauri.app/start/prerequisites/#windows)的 Windows x64 电脑上运行：

```powershell
npm ci
cargo test --locked -p usage-core
.\Windows\Package.ps1
```

安装程序位于 `target/x86_64-pc-windows-msvc/release/bundle/nsis/`。

### Windows 下跟随 Codex 自动启停

安装程序会为当前用户注册并启动后台助手，之后每次登录 Windows 自动运行。助手和主程序均按当前用户的普通权限运行。Codex 桌面应用启动时，助手会静默打开用量托盘；Codex 主进程退出后，助手会通知用量应用退出。收到通知后立即收起托盘和面板，后台完成最后一次额度读取与数据库保存。只关闭窗口但主进程仍在时会继续运行。

Codex 运行期间手动退出 Codex Usage 后，本次会话不会再次自动拉起；下次启动 Codex 才会自动打开。也可以随时从开始菜单手动打开。若在 Windows 的“启动应用”中禁用了 `Codex Usage Watcher`，登录后需手动打开一次 Codex Usage 才能恢复本次登录的跟随功能。

助手按官方 Windows 安装包的应用身份和主进程识别 Codex，不会把 Codex CLI、额度查询进程或 ChatGPT 应用当成 Codex。它不读取窗口、命令行参数、任务或对话内容；Codex 退出后仅保留等待下次启动的助手，不再采集用量。升级时会停止旧助手，卸载时会移除本应用的登录项。

## macOS 下跟随 Codex 自动启停

把构建产物放进“应用程序”后，需要手动启动一次 Codex Usage。应用会注册内嵌的后台辅助程序；macOS 首次使用时可能要求在“系统设置 → 通用 → 登录项”中允许它后台运行。

如果 macOS 拒绝运行临时签名的助手，需用同一个 Apple 签发的签名身份签署主程序和助手。构建时将 `APPLE_SIGNING_IDENTITY=-` 换成钥匙串中的签名身份。手动打开菜单栏应用仍可查看统计。[Apple 签名说明](https://developer.apple.com/forums/thread/799910)

后续替换为新版本并重新启动 Codex Usage 时，应用会在主程序、助手、启动配置或安装路径发生变化后自动刷新后台注册，不需要手动删除旧登录项。仅更新主程序时也会刷新，避免旧注册失效导致无法跟随 Codex 启动。

发布新的 macOS 构建时，请递增 `src-tauri/tauri.macos.conf.json` 中的 `bundle.macOS.bundleVersion`。本机实测替换同一构建号的临时签名应用时，系统可能继续按旧构建校验后台助手。

替换应用时，不要把旧版本改名后继续留在 `/Applications` 或 `~/Applications`。即使目录名变成 `Codex Usage.app.backup-*`，macOS 仍可能按包内相同的 bundle identifier 将它收录为另一个启动台项目。需要保留旧版本时，请先移到“废纸篓”或 Applications 目录之外，再复制并启动新版本。

启用后的行为：

- Codex 启动时，自动启动 Codex Usage；
- Codex 使用 `⌘Q`、菜单“退出”、强制退出或崩溃后，自动退出 Codex Usage；
- 只关闭 Codex 窗口、但 Codex 进程仍在运行时，Codex Usage 保持运行；
- Codex 运行期间手动退出 Codex Usage 后，不会立刻强制重新启动，等下次启动 Codex 时再自动打开。

后台辅助程序只通过 macOS 查询运行中应用的 bundle identifier，不读取 Codex 的窗口、任务、对话或文件内容。

## 用量与额度口径

面板顶部可在「概览」「最近 7 天」和「历史周期」间切换，右上角可刷新或打开「设置」。「概览」显示本周剩余额度、时间标线与节奏提示，以及今日 Token 的输入、缓存和输出明细。设置中可查看和更改 Codex Home，切换「原生卡片」与「圆弧仪表」。macOS 升级后会沿用已保存的样式。点按主数值或明细数值可复制精确 Token 数。概览底部显示最新的额度更新时间，退出需要在三秒内再次确认。额度读取失败或读数已过期时，菜单栏保留上次额度并加上 `!`，悬停可查看上次更新时间和状态。超过预计重置时间尚未取得新额度时，概览会提示等待新额度。

未启用设备同步时，首页、七天趋势和周期详情的 Token 均来自本机 Codex 日志。首页和单日详情可按模型查看用量，点击“按模型”可展开首页的列表，点按模型行可查看输入、其中缓存和输出。缺少模型归属的记录列为“未知模型”。

「最近 7 天」顶部显示总量、日均和按七天最高单日 Token 缩放的柱状图，今天以强调色标出。每日列表按日期倒序排列，今天位于最上方。每日列表显示当日额度消耗，直接计算官方已用额度的当日增量。例如官方已用从 38% 升到 45% 时显示 7%。按本地自然日统计，今天的额度消耗截至最近的额度快照。点击日期行可打开满幅详情，查看完整 Token 数值、额度分段和记录完整性。重置日按时间轴展示各段消耗，每段百分比对应各自周期额度，Token 列显示全天用量。零点、日末和重置前使用不超过 10 分钟的记录。跨夜空档要在同周期两侧读数相同时才能确认边界值。只有部分额度增量可确认时标注「记录不完整」。没有可确认增量的分段显示「额度记录不足」，无重置日显示 `—`。

会话索引同时补采 `token_count.rate_limits` 中的周额度快照，补齐应用退出或接口暂时失败时遗漏的历史记录。升级后自动重扫保留范围内的日志，Token 按原事件签名去重。日志额度仅补充主动读取已确认的周期，排除并发会话携带的回退旧值和与后续主动读取冲突的值；当前额度和刷新状态仍以主动读取为准。补采后同周期跨夜读数一致即可重算两天的完整消耗，确实无法确认的缺口仍标为记录不完整。

概览中的「当日额度消耗」可直接打开当天详情。「当前周期累计」和历史周期列表都显示对应周期的「额度已用」。当前周期使用最新官方累计已用值，已结束周期采用周期结束前 10 分钟内的最后一条官方记录。提前重置的周期也以实际采集到的读数为准。已结束周期缺少临近结束的记录时，保留该周期「最后记录」的已用百分比并标注「记录不完整」，悬停可查看该比例对应的采集时间。同周期读数下降、没有可用记录或只有估算边界时显示「额度记录不足」。

点按周期行可打开满幅详情，查看完整 Token 数值、精确到分钟的起止时间及周期内每天的 Token 和额度消耗。关闭详情后保留列表位置。周期内每日的 Token 只统计属于该周期的时段，支持最近 7 天以外的历史周期。额度的「已记录」表示可确认的部分增量。

历史周期结合官方额度记录识别重置：连续额度记录中已用额度仍为 0 时的起点修正归入同一次重置，后续刷新会自动修复已有碎片并重新汇总 Token。已发生额度消耗后的真实重置会保留，因此前后两个真实周期可能共享同一天作为边界日期。

面板主题默认跟随系统。可在「设置 → 外观 → 主题」选择「跟随系统」「浅色」或「深色」，切换即时生效，重启后沿用所选主题。缓存 Token 已包含在输入 Token 中，明细标为「其中缓存」。

## 设备同步

在每台电脑的首页点击右上角齿轮，打开「设置」，找到「设备同步」。填入各自容易辨认的设备名称，以及相同的自有服务器地址和专用同步令牌。可先点「测试连接」验证地址与令牌，再点「保存并启用」。测试连接只读检查服务器和鉴权。服务器地址填写同步模块根路径，例如 `https://example.test/api/codex-usage`。本地联调也可使用 `http://127.0.0.1`、`http://localhost` 或 `http://[::1]`。服务端部署和线上联调由服务器管理员负责。

同步启用后，概览显示「今日已记录合计」及独立的「同步设备」双栏瓷砖。点按设备瓷砖可查看当日的模型明细，从当日详情和周期详情也可下钻到单台设备。各设备使用相同的周期边界，日期按照当前电脑的本地时区显示。周额度仍是同一个 Codex 账号的额度，各设备分项只显示 Token。

历史记录分批同步，界面显示待同步天数。读取失败时显示最近的缓存与上次同步时间。某台设备在所选范围内数据未齐时，界面显示「未收到」或「部分记录」，合计只涵盖已取得的用量。多台电脑复制了相同日志时，设备各自的分项会包含这些记录，合计会去重并显示差额。若同一记录出现互相冲突的 Token 数据，合计暂不可用，仍可查看设备分项。

专用同步令牌保存在 macOS 钥匙串或 Windows 凭据管理器。修改同一服务器的设备名称时可留空沿用令牌，更换服务器时需填写该服务器的令牌。点击「停用同步」后继续显示本机数据，保留设备身份、设置与已有缓存。

## SQLite 数据兼容

Rust 应用直接打开原有数据库：

- macOS：`~/Library/Application Support/Codex Usage/usage.sqlite`
- Windows：`%LOCALAPPDATA%\Codex Usage\usage.sqlite`

沿用 Swift SQLite v3 表结构、Unix 时间戳、事件去重签名和文件游标。较早版本数据库沿用原有升级逻辑，重新补扫日志并保留旧数据。升级前请退出旧版应用。Mac 上已保存的 Codex Home 会在可解析时继续使用。

macOS 和 Windows 各自读取本机 Codex 日志与本机数据库。启用设备同步时，按服务器隔离的同步缓存独立于用量数据库。

## 测试

```bash
rtk cargo test --locked --workspace
rtk proxy node --check ui/app.js
rtk proxy node --test tests/ui-device-sync.mjs
```

macOS 上改动后台助手时，用 `rtk cargo test --locked --workspace --features codex-usage/macos-watcher` 一并运行助手测试。

Rust 测试使用 `crates/usage-core/tests/fixtures/` 中的 JSONL 会话样例验证日志续读和去重，并验证旧版 Swift 写出的 SQLite v3 数据、早期库升级、事务回滚和额度周期。Windows CI 在 x64 上执行 workspace 测试、构建 NSIS 安装包，并检查应用启动、后台助手单实例和正常退出。

## 数据来源与隐私边界

核心库只调用 Codex `app-server` 的只读方法：

- `initialize`
- `account/rateLimits/read`

本地 session 索引提取 Token 计数、模型标识、时间和文件游标。启用设备同步后，应用只向你配置的服务器发送设备信息、覆盖范围、Token 记录及主动采样的额度记录。同步数据不含会话正文、原始日志或 Codex 登录凭据。应用没有遥测或分析 SDK。退出时停止监听、退出子进程并为 SQLite 执行 WAL checkpoint。

## 项目结构

```text
crates/usage-core/   # Rust 统计、数据库、日志和 Codex app-server
src-tauri/          # 桌面应用、托盘、目录对话框和系统集成
ui/                 # macOS 和 Windows 共用的界面
Windows/            # Windows 构建和启动测试
```

## License

本项目采用 [MIT License](LICENSE)。
