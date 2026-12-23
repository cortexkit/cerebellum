//! For desk builds of a helper, which a person starts from a terminal.

/// Move this process into a process group of its own. A terminal sends Ctrl-C
/// to every process of the group in front, so a helper that stays there ends
/// together with the program that started it, before that program can clean up.
pub fn start_own_process_group() -> std::io::Result<()> {
    // SAFETY: the call takes no pointers. Two zeros name the calling process.
    if unsafe { libc::setpgid(0, 0) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
