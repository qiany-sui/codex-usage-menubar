param(
    [Parameter(Mandatory)][string]$Executable,
    [Parameter(Mandatory)][string]$Installer
)

$ErrorActionPreference = 'Stop'
# NSIS 写入当前用户的登录项，Tauri 通过系统 Known Folder 定位数据库。只在一次性托管用户中运行。
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Installer checks require a disposable GitHub-hosted Windows runner.'
}
$localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
$appData = Join-Path $localAppData 'Codex Usage'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runName = 'Codex Usage Watcher'
function Get-RegisteredWatcher {
    (Get-ItemProperty -LiteralPath $runKey -ErrorAction SilentlyContinue).$runName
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

$process = $null
$watcher = $null
$duplicate = $null
$stop = $null
try {
    $logs = Join-Path $sandbox 'codex'
    New-Item -ItemType Directory -Path (Join-Path $logs 'sessions') -Force | Out-Null
    $install = Join-Path $sandbox 'installed'
    $installedApp = Join-Path $install 'Codex Usage.exe'
    $setupProcess = Start-Process -FilePath $setup -ArgumentList '/S', "/D=$install" -PassThru
    if (!$setupProcess.WaitForExit(120000) -or $setupProcess.ExitCode -ne 0) {
        throw 'Silent installation failed or timed out.'
    }
    if ((Get-RegisteredWatcher) -ne ('"' + $installedApp + '" --watch-codex')) {
        throw 'The installer did not register the installed companion for this account.'
    }
    if ((Get-FileHash -LiteralPath $release).Hash -ne (Get-FileHash -LiteralPath $installedApp).Hash) {
        throw 'The installed executable differs from the release artifact.'
    }
    $start = [Diagnostics.ProcessStartInfo]::new($installedApp)
    $start.UseShellExecute = $false
    $start.Environment['CODEX_HOME'] = $logs
    $start.Environment.Remove('CODEX_CLI_PATH') | Out-Null
    $start.Environment['PATH'] = "$env:SystemRoot\System32;$env:SystemRoot"
    $start.Environment['APPDATA'] = $sandbox
    $start.Environment['LOCALAPPDATA'] = $sandbox
    $start.Environment['WEBVIEW2_USER_DATA_FOLDER'] = Join-Path $sandbox 'webview'
    $process = [Diagnostics.Process]::Start($start)

    $database = Join-Path $appData 'usage.sqlite'
    $isolatedDatabase = Join-Path $sandbox 'Codex Usage\usage.sqlite'
    $deadline = (Get-Date).AddSeconds(45)
    do {
        $process.Refresh()
        if ($process.HasExited) { throw "Codex Usage exited early with code $($process.ExitCode)." }
        $windowReady = [CodexUsageSmokeWindow]::HasTitle($process.Id, 'Codex Usage')
        $databaseReady = (Test-Path -LiteralPath $database -PathType Leaf) -or
            (Test-Path -LiteralPath $isolatedDatabase -PathType Leaf)
        if ($windowReady -and $databaseReady) {
            break
        }
        Start-Sleep -Milliseconds 250
    } while ((Get-Date) -lt $deadline)
    if (!$windowReady -or !$databaseReady) {
        throw "Codex Usage startup timed out after 45 seconds (window created: $windowReady, database initialized: $databaseReady)."
    }

    $control = [Diagnostics.ProcessStartInfo]::new($start.FileName)
    $control.UseShellExecute = $false
    $control.CreateNoWindow = $true
    $control.Arguments = '--watch-codex'
    # 安装钩子及应用均可能发起启动，先等待短命的重复进程退出。
    $deadline = (Get-Date).AddSeconds(15)
    do {
        $watchers = @(Get-Process -Name 'Codex Usage' -ErrorAction SilentlyContinue |
            Where-Object { $_.Id -ne $process.Id -and $_.Path -eq $installedApp })
        if ($watchers.Count -eq 1) {
            $candidate = $watchers[0]
            if (!$candidate.WaitForExit(1500)) {
                $watcher = $candidate
                break
            }
        }
        Start-Sleep -Milliseconds 250
    } while ((Get-Date) -lt $deadline)
    if (!$watcher) { throw 'The installed companion did not start as a single instance.' }
    $duplicate = [Diagnostics.Process]::Start($control)
    if (!$duplicate.WaitForExit(5000) -or $duplicate.ExitCode -ne 0) {
        throw 'A second companion watcher did not exit cleanly.'
    }

    $control.Arguments = '--stop-companion'
    $stop = [Diagnostics.Process]::Start($control)
    if (!$stop.WaitForExit(35000) -or $stop.ExitCode -ne 0) {
        throw 'The app and companion watcher did not shut down gracefully.'
    }
    if (!$process.WaitForExit(5000) -or !$watcher.WaitForExit(5000)) {
        throw 'A Codex Usage process remained after the shutdown request.'
    }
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
    Write-Output 'Verified NSIS install, executable hash, login registration, window, database, singleton, graceful exit and uninstall.'
} finally {
    foreach ($child in @($duplicate, $stop, $watcher, $process)) {
        if ($child -and !$child.HasExited) {
            Stop-Process -Id $child.Id -Force
            $child.WaitForExit()
        }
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
}
