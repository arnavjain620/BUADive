//! Keeps `llama-server` from outliving the app. A left-over copy holds hundreds of megabytes.
use std::path::Path;

/// Call with the process id after a start. macOS ends an app that is quit from the Dock without
/// returning from its event loop, so the normal shutdown does not run.
#[cfg(target_os = "macos")]
pub(crate) fn stop_at_exit(pid: Option<u32>) {
    use std::sync::{Mutex, Once};
    static RUNNING: Mutex<Vec<i32>> = Mutex::new(Vec::new());
    static REGISTER: Once = Once::new();
    const SIGTERM: i32 = 15;
    unsafe extern "C" {
        fn atexit(callback: extern "C" fn()) -> i32;
        fn kill(pid: i32, signal: i32) -> i32;
    }
    extern "C" fn stop() {
        if let Ok(pids) = RUNNING.try_lock() {
            for pid in pids.iter() {
                unsafe { kill(*pid, SIGTERM) };
            }
        }
    }
    let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 1) else { return };
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).push(pid);
    REGISTER.call_once(|| unsafe { atexit(stop); });
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn stop_at_exit(_pid: Option<u32>) {}

/// Ends servers of an app that crashed or was forced to quit.
pub(crate) async fn stop_left_over(exe: &Path, model: &Path) {
    if !cfg!(target_os = "macos") { return; }
    let Ok(list) = tokio::process::Command::new("/bin/ps").args(["-axwwo", "pid=,ppid=,command="]).output().await
        else { return };
    let pids = left_over(&String::from_utf8_lossy(&list.stdout), exe, model);
    if !pids.is_empty() {
        tracing::info!("Stopping {} left-over local model server(s)", pids.len());
        let _ = tokio::process::Command::new("/bin/kill").args(pids).status().await;
    }
}

/// Servers started by this app for this model, whose parent is gone. A running app's server has that
/// app as its parent.
fn left_over(list: &str, exe: &Path, model: &Path) -> Vec<String> {
    let ours = format!("{} -m {} --host 127.0.0.1 --port ", exe.display(), model.display());
    list.lines().filter_map(|line| {
        let (pid, rest) = line.trim_start().split_once(' ')?;
        let (parent, command) = rest.trim_start().split_once(' ')?;
        (parent == "1" && command.trim_start().starts_with(&ours)).then(|| pid.to_owned())
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_apps_servers_without_a_parent_are_left_over() {
        let list = "\
  931   794 /opt/bin/llama-server -m /Users/me/Library/Application Support/BUA/m.gguf --host 127.0.0.1 --port 1 --ctx-size 4096
  951     1 /opt/bin/llama-server -m /Users/me/Library/Application Support/BUA/m.gguf --host 127.0.0.1 --port 2 --ctx-size 4096
  952     1 /opt/bin/llama-server -m /Users/me/other.gguf --host 127.0.0.1 --port 3
  953     1 /opt/bin/llama-server -m /Users/me/Library/Application Support/BUA/m.gguf --host 0.0.0.0 --port 4
  954     1 grep /opt/bin/llama-server -m /Users/me/Library/Application Support/BUA/m.gguf --host 127.0.0.1 --port 2
";
        let model = Path::new("/Users/me/Library/Application Support/BUA/m.gguf");
        assert_eq!(left_over(list, Path::new("/opt/bin/llama-server"), model), ["951"]);
        assert!(left_over("", Path::new("/opt/bin/llama-server"), model).is_empty());
    }
}
