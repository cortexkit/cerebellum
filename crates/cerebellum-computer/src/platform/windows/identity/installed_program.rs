//! Whether a running program is a file of a folder that Windows protects.
//!
//! Windows lets any program be started under an installed package's identity,
//! and a drive letter can be redirected by the account that uses it. So only
//! kernel names, of the form `\Device\HarddiskVolumeN\...`, are compared here:
//!
//! - the *start name* Windows recorded when it created the process, which
//!   neither a rename nor a redirected drive letter changes later;
//! - the *final name* of the file found by opening the start name;
//! - the *final name* of the protected folder, opened through the machine-wide
//!   drive letters.
//!
//! The start name alone could spell the same file differently, and the opened
//! file alone could be a link put there after the start. The two must agree.
//!
//! This file has no dependencies: the tests and the desk probe of the
//! `cerebellum-windows` crate, which can't depend on this one, compile it
//! directly.

/// A single name in a path. An empty or dotted name, a stream (`a.exe:b`) or
/// another separator would let two spellings name different files.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | ':' | '\u{FFFD}'))
}

/// `path` as the plain drive path of a folder, `X:\...`, without a trailing
/// separator. A UNC share, a device or `\\?\` form, a drive's root and a
/// relative path are no install folder, so they give nothing.
pub fn plain_drive_folder(path: &str) -> Option<&str> {
    let folder = path.strip_suffix('\\').unwrap_or(path);
    let [drive, b':', b'\\', ..] = folder.as_bytes() else {
        return None;
    };
    (drive.is_ascii_alphabetic() && folder[3..].split('\\').all(plain_name)).then_some(folder)
}

/// Whether `native` is a path below the root of a local volume,
/// `\Device\HarddiskVolumeN\...`. Checked before the name is opened, so a
/// program on a network share is never looked up there.
pub fn on_local_volume(native: &str) -> bool {
    native
        .strip_prefix(r"\Device\HarddiskVolume")
        .and_then(|rest| rest.split_once('\\'))
        .is_some_and(|(number, rest)| {
            !number.is_empty()
                && number.bytes().all(|byte| byte.is_ascii_digit())
                && rest.split('\\').all(plain_name)
        })
}

/// The kernel names of one running program and of the folder it should be in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProgramNames {
    /// The name recorded when the process started.
    pub start: String,
    /// The final name of the file opened by `start`.
    pub program: String,
    /// The final name of the protected folder.
    pub folder: String,
    /// Whether the program's file is on a local disk without removable media.
    pub fixed_volume: bool,
}

impl ProgramNames {
    /// The program's path below the folder, when all names agree byte for
    /// byte. Another spelling of the same file, an 8.3 name or a different
    /// letter case, refuses: that costs a refusal, never a wrong program.
    ///
    /// Another computer can change every file on a stick or a memory card, whatever
    /// this one allows, so a program there isn't in a protected folder.
    pub fn path_below_folder(&self) -> Option<&str> {
        if self.start != self.program || !on_local_volume(&self.start) || !self.fixed_volume {
            return None;
        }
        self.start
            .strip_prefix(&self.folder)?
            .strip_prefix('\\')
            .filter(|below| on_local_volume(&self.folder) && !below.is_empty())
    }

    /// Whether the program is the file `name` directly in the folder. Windows
    /// starts its own programs with paths such as `C:\WINDOWS\system32\...`,
    /// so the letter case of the start name is ignored, for ASCII only. The
    /// final names must still match exactly, and an 8.3 start name refuses.
    pub fn is_file_in_folder(&self, name: &str) -> bool {
        on_local_volume(&self.start)
            && on_local_volume(&self.folder)
            && self
                .program
                .strip_prefix(&self.folder)
                .and_then(|below| below.strip_prefix('\\'))
                == Some(name)
            && self.start.eq_ignore_ascii_case(&self.program)
    }
}
