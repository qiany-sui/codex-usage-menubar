param(
    [Parameter(Mandatory)][string]$Executable,
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$PreviousExecutable,
    [Parameter(Mandatory)][string]$PreviousInstaller
)

$ErrorActionPreference = 'Stop'
# NSIS 写入当前用户的登录项，Tauri 通过系统 Known Folder 定位数据库。只在一次性托管用户中运行。
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Installer checks require a disposable GitHub-hosted Windows runner.'
}
$localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
$appData = Join-Path $localAppData 'Codex Usage'
$runKey = 'HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run'
$runName = 'Codex Usage Watcher'
function Get-RegisteredWatcher {
    [Microsoft.Win32.Registry]::GetValue($runKey, $runName, $null)
}
if ((Test-Path -LiteralPath $appData) -or (Get-RegisteredWatcher) -or
    (Get-Process -Name 'Codex Usage' -ErrorAction SilentlyContinue)) {
    throw 'The disposable account already has Codex Usage data, registration or processes.'
}
$release = (Resolve-Path -LiteralPath $Executable).Path
$setup = (Resolve-Path -LiteralPath $Installer).Path
$sandbox = Join-Path ([IO.Path]::GetTempPath()) ("codex-usage-" + [Guid]::NewGuid().ToString('N'))
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class CodexUsageSmokeWindow
{
    private delegate bool WindowCallback(IntPtr window, IntPtr parameter);

    [DllImport("user32.dll")]
    private static extern bool EnumWindows(WindowCallback callback, IntPtr parameter);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetWindowText(IntPtr window, StringBuilder title, int capacity);

    public static bool HasTitle(uint processId, string title)
    {
        // 焦点丢失时用量面板会隐藏，仍需检查测试进程创建的窗口。
        var text = new StringBuilder(title.Length + 2);
        bool found = false;
        EnumWindows((window, _) =>
        {
            GetWindowThreadProcessId(window, out uint owner);
            found = owner == processId &&
                GetWindowText(window, text, text.Capacity) == title.Length &&
                text.ToString() == title;
            return !found;
        }, IntPtr.Zero);
        return found;
    }
}
'@

$install = Join-Path $sandbox 'installed'
$installedApp = Join-Path $install 'Codex Usage.exe'
function Get-InstalledProcesses {
    Get-Process -Name 'Codex Usage' -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $installedApp }
}

function Install-UsageBuild([string]$setup, [string]$release) {
    $setupProcess = Start-Process -FilePath $setup -ArgumentList '/S', "/D=$install" -PassThru
    if (!$setupProcess.WaitForExit(120000) -or $setupProcess.ExitCode -ne 0) {
        throw 'Silent installation failed or timed out.'
    }
    Write-Output 'Checking the login command and installed executable.'
    $registered = Get-RegisteredWatcher
    if (!$registered) { throw 'The installer did not register the companion for this account.' }
    if ($registered -ne ('"' + $installedApp + '" --watch-codex')) {
        throw 'The registered login command does not point to the installed executable with --watch-codex.'
    }
    node (Join-Path $PSScriptRoot 'verify-installed.mjs') $release $installedApp
    if ($LASTEXITCODE -ne 0) { throw 'The installed executable differs from the expected NSIS build.' }
}

# 必须在主程序可以补启动助手之前验证安装器。短命的重复进程退出后再次核对同一个 PID。
function Get-StableWatcher([int]$appId = 0) {
    $deadline = (Get-Date).AddSeconds(20)
    do {
        $watchers = @(Get-InstalledProcesses | Where-Object { $_.Id -ne $appId })
        if ($watchers.Count -eq 1 -and !$watchers[0].WaitForExit(1500)) {
            $running = @(Get-InstalledProcesses | Where-Object { $_.Id -ne $appId })
            if ($running.Count -eq 1 -and $running[0].Id -eq $watchers[0].Id) {
                $details = Get-CimInstance Win32_Process -Filter "ProcessId = $($running[0].Id)"
                if ($details.ExecutablePath -ne $installedApp -or $details.CommandLine -notmatch '\s--watch-codex\s*$') {
                    throw 'Expected the installed watcher process with --watch-codex.'
                }
                return $running[0]
            }
        }
        Start-Sleep -Milliseconds 250
    } while ((Get-Date) -lt $deadline)
    throw 'No stable single watcher at the installed path.'
}

$logs = Join-Path $sandbox 'codex'
$database = Join-Path $appData 'usage.sqlite'
$homeFile = Join-Path $appData 'codex-home.txt'
$settings = Join-Path $appData 'sync-settings.json'
function Start-UsagePanel {
    $start = [Diagnostics.ProcessStartInfo]::new($installedApp)
    $start.UseShellExecute = $false
    $start.Environment['CODEX_HOME'] = $logs
    $start.Environment.Remove('CODEX_CLI_PATH') | Out-Null
    $start.Environment['PATH'] = "$env:SystemRoot\System32;$env:SystemRoot"
    $start.Environment['WEBVIEW2_USER_DATA_FOLDER'] = Join-Path $sandbox 'webview'
    $process = [Diagnostics.Process]::Start($start)

    $deadline = (Get-Date).AddSeconds(45)
    do {
        $process.Refresh()
        if ($process.HasExited) { throw "Codex Usage exited early with code $($process.ExitCode)." }
        $windowReady = [CodexUsageSmokeWindow]::HasTitle($process.Id, 'Codex Usage')
        $databaseReady = Test-Path -LiteralPath $database -PathType Leaf
        if ($windowReady -and $databaseReady) {
            break
        }
        Start-Sleep -Milliseconds 250
    } while ((Get-Date) -lt $deadline)
    if (!$windowReady -or !$databaseReady) {
        throw "Codex Usage startup timed out after 45 seconds (window created: $windowReady, database initialized: $databaseReady)."
    }

    return $process
}

function Uninstall-UsageBuild {
    $uninstall = Join-Path $install 'uninstall.exe'
    $removal = Start-Process -FilePath $uninstall -ArgumentList '/S' -PassThru
    if (!$removal.WaitForExit(60000) -or $removal.ExitCode -ne 0) { throw 'Silent uninstall failed.' }
    $deadline = (Get-Date).AddSeconds(25)
    while (((Get-RegisteredWatcher) -or (Test-Path -LiteralPath $installedApp)) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 250
    }
    if ((Get-RegisteredWatcher) -or (Test-Path -LiteralPath $installedApp)) {
        throw 'Uninstall left a registration or executable behind.'
    }
}

function Assert-UsageRecord {
    node (Join-Path $PSScriptRoot 'verify-usage.mjs') $database
    if ($LASTEXITCODE -ne 0) { throw 'Missing or duplicated usage after installation.' }
}

try {
    New-Item -ItemType Directory -Path (Join-Path $logs 'sessions') -Force | Out-Null
    Write-Output 'Fresh install: checking installer-started watcher without running the panel.'
    Install-UsageBuild $setup $release
    $fresh = Get-StableWatcher
    Uninstall-UsageBuild
    if (!$fresh.WaitForExit(5000)) { throw 'The first uninstall left the watcher running.' }

    Write-Output 'Installing the previous build and recording synthetic usage and preferences.'
    Install-UsageBuild $PreviousInstaller $PreviousExecutable
    $oldWatcher = Get-StableWatcher
    New-Item -ItemType Directory -Path $appData -Force | Out-Null
    [IO.File]::WriteAllText($homeFile, $logs)
    $sample = Join-Path $logs 'sessions/upgrade.jsonl'
    $timestamp = [DateTime]::UtcNow.AddMinutes(-1).ToString('o')
    $record = '{"timestamp":"' + $timestamp + '","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":314,"cached_input_tokens":20,"output_tokens":15}}}}'
    [IO.File]::WriteAllText($sample, "$record`n")
    $oldPanel = Start-UsagePanel
    if ((Get-StableWatcher $oldPanel.Id).Id -ne $oldWatcher.Id) { throw 'Previous watcher was replaced.' }
    Assert-UsageRecord
    $settingsHash = (Get-FileHash -LiteralPath $settings).Hash
    if ($oldWatcher.HasExited -or $oldPanel.HasExited) { throw 'Previous processes exited before upgrade.' }

    Write-Output 'Upgrading in place while the previous app and watcher are running.'
    Install-UsageBuild $setup $release
    if (!$oldWatcher.WaitForExit(5000) -or !$oldPanel.WaitForExit(5000)) {
        throw 'Previous processes survived the upgrade.'
    }
    $watcher = Get-StableWatcher
    Assert-UsageRecord
    if ((Get-FileHash -LiteralPath $settings).Hash -ne $settingsHash -or [IO.File]::ReadAllText($homeFile) -ne $logs) {
        throw 'Upgrade changed the device identity or Codex Home preference.'
    }
    # 移走样本，避免重新索引掩盖升级中的丢失。
    Move-Item -LiteralPath $sample -Destination $sandbox
    Write-Output 'Starting the upgraded app and checking the window, database and watcher.'
    $process = Start-UsagePanel
    if ((Get-StableWatcher $process.Id).Id -ne $watcher.Id) {
        throw 'The app replaced the installer-started watcher.'
    }

    $control = [Diagnostics.ProcessStartInfo]::new($installedApp)
    $control.UseShellExecute = $false
    $control.CreateNoWindow = $true
    $control.Arguments = '--watch-codex'
    $duplicate = [Diagnostics.Process]::Start($control)
    if (!$duplicate.WaitForExit(5000) -or $duplicate.ExitCode -ne 0) {
        throw 'A second companion watcher did not exit cleanly.'
    }

    Write-Output 'Requesting graceful shutdown of the app and watcher.'
    $control.Arguments = '--stop-companion'
    $stop = [Diagnostics.Process]::Start($control)
    if (!$stop.WaitForExit(35000) -or $stop.ExitCode -ne 0) {
        throw 'The app and companion watcher did not shut down gracefully.'
    }
    if (!$process.WaitForExit(5000) -or !$watcher.WaitForExit(5000)) {
        throw 'A Codex Usage process remained after the shutdown request.'
    }
    Assert-UsageRecord
    if ((Get-FileHash -LiteralPath $settings).Hash -ne $settingsHash -or [IO.File]::ReadAllText($homeFile) -ne $logs) {
        throw 'The upgraded app did not preserve preferences.'
    }
    Uninstall-UsageBuild
    Write-Output 'Verified fresh install, watcher handover, in-place upgrade, preferences, usage, window, graceful exit and uninstall.'
} catch {
    # 安装器也会创建助手，某个早期断言失败时它还没被测试脚本接管。
    # 只收尾这次安装的进程，让原始错误传给 CI。失败的临时目录随一次性 runner 回收。
    $failure = $_
    foreach ($child in @(Get-InstalledProcesses)) {
        try {
            if (!$child.HasExited) {
                $child.Kill()
                $null = $child.WaitForExit(5000)
            }
        } catch {
            Write-Warning 'Could not stop a process from the disposable installation.'
        }
    }
    throw $failure
}

if (Test-Path -LiteralPath $sandbox) {
    $cleanupPath = [IO.Path]::GetFullPath($sandbox)
    $tempParent = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
    if ([IO.Path]::GetDirectoryName($cleanupPath) -ne $tempParent -or
        ![IO.Path]::GetFileName($cleanupPath).StartsWith('codex-usage-')) {
        throw 'Refusing to remove an unexpected test directory.'
    }
    Remove-Item -LiteralPath $cleanupPath -Recurse -Force
}
