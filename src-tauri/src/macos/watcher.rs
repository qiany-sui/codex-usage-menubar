use std::process::{self, Command};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::{NSDate, NSRunLoop, NSString};

use super::bundle::{USAGE_BUNDLE_ID, app_bundle};
use crate::companion::{Action, CodexPresence};

const CODEX_BUNDLE_ID: &str = "com.openai.codex";
const POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Relaunch {
    pending: bool,
    stopping: Vec<i32>,
}

impl Relaunch {
    fn should_launch(&mut self, codex_running: bool, usage: &[i32]) -> bool {
        // 仅等待我们刚通知退出的旧实例。用户新开的实例或手动关闭都不应再触发拉起。
        if !self.pending || !codex_running {
            return false;
        }
        if usage.iter().any(|pid| self.stopping.contains(pid)) {
            return false;
        }
        self.pending = false;
        self.stopping.clear();
        usage.is_empty()
    }
}

pub fn watch() -> Result<()> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let bundle = app_bundle(&executable).context("locate Codex Usage app bundle")?;
    let codex_id = NSString::from_str(CODEX_BUNDLE_ID);
    let usage_id = NSString::from_str(USAGE_BUNDLE_ID);
    let run_loop = NSRunLoop::currentRunLoop();
    let own_pid = process::id() as i32;
    let mut presence = CodexPresence::default();
    let mut relaunch = Relaunch::default();

    loop {
        let next_poll = Instant::now() + POLL_INTERVAL;
        autoreleasepool(|_| {
            let codex: Vec<_> =
                NSRunningApplication::runningApplicationsWithBundleIdentifier(&codex_id)
                    .iter()
                    .filter(|app| !app.isTerminated())
                    .map(|app| app.processIdentifier())
                    .collect();
            let running = !codex.is_empty();
            let action = presence.update(codex, Instant::now());
            if action.is_none() && !relaunch.pending {
                return;
            }
            let usage = NSRunningApplication::runningApplicationsWithBundleIdentifier(&usage_id);
            let usage = usage.iter().filter(|app| {
                app.processIdentifier() != own_pid
                    && !app.isTerminated()
                    && app
                        .bundleURL()
                        .and_then(|url| url.to_file_path())
                        .and_then(|path| path.canonicalize().ok())
                        .as_deref()
                        == Some(bundle)
            });
            match action {
                Some(Action::Terminate) => {
                    relaunch = Relaunch::default();
                    for app in usage {
                        if app.terminate() {
                            relaunch.stopping.push(app.processIdentifier());
                        } else {
                            eprintln!("Codex Usage rejected the terminate request");
                        }
                    }
                    return;
                }
                Some(Action::Launch) => relaunch.pending = true,
                None => (),
            }
            let pids: Vec<_> = usage.map(|app| app.processIdentifier()).collect();
            if relaunch.should_launch(running, &pids) {
                match Command::new("/usr/bin/open")
                    .args(["-g", "-a"])
                    .arg(bundle)
                    .args(["--args", "--companion"])
                    .status()
                {
                    Ok(status) if status.success() => (),
                    Ok(status) => eprintln!("Could not launch Codex Usage: {status}"),
                    Err(error) => eprintln!("Could not launch Codex Usage: {error}"),
                }
            }
        });

        // AppKit refreshes its running-application state between main run-loop turns.
        autoreleasepool(|_| {
            let remaining = next_poll.saturating_duration_since(Instant::now());
            run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(
                remaining.as_secs_f64(),
            ));
        });
        std::thread::sleep(next_poll.saturating_duration_since(Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::Relaunch;

    #[test]
    fn rapid_restart_waits_for_old_exit_and_only_launches_once() {
        let mut launch = Relaunch {
            pending: true,
            stopping: vec![42],
        };
        assert!(!launch.should_launch(true, &[42]));
        assert!(!launch.should_launch(false, &[]));
        assert!(launch.should_launch(true, &[]));
        assert!(!launch.should_launch(true, &[]));
        launch.pending = true;
        assert!(!launch.should_launch(true, &[43]));
        assert!(!launch.should_launch(true, &[]));
    }
}
