//! Find out what's running in a pane via the PTY master and the process table (Unix-like; on Windows everything returns None and features degrade accordingly).

use std::path::PathBuf;

/// A copy of the PTY master, used to query the tty's state (same pty as the one held by the alacritty IO thread)
pub struct PtyProbe {
    #[cfg(unix)]
    fd: std::fs::File,
}

impl PtyProbe {
    #[cfg(unix)]
    pub fn new(file: &std::fs::File) -> Option<PtyProbe> {
        file.try_clone().ok().map(|fd| PtyProbe { fd })
    }

    /// The tty is in raw mode (ICANON off) = the foreground program reads keys itself, i.e. an interactive full-screen program (claude, vim, less).
    /// Ordinary commands like `sleep 4` run with ICANON on (zsh restores canonical mode before exec).
    /// Note that zle is also raw at the prompt, so only ask this while "a command is running".
    pub fn is_raw_mode(&self) -> Option<bool> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let mut attrs: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(self.fd.as_raw_fd(), &mut attrs) } != 0 {
                return None;
            }
            Some(attrs.c_lflag & libc::ICANON == 0)
        }
        #[cfg(not(unix))]
        None
    }

    /// The pid of the PTY's foreground process group (the program currently holding the keyboard)
    pub fn foreground_pid(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let pgid = unsafe { libc::tcgetpgrp(self.fd.as_raw_fd()) };
            (pgid > 0).then_some(pgid as u32)
        }
        #[cfg(not(unix))]
        None
    }

    /// Returns its working directory when the foreground is Claude Code, otherwise None.
    /// Decides by the executable **path** rather than the process name: the native installer execs `~/.local/share/claude/versions/<version>`,
    /// so the process name is just a version number and only the path contains "claude". An npm install execs node, which can't be recognized.
    pub fn claude_working_directory(&self) -> Option<PathBuf> {
        let pid = self.foreground_pid()?;
        let exe = executable_path(pid)?;
        if !exe.to_string_lossy().to_lowercase().contains("claude") {
            return None;
        }
        process_cwd(pid)
    }
}

#[cfg(target_os = "linux")]
pub fn process_cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(target_os = "linux")]
pub fn executable_path(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(target_os = "macos")]
pub fn process_cwd(pid: u32) -> Option<PathBuf> {
    use std::ffi::CStr;
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    let n = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            &mut info as *mut _ as *mut libc::c_void,
            size,
        )
    };
    if n != size {
        return None;
    }
    let path = unsafe { CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr() as *const libc::c_char) };
    Some(PathBuf::from(path.to_string_lossy().into_owned()))
}

#[cfg(target_os = "macos")]
pub fn executable_path(pid: u32) -> Option<PathBuf> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe {
        libc::proc_pidpath(pid as libc::c_int, buf.as_mut_ptr() as *mut libc::c_void, buf.len() as u32)
    };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(PathBuf::from(String::from_utf8_lossy(&buf).into_owned()))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_cwd(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn executable_path(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn inspects_own_process() {
        let pid = std::process::id();
        assert_eq!(process_cwd(pid), std::env::current_dir().ok());
        let exe = executable_path(pid).unwrap();
        assert_eq!(exe.canonicalize().ok(), std::env::current_exe().unwrap().canonicalize().ok());
    }
}
