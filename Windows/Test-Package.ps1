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

try {
    $logs = Join-Path $sandbox 'codex'
    New-Item -ItemType Directory -Path (Join-Path $logs 'sessions') -Force | Out-Null
    Write-Output 'Installing the NSIS package in a fresh directory.'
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
    if ((Get-FileHash -LiteralPath $release).Hash -ne (Get-FileHash -LiteralPath $installedApp).Hash) {
        throw 'The installed executable differs from the release artifact.'
    }

    Write-Output 'Starting the installed app and checking the window and database.'
    $start = [Diagnostics.ProcessStartInfo]::new($installedApp)
    $start.UseShellExecute = $false
    $start.Environment['CODEX_HOME'] = $logs
    $start.Environment.Remove('CODEX_CLI_PATH') | Out-Null
    $start.Environment['PATH'] = "$env:SystemRoot\System32;$env:SystemRoot"
    $start.Environment['WEBVIEW2_USER_DATA_FOLDER'] = Join-Path $sandbox 'webview'
    $process = [Diagnostics.Process]::Start($start)

    $database = Join-Path $appData 'usage.sqlite'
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

    Write-Output 'Checking that the installed watcher stays single-instance.'
    $control = [Diagnostics.ProcessStartInfo]::new($start.FileName)
    $control.UseShellExecute = $false
    $control.CreateNoWindow = $true
    $control.Arguments = '--watch-codex'
    # 安装钩子及应用均可能发起启动，先等待短命的重复进程退出。
    $deadline = (Get-Date).AddSeconds(15)
    do {
        $watchers = @(Get-InstalledProcesses | Where-Object { $_.Id -ne $process.Id })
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

    Write-Output 'Requesting graceful shutdown of the app and watcher.'
    $control.Arguments = '--stop-companion'
    $stop = [Diagnostics.Process]::Start($control)
    if (!$stop.WaitForExit(35000) -or $stop.ExitCode -ne 0) {
        throw 'The app and companion watcher did not shut down gracefully.'
    }
    if (!$process.WaitForExit(5000) -or !$watcher.WaitForExit(5000)) {
        throw 'A Codex Usage process remained after the shutdown request.'
    }
    Write-Output 'Checking silent uninstall and login command removal.'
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
