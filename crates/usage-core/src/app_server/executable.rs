use std::env;
use std::path::{Path, PathBuf};

pub(super) fn absolute_path(value: impl AsRef<Path>) -> Option<PathBuf> {
    let path = value.as_ref();
    path.is_absolute().then(|| path.to_path_buf())
}

fn path_directories() -> Vec<PathBuf> {
    env::var_os("PATH")
        .iter()
        .flat_map(env::split_paths)
        .filter(|path| path.is_absolute())
        .collect()
}

#[cfg(unix)]
pub(super) fn find_executable() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let explicit = env::var_os("CODEX_CLI_PATH").and_then(absolute_path);
    let path = path_directories()
        .into_iter()
        .map(|directory| directory.join("codex"));
    let standalone = env::var_os("HOME")
        .and_then(absolute_path)
        .map(|home| home.join(".local/bin/codex"));
    let well_known = [
        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
        "/Applications/ChatGPT.app/Contents/Resources/codex",
        "/Applications/Codex.app/Contents/Resources/codex",
        "/opt/homebrew/bin/codex",
        "/usr/local/bin/codex",
    ]
    .into_iter()
    .map(PathBuf::from);
    explicit
        .into_iter()
        .chain(path)
        .chain(standalone)
        .chain(well_known)
        .find(|path| {
            path.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

#[cfg(windows)]
pub(super) fn find_executable() -> Option<PathBuf> {
    let explicit = env::var_os("CODEX_CLI_PATH").and_then(absolute_path);
    if let Some(executable) = explicit.filter(|path| is_windows_executable(path)) {
        return Some(executable);
    }
    let npm = env::var_os("APPDATA")
        .and_then(absolute_path)
        .map(|path| path.join("npm"));
    path_directories()
        .into_iter()
        .chain(npm)
        .find_map(|directory| windows_executable_in(&directory))
        .or_else(|| {
            env::var_os("LOCALAPPDATA")
                .and_then(absolute_path)
                .and_then(|path| windows_desktop_executable(&path))
        })
}

#[cfg(any(windows, test))]
pub(super) fn windows_desktop_executable(local_data: &Path) -> Option<PathBuf> {
    let standalone = local_data.join("Programs/OpenAI/Codex/bin/codex.exe");
    if is_windows_executable(&standalone) {
        return Some(standalone);
    }
    // 桌面版按内容哈希缓存 CLI，目录名不反映版本顺序。
    std::fs::read_dir(local_data.join("OpenAI/Codex/bin"))
        .ok()?
        .filter_map(|entry| {
            let executable = entry.ok()?.path().join("codex.exe");
            let metadata = executable.metadata().ok()?;
            metadata
                .is_file()
                .then(|| (metadata.modified().ok(), executable))
        })
        .max()
        .map(|(_, executable)| executable)
}

#[cfg(any(windows, test))]
pub(super) fn windows_executable_in(directory: &Path) -> Option<PathBuf> {
    let package = directory.join("node_modules/@openai/codex");
    let alias = "node_modules/@openai/codex-win32-x64";
    let vendor_roots = [package.join(alias), directory.join(alias), package];
    let native = vendor_roots.into_iter().flat_map(|root| {
        let vendor = root.join("vendor/x86_64-pc-windows-msvc");
        [vendor.join("bin/codex.exe"), vendor.join("codex/codex.exe")]
    });
    std::iter::once(directory.join("codex.exe"))
        .chain(native)
        .find(|path| is_windows_executable(path))
}

#[cfg(any(windows, test))]
fn is_windows_executable(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        && path.is_file()
}
