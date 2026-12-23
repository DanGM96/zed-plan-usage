//! Finding and starting the CLIs.

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// A command for `program`. On Windows it starts without a console window:
/// the server has no console, so each CLI it starts would otherwise open
/// one. Rust runs `.cmd` and `.bat` files through `cmd.exe` on its own.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Finds `name` on `PATH`, as a shell would. A name with a directory in it is
/// checked as given. On Windows, names without an extension are tried with
/// each extension in `PATHEXT`, so npm's `codex.cmd` shims are found.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.components().count() > 1 || path.is_absolute() {
        return candidates(path).into_iter().find(|p| is_executable(p));
    }
    let dirs = std::env::var_os("PATH")?;
    std::env::split_paths(&dirs)
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| candidates(&dir.join(name)))
        .find(|p| is_executable(p))
}

fn candidates(path: &Path) -> Vec<PathBuf> {
    if !cfg!(windows) || path.extension().is_some() {
        return vec![path.to_path_buf()];
    }
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    pathext
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(|ext| {
            let mut name = path.as_os_str().to_owned();
            name.push(ext.to_ascii_lowercase());
            PathBuf::from(name)
        })
        .collect()
}

/// Runs `command` to completion and returns its stdout, killing it after
/// `timeout`. Errors include the exit status and the start of stderr.
pub fn run(command: &mut Command, timeout: Duration) -> Result<String, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("can't start {program}: {err}"))?;

    // Drain both pipes on threads so a chatty child can't block on a full pipe.
    fn drain(pipe: Option<impl Read + Send + 'static>) -> Option<JoinHandle<String>> {
        pipe.map(|mut pipe| {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                String::from_utf8_lossy(&bytes).into_owned()
            })
        })
    }
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let collect = |handle: Option<JoinHandle<String>>| handle.and_then(|h| h.join().ok()).unwrap_or_default();

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(collect(stdout)),
            Ok(Some(status)) => {
                let stderr: String = collect(stderr).trim().chars().take(300).collect();
                return Err(format!("{program} exited with {status}: {stderr}"));
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} timed out after {}s", timeout.as_secs_f32()));
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(err) => return Err(err.to_string()),
        }
    }
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_programs_on_path() {
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        assert!(which(shell).is_some());
        assert!(which("plan-usage-test-no-such-program").is_none());
        let found = which(shell).unwrap();
        assert_eq!(which(found.to_str().unwrap()), Some(found));
    }

    /// A shell command: `sh -c` on Unix, `cmd /C` on Windows.
    fn shell(script: &str) -> Command {
        if cfg!(windows) {
            let mut command = command("cmd");
            command.args(["/C", script]);
            command
        } else {
            let mut command = command("sh");
            command.args(["-c", script]);
            command
        }
    }

    #[test]
    fn run_reports_output_and_failures() {
        let short = Duration::from_millis(1500);
        assert_eq!(run(&mut shell("echo hello"), short).unwrap().trim(), "hello");

        let err = run(&mut shell("echo not signed in 1>&2 && exit 3"), short).unwrap_err();
        assert!(err.contains("exit") && err.contains('3') && err.contains("not signed in"), "{err}");

        let hang = if cfg!(windows) { "ping -n 6 127.0.0.1 >NUL" } else { "sleep 5" };
        let err = run(&mut shell(hang), Duration::from_millis(300)).unwrap_err();
        assert!(err.contains("timed out"), "{err}");

        let err = run(&mut command("plan-usage-test-no-such-program"), short).unwrap_err();
        assert!(err.contains("can't start"), "{err}");
    }
}
