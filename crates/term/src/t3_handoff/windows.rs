use super::*;
pub(super) use loupe_core::telemetry::windows_files::trusted_chain;

pub(super) fn validate_batch(cmd: &Command) -> Result<(), String> {
    // Rust Command::arg documents the cmd.exe exception. npm and the desktop
    // launcher also forward %* to another command. Restrict both parsing passes.
    // https://doc.rust-lang.org/std/process/struct.Command.html#method.arg
    let safe = |s: &std::ffi::OsStr| {
        s.to_str().is_some_and(|s| {
            s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" _-.:/\\=".contains(&c))
        })
    };
    // The script's own path reaches cmd.exe inside the double quotes std puts around it
    // (`cmd.exe /e:ON /v:OFF /d /c ""<script>" <args>"`), where `& | < > ^ ( )` and spaces are
    // literal and `!` is inert with delayed expansion off. Only `%` (expansion) and `"`
    // (ending the quotes) are not. So a profile folder with `~` (8.3 short names such as
    // `RUNNER~1`), parentheses or non-ASCII letters still works.
    let safe_program = |s: &std::ffi::OsStr| {
        s.to_str()
            .is_some_and(|s| !s.chars().any(|c| c == '%' || c == '"' || c.is_control()))
    };
    if !safe_program(cmd.get_program()) || !cmd.get_args().all(safe) {
        return Err("t3.cmd cannot safely forward these arguments; use a trusted t3.exe".into());
    }
    Ok(())
}

pub(super) fn find_t3_binary() -> Result<ValidatedBinary, String> {
    // DesktopCliShim.ts installs baseDir/bin/t3.cmd; npm puts its
    // shim on PATH. Only these two executable formats have launch rules.

    let ext = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD".into());
    let env = loupe_core::product::Environment::current();
    let base = loupe_core::product::data_folder(
        env.t3code_home.as_deref(),
        env.home.as_deref(),
        std::env::current_dir().ok().as_deref(),
        loupe_core::product::PLATFORM_HOME_RULES,
    );
    find_in(std::env::var_os("PATH").as_deref(), &ext, &base)
}

fn find_in(
    path_env: Option<&std::ffi::OsStr>,
    ext: &str,
    base: &Path,
) -> Result<ValidatedBinary, String> {
    for dir in path_env
        .into_iter()
        .flat_map(std::env::split_paths)
        .chain([base.join("bin")])
    {
        for suffix in ext
            .split(';')
            .filter(|x| x.eq_ignore_ascii_case(".exe") || x.eq_ignore_ascii_case(".cmd"))
        {
            let path = dir.join(format!("t3{suffix}"));
            if let Some(guards) = trusted_chain(&path, true) {
                return Ok(ValidatedBinary {
                    path,
                    _guards: guards,
                });
            }
        }
    }
    Err("t3 CLI not found in trusted PATH directories or T3's bin folder".into())
}

// Suspend before assigning the job so even a fast cmd shim cannot start a
// descendant outside cancellation/timeout handling. Successful commands can
// still start a long-lived T3 service; the job is terminated only on failure.
pub(super) fn spawn_in_job(
    cmd: &mut Command,
) -> io::Result<(std::process::Child, std::os::windows::io::OwnedHandle)> {
    use std::os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
    };
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut child = cmd
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            .spawn()?;
        let resume = || {
            if AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) == 0 {
                return Err(io::Error::last_os_error());
            }
            // Rust < 1.100 lacks ChildExt::main_thread_handle. The suspended
            // process has exactly one thread and its process handle pins its ID.
            let raw = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if raw == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let snapshot = OwnedHandle::from_raw_handle(raw);
            let mut entry = THREADENTRY32 {
                dwSize: size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut ok = Thread32First(snapshot.as_raw_handle(), &mut entry);
            while ok != 0 {
                if entry.th32OwnerProcessID == child.id() {
                    let raw = OpenThread(THREAD_SUSPEND_RESUME, false as i32, entry.th32ThreadID);
                    if raw.is_null() {
                        return Err(io::Error::last_os_error());
                    }
                    let thread = OwnedHandle::from_raw_handle(raw);
                    if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                        return Err(io::Error::last_os_error());
                    }
                    return Ok(());
                }
                ok = Thread32Next(snapshot.as_raw_handle(), &mut entry);
            }
            Err(io::Error::last_os_error())
        };
        if let Err(err) = resume() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        Ok((child, job))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_recorder() {
        if std::env::var_os("LOUPE_TEST_ARGV_RECORDER").is_some() {
            println!(
                "RECORDED {}",
                serde_json::to_string(&std::env::args().skip(1).collect::<Vec<_>>()).unwrap()
            );
        }
    }

    #[test]
    fn handoff_preserves_native_arguments_and_refuses_ambiguous_batch_arguments() {
        // `~`, a space, parentheses and a non-ASCII letter, as in real profile and short paths.
        let root = std::env::temp_dir().join(format!("loupe-handoff~1 José ({})", std::process::id()));
        fs::create_dir(&root).unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let exe = bin.join("t3.exe");
        let batch = bin.join("t3.cmd");
        fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        fs::write(&batch, "@echo off\r\n\"%~dp0t3.exe\" %*\r\n").unwrap();
        let recorder = "t3_handoff::windows::tests::argv_recorder";
        for (path, argument) in [
            (&exe, "spaces \"quotes\" % ^ &"),
            (&batch, "two words"),
            (&batch, "% ^ & \""),
        ] {
            let validated = if path == &exe {
                find_in(Some(bin.as_os_str()), ".exe;.cmd", &root)
            } else {
                // The desktop fallback must work with no PATH entry.
                find_in(None, ".cmd;.exe", &root)
            }
            .expect("trusted scratch install");
            assert_eq!(&validated.path, path);
            let args = ["--exact", recorder, "--nocapture", "--skip", argument];
            let mut cmd = Command::new(&validated.path);
            cmd.args(args).env("LOUPE_TEST_ARGV_RECORDER", "1");
            let result = run_bounded_command(
                cmd,
                Some(&validated),
                vec![],
                CLI_TIMEOUT,
                &AtomicBool::new(false),
            );
            if path == &batch && argument.contains('%') {
                assert!(result.err().unwrap().contains("cannot safely forward"));
            } else {
                let output = result.unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success(),
                    "{stdout} {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(
                    stdout.contains(&serde_json::to_string(&args).unwrap()),
                    "{stdout}"
                );
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
}
