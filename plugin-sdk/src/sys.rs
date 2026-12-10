//! Audited OS FFI shim isolating plugin stdio IPC and grandchild lifetimes.
//!
//! Every `unsafe` block in `timbre-provider-sdk` is confined to this module.
//! Calling [`claim_ipc`] once at startup duplicates inherited `stdin`/`stdout`
//! into private non-inheritable [`IpcPipes`], redirects process `stdout` onto
//! `stderr` so third-party writes cannot corrupt binary framing, and arms
//! OS-level grandchild cleanup for [`spawn_child`].

use std::fs::File;
use std::io::{self, Write};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};

static IPC_CLAIMED: AtomicBool = AtomicBool::new(false);

/// Private owned OS handles for the framed `timbre-provider-v1` stdio stream.
#[derive(Debug)]
pub struct IpcPipes {
    /// Duplicated private handle reading host-to-plugin frames.
    pub reader: File,
    /// Duplicated private handle writing plugin-to-host frames.
    pub writer: File,
}

/// Claim private IPC handles from process `stdin`/`stdout`, redirect OS
/// `stdout` onto `stderr`, and initialize grandchild process cleanup.
///
/// Must be called once at the beginning of `main` before any library or logging
/// code writes to `stdout`.
///
/// # Errors
/// Returns an error if [`claim_ipc`] was already called in this process or if
/// OS handle duplication or job setup fails.
pub fn claim_ipc() -> io::Result<IpcPipes> {
    if IPC_CLAIMED.swap(true, Ordering::AcqRel) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "IPC pipes were already claimed",
        ));
    }
    let _ = io::stdout().flush();
    match imp::claim_ipc_impl() {
        Ok(pipes) => Ok(pipes),
        Err(err) => {
            IPC_CLAIMED.store(false, Ordering::Release);
            Err(err)
        }
    }
}

/// Spawn a grandchild process (such as `yt-dlp` or `ffmpeg`) bound to this
/// plugin's process lifetime cleanup scope.
///
/// On Windows, the child runs inside the plugin's `KILL_ON_JOB_CLOSE` Job
/// Object. On Linux, the child receives `SIGKILL` via `PR_SET_PDEATHSIG` when
/// the spawning thread exits (callers should keep the spawning thread alive
/// until the child finishes). On other Unix targets, children share the
/// plugin's process group.
///
/// # Errors
/// Propagates any `Command::spawn` or OS job-assignment failure.
pub fn spawn_child(cmd: &mut Command) -> io::Result<Child> {
    imp::spawn_child_impl(cmd)
}

#[cfg(windows)]
mod imp {
    use super::IpcPipes;
    use core::ffi::c_int;
    use std::fs::File;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::{Child, Command};
    use std::ptr;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, GetLastError,
        HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    #[expect(unsafe_code, reason = "redirect CRT fd 1 onto fd 2 via UCRT _dup2")]
    unsafe extern "C" {
        fn _dup2(fd1: c_int, fd2: c_int) -> c_int;
    }

    struct JobState {
        handle: HANDLE,
        assign_children: bool,
    }

    // SAFETY: Win32 Job Object handles are process-global kernel objects safe
    // to reference from any thread while kept open until process exit.
    #[expect(unsafe_code, reason = "Win32 Job Object handle is thread-safe")]
    unsafe impl Send for JobState {}
    #[expect(unsafe_code, reason = "Win32 Job Object handle is thread-safe")]
    unsafe impl Sync for JobState {}

    static JOB: OnceLock<JobState> = OnceLock::new();

    fn is_valid(h: HANDLE) -> bool {
        !h.is_null() && h != INVALID_HANDLE_VALUE
    }

    fn dup_private(src: HANDLE) -> io::Result<File> {
        let mut dup: HANDLE = ptr::null_mut();
        // SAFETY: `src` was checked valid, `dup` is a valid out-pointer, and
        // `bInheritHandle = 0` prevents grandchildren from inheriting IPC pipes.
        #[expect(
            unsafe_code,
            reason = "Win32 DuplicateHandle creates private IPC handle"
        )]
        let owned = unsafe {
            let proc = GetCurrentProcess();
            if DuplicateHandle(proc, src, proc, &raw mut dup, 0, 0, DUPLICATE_SAME_ACCESS) == 0
                || !is_valid(dup)
            {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(dup)
        };
        Ok(File::from(owned))
    }

    fn init_job_object() -> io::Result<()> {
        if JOB.get().is_some() {
            return Ok(());
        }
        let info_len = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
            .map_err(|_| io::Error::other("job info size overflow"))?;

        // SAFETY: creates a private non-inheritable Job Object, configures
        // `KILL_ON_JOB_CLOSE`, and binds the current process (or falls back to
        // binding spawned children on restricted parent jobs).
        #[expect(
            unsafe_code,
            reason = "Win32 Job Object ensures grandchildren die with plugin"
        )]
        let state = unsafe {
            let job = CreateJobObjectW(ptr::null(), ptr::null());
            if !is_valid(job) {
                return Err(io::Error::last_os_error());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set_ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                info_len,
            );
            if set_ok == 0 {
                let err = io::Error::last_os_error();
                CloseHandle(job);
                return Err(err);
            }
            let assign_children = if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
                let code = GetLastError();
                if code == ERROR_ACCESS_DENIED {
                    true
                } else {
                    CloseHandle(job);
                    return Err(io::Error::from_raw_os_error(
                        i32::try_from(code).unwrap_or(0),
                    ));
                }
            } else {
                false
            };
            JobState {
                handle: job,
                assign_children,
            }
        };

        if let Err(unused) = JOB.set(state) {
            #[expect(unsafe_code, reason = "close duplicate Job Object handle")]
            unsafe {
                CloseHandle(unused.handle);
            }
        }
        Ok(())
    }

    pub(super) fn claim_ipc_impl() -> io::Result<IpcPipes> {
        #[expect(unsafe_code, reason = "fetch inherited Win32 standard stdio handles")]
        let (raw_stdin, raw_stdout, raw_stderr) = unsafe {
            (
                GetStdHandle(STD_INPUT_HANDLE),
                GetStdHandle(STD_OUTPUT_HANDLE),
                GetStdHandle(STD_ERROR_HANDLE),
            )
        };
        if !is_valid(raw_stdin) || !is_valid(raw_stdout) || !is_valid(raw_stderr) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "missing standard stdio handle",
            ));
        }

        let reader = dup_private(raw_stdin)?;
        let writer = dup_private(raw_stdout)?;

        // SAFETY: clearing inheritability on `raw_stdin` and redirecting CRT
        // fd 1 + Win32 `STD_OUTPUT_HANDLE` onto stderr keeps IPC pipes isolated.
        #[expect(
            unsafe_code,
            reason = "clear stdin inherit flag and redirect stdout onto stderr"
        )]
        unsafe {
            let _ = SetHandleInformation(raw_stdin, HANDLE_FLAG_INHERIT, 0);
            let _ = _dup2(2, 1);
            let cur_stdout = GetStdHandle(STD_OUTPUT_HANDLE);
            if cur_stdout == raw_stdout || !is_valid(cur_stdout) {
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, raw_stderr);
            }
        }

        init_job_object()?;
        Ok(IpcPipes { reader, writer })
    }

    pub(super) fn spawn_child_impl(cmd: &mut Command) -> io::Result<Child> {
        let child = cmd.spawn()?;
        if let Some(job) = JOB.get()
            && job.assign_children
        {
            let child_handle = child.as_raw_handle();
            #[expect(unsafe_code, reason = "assign grandchild to plugin Job Object")]
            unsafe {
                let _ = AssignProcessToJobObject(job.handle, child_handle);
            }
        }
        Ok(child)
    }
}

#[cfg(unix)]
mod imp {
    use super::IpcPipes;
    use std::fs::File;
    use std::io;
    use std::os::fd::{FromRawFd, OwnedFd};
    #[cfg(target_os = "linux")]
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    fn dup_cloexec(fd: libc::c_int) -> io::Result<File> {
        #[expect(unsafe_code, reason = "duplicate stdio fd with FD_CLOEXEC above fd 2")]
        let owned = unsafe {
            let dup_fd = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
            if dup_fd < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(dup_fd)
        };
        Ok(File::from(owned))
    }

    fn dup2_retry(src: libc::c_int, dst: libc::c_int) -> io::Result<()> {
        loop {
            #[expect(unsafe_code, reason = "redirect stdio file descriptor via POSIX dup2")]
            let rc = unsafe { libc::dup2(src, dst) };
            if rc >= 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    pub(super) fn claim_ipc_impl() -> io::Result<IpcPipes> {
        let reader = dup_cloexec(libc::STDIN_FILENO)?;
        let writer = dup_cloexec(libc::STDOUT_FILENO)?;
        dup2_retry(libc::STDERR_FILENO, libc::STDOUT_FILENO)?;

        // Point fd 0 at /dev/null so libraries or grandchildren cannot steal IPC bytes.
        #[expect(
            unsafe_code,
            reason = "redirect fd 0 to /dev/null and arm process group"
        )]
        unsafe {
            let devnull = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
            if devnull >= 0 {
                let _ = dup2_retry(devnull, libc::STDIN_FILENO);
                libc::close(devnull);
            }
            #[cfg(not(target_os = "linux"))]
            let _ = libc::setpgid(0, 0);
        }
        Ok(IpcPipes { reader, writer })
    }

    pub(super) fn spawn_child_impl(cmd: &mut Command) -> io::Result<Child> {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: closure runs only async-signal-safe syscalls between fork and exec.
            #[expect(unsafe_code, reason = "arm Linux PR_SET_PDEATHSIG in grandchild")]
            unsafe {
                let parent_pid = libc::getpid();
                cmd.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != parent_pid {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
        }
        cmd.spawn()
    }
}
