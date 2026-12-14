"""在项目根目录构建、备份安装或只读核验本机 Codex Usage。"""
import argparse
import contextlib
import ctypes
import hashlib
import json
import os
import plistlib
import re
import sqlite3
import subprocess
import sys
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
APP = "Codex Usage.app"
IDENTIFIER = "com.local.CodexUsage"
LABEL = IDENTIFIER + ".Watcher"
SOURCE = ROOT / "target/release/bundle/macos" / APP
TARGET = Path("/Applications") / APP
DATA = Path.home() / "Library/Application Support/Codex Usage"
MAIN = "Contents/MacOS/Codex Usage"
HELPER = "Contents/MacOS/CodexUsageWatcher"
AGENT = f"Contents/Library/LaunchAgents/{LABEL}.plist"
REGISTER = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def digest(file):
    with file.open("rb") as source:
        sha = hashlib.sha256()
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            sha.update(chunk)
        return sha.hexdigest()


def info(bundle):
    require(bundle.is_dir() and not bundle.is_symlink(), f"应用路径无效 {bundle}")
    metadata = plistlib.loads((bundle / "Contents/Info.plist").read_bytes())
    require(metadata["CFBundleIdentifier"] == IDENTIFIER, "应用标识不符，停止操作")
    return metadata


def validate(bundle):
    metadata = info(bundle)
    subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", bundle], check=True)
    config = json.loads((ROOT / "src-tauri/tauri.macos.conf.json").read_text())
    build = config["bundle"]["macOS"]["bundleVersion"]
    version = json.loads((ROOT / "package.json").read_text())["version"]
    require(metadata["CFBundleVersion"] == build, "构建号与仓库不一致")
    require(metadata["CFBundleShortVersionString"] == version, "版本号与仓库不一致")
    agent = plistlib.loads((bundle / AGENT).read_bytes())
    require(agent["Label"] == LABEL and agent["BundleProgram"] == HELPER, "后台助手配置不符")
    require(os.access(bundle / MAIN, os.X_OK) and os.access(bundle / HELPER, os.X_OK), "主程序或助手不可执行")
    hashes = {name: digest(bundle / name) for name in [MAIN, HELPER, AGENT]}
    print(bundle, version, f"build {build}", "shasum", hashes[MAIN], flush=True)
    return hashes


def backup_databases(directory):
    count = 0
    for source in [DATA / "usage.sqlite", *(DATA / "device-sync").glob("*.sqlite")]:
        if not source.exists():
            continue
        require(source.is_file() and not source.is_symlink(), "数据库路径无效")
        dest = directory / source.relative_to(DATA)
        dest.parent.mkdir(parents=True, exist_ok=True)
        with contextlib.closing(sqlite3.connect(source.as_uri() + "?mode=ro", uri=True)) as live, \
                contextlib.closing(sqlite3.connect(dest)) as backup:
            live.backup(backup)
            require(backup.execute("PRAGMA quick_check").fetchall() == [("ok",)], "备份完整性检查失败")
        count += 1
    print("已校验的 SQLite 备份数量", count, flush=True)


def processes():
    result = subprocess.run(["/usr/bin/pgrep", "-x", "Codex Usage"], capture_output=True, text=True)
    require(result.returncode in (0, 1), "无法核实主程序是否运行")
    return result.stdout.split()


def install():
    expected = validate(SOURCE)
    require(not processes(), "请先正常退出 Codex Usage，保持 Codex 桌面应用运行")
    prior = TARGET.exists()
    require(not TARGET.is_symlink(), "拒绝替换符号链接")
    if prior:
        old_build = int(info(TARGET)["CFBundleVersion"])
        require(int(info(SOURCE)["CFBundleVersion"]) > old_build, "请递增 macOS 构建号并重新构建")
    directory = ROOT / "DerivedData/Install-Backups" / datetime.now().strftime("%Y%m%d-%H%M%S")
    directory.mkdir(mode=0o700, parents=True)
    print("备份位置", directory, flush=True)
    backup_databases(directory)
    require(not processes(), "备份期间应用已重新启动，停止安装")
    if prior:
        TARGET.rename(directory / APP)
    try:
        subprocess.run(["/usr/bin/ditto", SOURCE, TARGET], check=True)
        require(validate(TARGET) == expected, "主程序、助手或登录配置与构建产物不一致")
        subprocess.run([REGISTER, "-f", TARGET], check=True)
    except BaseException:
        if TARGET.exists():
            (directory / "rejected").mkdir()
            TARGET.rename(directory / "rejected" / APP)
        if prior:
            (directory / APP).rename(TARGET)
            subprocess.run([REGISTER, "-f", TARGET], check=False)
        raise
    print("已安装并注册。请从启动台点击图标后执行 verify。")


def launcher():
    location = Path(output("/usr/bin/getconf", "DARWIN_USER_DIR")) / "com.apple.dock.launchpad/db/db"
    require(location.is_file(), "当前系统没有可读的启动台数据库")
    with contextlib.closing(sqlite3.connect(location.as_uri() + "?mode=ro", uri=True)) as db:
        rows = db.execute("SELECT bookmark FROM apps WHERE bundleid = ?", [IDENTIFIER]).fetchall()
    require(len(rows) == 1 and rows[0][0], f"启动台入口数量异常 {len(rows)}")
    # 只读解析本应用的书签，避免重置整个启动台或改动其他应用布局。
    subprocess.run(["/usr/bin/swift", "-e", r'''
import AppKit
var stale = false
let bookmark = FileHandle.standardInput.readDataToEndOfFile()
let target = URL(fileURLWithPath: "/Applications/Codex Usage.app").resolvingSymlinksInPath()
let resolved = try URL(resolvingBookmarkData: bookmark, options: [.withoutUI, .withoutMounting],
                       relativeTo: nil, bookmarkDataIsStale: &stale)
let registered = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.local.CodexUsage")
print("Launchpad", resolved.path, "stale", stale, "LaunchServices", registered?.path ?? "missing")
guard !stale && resolved.resolvingSymlinksInPath().path == target.path &&
    registered?.resolvingSymlinksInPath().path == target.path else { exit(1) }
'''], input=rows[0][0], check=True)


def executable_path(pid):
    # launchd 为内嵌助手提供相对的 BundleProgram，ps 的 comm 不一定是绝对路径。
    buffer = ctypes.create_string_buffer(4096)
    libproc = ctypes.CDLL("/usr/lib/libproc.dylib")
    require(libproc.proc_pidpath(int(pid), buffer, len(buffer)) > 0, f"无法读取进程 {pid} 的可执行文件")
    return Path(os.fsdecode(buffer.value))


def verify():
    expected = validate(SOURCE)
    require(validate(TARGET) == expected, "安装内容与构建产物不一致")
    pids = processes()
    require(len(pids) == 1, "需要恰好一个正在运行的 Codex Usage")
    running = executable_path(pids[0])
    require(running == TARGET / MAIN and digest(running) == expected[MAIN], "运行的主程序不是新版本")
    print("主程序", pids[0], running, flush=True)
    result = subprocess.run(["/bin/launchctl", "print", f"gui/{os.getuid()}/{LABEL}"],
                            text=True, capture_output=True)
    pid = re.search(r"(?m)^\s*pid = (\d+)$", result.stdout)
    if not pid and "EX_CONFIG" in result.stdout:
        raise SystemExit("LaunchAgent 启动失败（EX_CONFIG），请按 AGENTS.md 检查本应用的注册和签名")
    require(result.returncode == 0 and pid and re.search(r"(?m)^\s*state = running$", result.stdout),
            "LaunchAgent 未运行，请确认后台运行授权")
    helper = executable_path(pid[1])
    require(helper == TARGET / HELPER and digest(helper) == expected[HELPER], "助手路径或内容不符")
    print("后台助手", pid[1], helper, flush=True)
    launcher()


def build():
    subprocess.run(["rtk", "npm", "ci"], cwd=ROOT, check=True)
    subprocess.run(["rtk", "proxy", "env", "APPLE_SIGNING_IDENTITY=-", "npm", "run", "tauri",
                    "--", "build", "--ci", "--bundles", "app", "--", "--locked"], cwd=ROOT, check=True)
    validate(SOURCE)


if __name__ == "__main__":
    require(sys.platform == "darwin", "仅支持 macOS")
    commands = {"build": build, "inspect": lambda: validate(SOURCE), "install": install,
                "launcher": launcher, "verify": verify}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=commands)
    commands[parser.parse_args().action]()
