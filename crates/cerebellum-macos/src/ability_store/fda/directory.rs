use std::ffi::{CStr, CString, OsString};
use std::fs::File;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;

/// A directory reached from the home descriptor without following symlinks.
#[derive(Debug)]
pub struct StoreDirectory {
    fd: OwnedFd,
    path: PathBuf,
}

impl StoreDirectory {
    /// Open the real user's passwd home. Prefix symlinks above this anchor
    /// are permitted; its absolute path is read back from the opened descriptor.
    pub fn home() -> io::Result<Self> {
        Self::open_anchor(&passwd_home()?)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn fixture_home(path: &Path) -> io::Result<Self> {
        Self::open_anchor(path)
    }

    fn open_anchor(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let name = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: name is a C string and open returns a new descriptor on success.
        let fd = owned(unsafe { libc::open(name.as_ptr(), dir_flags()) })?;
        let mut path = [0; libc::MAXPATHLEN as usize];
        // SAFETY: F_GETPATH writes at most MAXPATHLEN bytes to this buffer.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let end = path.iter().position(|&b| b == 0).ok_or_else(invalid_path)?;
        let path = PathBuf::from(OsString::from_vec(path[..end].to_vec()));
        if !path.is_absolute() {
            return Err(invalid_path());
        }
        Ok(Self { fd, path })
    }

    pub fn open_directory(&self, relative: &Path) -> io::Result<Self> {
        let mut next = None;
        for component in components(relative) {
            let parent = next.as_ref().unwrap_or(&self.fd);
            next = Some(open_at(parent, &component?, dir_flags())?);
        }
        Ok(Self {
            fd: next.ok_or_else(invalid_path)?,
            path: self.path.join(relative),
        })
    }

    /// Open a regular file, including its parent traversal, read-only and no-follow.
    pub fn open_file(&self, relative: &Path) -> io::Result<File> {
        let (parent, name) = self.parent_and_name(relative)?;
        open_regular(parent.as_ref().unwrap_or(self), name)
    }

    /// Entry names only, without following them or assigning meaning to them.
    pub fn entries(&self) -> io::Result<Vec<OsString>> {
        // A new open, rather than dup, gives this enumeration its own offset.
        let fd = open_at(&self.fd, c".", dir_flags())?;
        // SAFETY: fd is an open directory; fdopendir takes ownership on success.
        let dir = unsafe { libc::fdopendir(fd.as_raw_fd()) };
        if dir.is_null() {
            return Err(io::Error::last_os_error());
        }
        std::mem::forget(fd);
        let dir = DirectoryStream(dir);
        let mut names = Vec::new();
        loop {
            // SAFETY: errno is thread-local and dir owns the open stream. A
            // returned entry is valid until the next readdir on that stream.
            unsafe {
                *libc::__error() = 0;
                let entry = libc::readdir(dir.0);
                if entry.is_null() {
                    return if *libc::__error() == 0 {
                        Ok(names)
                    } else {
                        Err(io::Error::last_os_error())
                    };
                }
                let name = CStr::from_ptr((*entry).d_name.as_ptr()).to_bytes();
                if !matches!(name, b"." | b"..") {
                    names.push(OsString::from_vec(name.to_vec()));
                }
            }
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn parent_and_name<'a>(
        &self,
        relative: &'a Path,
    ) -> io::Result<(Option<Self>, &'a Path)> {
        for component in components(relative) {
            component?;
        }
        let name = relative.file_name().ok_or_else(invalid_path)?;
        let parent = relative
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| self.open_directory(path))
            .transpose()?;
        Ok((parent, Path::new(name)))
    }
}

struct DirectoryStream(*mut libc::DIR);

impl Drop for DirectoryStream {
    fn drop(&mut self) {
        // SAFETY: the stream is owned here and is closed only once.
        unsafe { libc::closedir(self.0) };
    }
}

fn passwd_home() -> io::Result<PathBuf> {
    let mut buffer = vec![0; 1024];
    loop {
        let mut passwd = MaybeUninit::<libc::passwd>::uninit();
        let mut result = ptr::null_mut();
        // SAFETY: passwd, result and buffer are writable for the supplied sizes.
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                passwd.as_mut_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        match status {
            libc::ERANGE if buffer.len() < 1024 * 1024 => buffer.resize(buffer.len() * 2, 0),
            0 if !result.is_null() => {
                // SAFETY: success with non-null result initializes passwd and
                // its strings within buffer, which is still alive.
                let home = unsafe { passwd.assume_init() }.pw_dir;
                if home.is_null() {
                    return Err(invalid_path());
                }
                let home = unsafe { CStr::from_ptr(home) };
                return Ok(PathBuf::from(OsString::from_vec(home.to_bytes().to_vec())));
            }
            0 => return Err(io::Error::from(io::ErrorKind::NotFound)),
            status => return Err(io::Error::from_raw_os_error(status)),
        }
    }
}

fn components(relative: &Path) -> impl Iterator<Item = io::Result<CString>> + '_ {
    relative
        .as_os_str()
        .as_bytes()
        .split(|&b| b == b'/')
        .map(|part| {
            if matches!(part, b"" | b"." | b"..") {
                Err(invalid_path())
            } else {
                Ok(CString::new(part)?)
            }
        })
}

fn invalid_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "expected a relative store path",
    )
}

fn dir_flags() -> libc::c_int {
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW
}

fn open_at(parent: &OwnedFd, name: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: parent is an open directory, name is a C string and no mode is needed.
    owned(unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) })
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: these callers pass only the new descriptor returned by open/openat.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

pub(super) fn open_regular(parent: &StoreDirectory, name: &Path) -> io::Result<File> {
    let name = CString::new(name.as_os_str().as_bytes())?;
    // O_NONBLOCK prevents a swapped-in FIFO from blocking before fstat.
    let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let file = File::from(open_at(&parent.fd, &name, flags)?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular store file",
        ));
    }
    Ok(file)
}
