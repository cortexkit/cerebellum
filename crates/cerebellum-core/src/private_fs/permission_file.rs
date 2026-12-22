//! Read permission records only from locations other accounts cannot change.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[cfg(unix)]
#[path = "permission_file/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "permission_file/windows.rs"]
mod platform;

/// A path whose ownership or write access could not be established safely.
#[derive(Debug)]
pub struct Untrusted(PathBuf);

impl Untrusted {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl std::fmt::Display for Untrusted {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "saved permissions are not safe to use: {}",
            self.0.display()
        )
    }
}

impl std::error::Error for Untrusted {}

fn untrusted(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, Untrusted(path.to_owned()))
}

/// The entry that failed the ownership or write-access check, if any.
pub fn untrusted_entry(error: &io::Error) -> Option<&Path> {
    error
        .get_ref()?
        .downcast_ref::<Untrusted>()
        .map(Untrusted::path)
}

/// Read from the same handle used to check the file. `root` is the highest
/// module-owned directory, not the machine's data home or drive root.
pub fn read(root: &Path, path: &Path) -> io::Result<Vec<u8>> {
    let mut file = open(root, path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Check a permission file without reading its contents. A missing file is
/// fine, but an existing directory on the way to it must still be trusted.
pub fn check(root: &Path, path: &Path) -> io::Result<()> {
    match open(root, path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Return a checked handle; never follow a link at the file or at any of the
/// checked directories. The handle still refers to the checked object if the
/// owner publishes a replacement immediately after this call.
#[cfg(any(unix, windows))]
pub fn open(root: &Path, path: &Path) -> io::Result<File> {
    use std::path::Component;

    let relative = path.strip_prefix(root).map_err(|_| untrusted(path))?;
    let mut components = relative.components().peekable();
    if components.peek().is_none() {
        return Err(untrusted(path));
    }
    let mut current = root.to_path_buf();
    let mut directories = Vec::new();
    let mut subject = platform::Subject::new();
    #[cfg(windows)]
    super::reject_reparse_components(root).map_err(|_| untrusted(root))?;
    let file = loop {
        let directory = components.peek().is_some();
        let file = match platform::open(&current, directory) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => break Err(error),
            Err(_) => return Err(untrusted(&current)),
        };
        if !subject
            .trusts(&file, directory)
            .map_err(|_| untrusted(&current))?
        {
            return Err(untrusted(&current));
        }
        if !directory {
            break Ok(file);
        }
        directories.push((current.clone(), file));
        let Some(Component::Normal(name)) = components.next() else {
            return Err(untrusted(path));
        };
        current.push(name);
    };
    // Check names from the leaf back to the root. A handle's owner and mode
    // alone say nothing about whether an intervening path was swapped while
    // the handles were being opened.
    if let Ok(file) = &file {
        confirm(&current, file)?;
    }
    for (name, directory) in directories.iter().rev() {
        confirm(name, directory)?;
    }
    file
}

#[cfg(any(unix, windows))]
fn confirm(path: &Path, file: &File) -> io::Result<()> {
    match platform::names(path, file) {
        Ok(true) => Ok(()),
        _ => Err(untrusted(path)),
    }
}

#[cfg(not(any(unix, windows)))]
pub fn open(_root: &Path, path: &Path) -> io::Result<File> {
    Err(untrusted(path))
}

#[cfg(all(test, unix))]
mod tests;
