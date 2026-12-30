//! Uncached snapshots and replacements of the two private Mail files.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use cerebellum_core::format_floor::{self, FloorError, FORMAT_FLOOR_FILE};

use super::limits_file::{self, FileState};

#[cfg(unix)]
type Id = (u64, u64);
#[cfg(windows)]
type Id = cerebellum_windows::FileIdentity;

#[cfg(unix)]
fn id(file: &File) -> io::Result<Id> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn id(file: &File) -> io::Result<Id> {
    cerebellum_windows::file_identity(file)
}

fn link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(unix)]
    metadata.is_symlink()
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Identity {
    id: Id,
    pub(super) bytes: Arc<[u8]>,
}

pub(super) struct Entry {
    pub(super) identity: Identity,
    _handle: Option<File>,
}

impl Entry {
    fn read(mut file: File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        if link(&metadata) || !metadata.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Self {
            identity: Identity {
                id: id(&file)?,
                bytes: bytes.into(),
            },
            _handle: Some(file),
        })
    }
}

pub(super) struct Tree {
    path: PathBuf,
    #[cfg(windows)]
    windows_path: PathBuf,
    _handle: File,
    id: Id,
}

impl Tree {
    fn open(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        let handle = {
            use rustix::fs::{open, Mode, OFlags};
            File::from(open(
                path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?)
        };
        #[cfg(windows)]
        let windows_path = resolve_ancestors(path);
        #[cfg(windows)]
        let handle = open_windows(&windows_path, true, true)?;
        let metadata = handle.metadata()?;
        if link(&metadata) || !metadata.is_dir() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            path: path.to_owned(),
            #[cfg(windows)]
            windows_path,
            id: id(&handle)?,
            _handle: handle,
        })
    }

    pub(super) fn ensure(path: &Path) -> io::Result<Self> {
        match Self::open(path) {
            Ok(tree) => Ok(tree),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                #[cfg(windows)]
                let resolved = resolve_ancestors(path);
                #[cfg(windows)]
                let path = &resolved;
                cerebellum_core::private_fs::create_dir_all_durable(path)?;
                Self::open(path)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        self.id == other.id
    }

    #[cfg(windows)]
    fn pin_path(&self) -> io::Result<File> {
        let pin = open_windows(&self.windows_path, true, false)?;
        let metadata = pin.metadata()?;
        if link(&metadata) || !metadata.is_dir() || id(&pin)? != self.id {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(pin)
    }

    fn open_entry(&self, name: &str) -> io::Result<File> {
        #[cfg(unix)]
        {
            use rustix::fs::{openat, Mode, OFlags};
            Ok(File::from(openat(
                &self._handle,
                name,
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?))
        }
        #[cfg(windows)]
        {
            let _pin = self.pin_path()?;
            open_windows(&self.windows_path.join(name), false, true)
        }
    }

    pub(super) fn read(&self, kind: Kind) -> io::Result<Option<Entry>> {
        match self.open_entry(kind.name()) {
            Ok(file) => Entry::read(file).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        self._handle.sync_all()?;
        // The write-through replacement is the durable step on Windows.
        Ok(())
    }

    pub(super) fn recheck(&self) -> io::Result<()> {
        if self.same(&Self::open(&self.path)?) {
            Ok(())
        } else {
            Err(io::ErrorKind::InvalidData.into())
        }
    }
}

#[cfg(windows)]
fn resolve_ancestors(path: &Path) -> PathBuf {
    path.ancestors()
        .skip(1)
        .find_map(|ancestor| {
            let canonical = fs::canonicalize(ancestor).ok()?;
            Some(canonical.join(path.strip_prefix(ancestor).ok()?))
        })
        .unwrap_or_else(|| path.to_owned())
}

#[cfg(windows)]
fn open_windows(path: &Path, directory: bool, share_delete: bool) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let flags = OPEN_REPARSE_POINT | if directory { BACKUP_SEMANTICS } else { 0 };
    fs::OpenOptions::new()
        .read(true)
        .share_mode(if share_delete { 7 } else { 3 })
        .custom_flags(flags)
        .open(path)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Tree,
    Floor,
    Limits,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Floor => FORMAT_FLOOR_FILE,
            Self::Limits => limits_file::FILE,
            Self::Tree => unreachable!("the Mail tree is not a file"),
        }
    }
}

#[derive(PartialEq, Eq)]
pub(super) enum Floor {
    Missing,
    Valid,
    Damaged,
    Newer,
}

pub(super) struct Snapshot {
    pub(super) tree: Option<Tree>,
    pub(super) broken_tree: bool,
    pub(super) floor: Option<Entry>,
    pub(super) limits: Option<Entry>,
    pub(super) floor_state: Floor,
    pub(super) limits_state: FileState,
}

impl Snapshot {
    pub(super) fn read(path: &Path) -> Self {
        let tree = Tree::open(path);
        if let Ok(tree) = tree {
            let floor = tree.read(Kind::Floor);
            let limits = tree.read(Kind::Limits);
            if tree.recheck().is_ok() {
                let floor_state = match &floor {
                    Ok(Some(file)) => match format_floor::decode_mail_restriction_floor(
                        &path.join(FORMAT_FLOOR_FILE),
                        &file.identity.bytes,
                    ) {
                        Ok(Some(_)) => Floor::Valid,
                        Ok(None) => Floor::Missing,
                        Err(FloorError::NewerWriter { .. }) => Floor::Newer,
                        Err(_) => Floor::Damaged,
                    },
                    Ok(None) => Floor::Missing,
                    Err(_) => Floor::Damaged,
                };
                let limits_state = match &limits {
                    Ok(Some(file)) => limits_file::decode(&file.identity.bytes),
                    Ok(None) => FileState::Absent,
                    Err(_) => FileState::Damaged,
                };
                return Self {
                    tree: Some(tree),
                    broken_tree: false,
                    floor: floor.ok().flatten(),
                    limits: limits.ok().flatten(),
                    floor_state,
                    limits_state,
                };
            }
            return Self::empty(true);
        }
        Self::empty(tree.is_err_and(|error| error.kind() != io::ErrorKind::NotFound))
    }

    fn empty(broken_tree: bool) -> Self {
        Self {
            tree: None,
            broken_tree,
            floor: None,
            limits: None,
            floor_state: Floor::Missing,
            limits_state: FileState::Absent,
        }
    }

    pub(super) fn same_tree(&self, other: &Self) -> bool {
        match (&self.tree, &other.tree) {
            (None, None) => self.broken_tree == other.broken_tree,
            (Some(a), Some(b)) => a.same(b),
            _ => false,
        }
    }

    pub(super) fn identity(&self, kind: Kind) -> Option<&Identity> {
        self.entry(kind).as_ref().map(|file| &file.identity)
    }

    pub(super) fn entry(&self, kind: Kind) -> &Option<Entry> {
        match kind {
            Kind::Floor => &self.floor,
            Kind::Limits => &self.limits,
            Kind::Tree => unreachable!("the Mail tree is not a file"),
        }
    }

    #[cfg(windows)]
    pub(super) fn take_handle(&mut self, kind: Kind) -> Option<File> {
        match kind {
            Kind::Floor => self.floor.as_mut(),
            Kind::Limits => self.limits.as_mut(),
            Kind::Tree => unreachable!("the Mail tree is not a file"),
        }?
        ._handle
        .take()
    }
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub(super) struct Prepared<'a> {
    tree: &'a Tree,
    temporary: String,
    kind: Kind,
    pub(super) identity: Identity,
    installed: bool,
}

impl<'a> Prepared<'a> {
    pub(super) fn new(tree: &'a Tree, kind: Kind, bytes: Vec<u8>) -> io::Result<Self> {
        let temporary = format!(
            ".{}.{}.{}.tmp",
            kind.name(),
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        );
        tree.recheck()?;
        #[cfg(unix)]
        let mut file = {
            use rustix::fs::{openat, Mode, OFlags};
            File::from(openat(
                &tree._handle,
                temporary.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )?)
        };
        #[cfg(windows)]
        let mut file = {
            let _pin = tree.pin_path()?;
            cerebellum_core::private_fs::create_new_file(&tree.windows_path.join(&temporary))?
        };
        let result = (|| {
            file.write_all(&bytes)?;
            file.sync_all()?;
            id(&file)
        })();
        drop(file);
        match result {
            Ok(id) => Ok(Self {
                tree,
                temporary,
                kind,
                identity: Identity {
                    id,
                    bytes: bytes.into(),
                },
                installed: false,
            }),
            Err(error) => {
                remove_temp(tree, &temporary);
                Err(error)
            }
        }
    }

    pub(super) fn install(mut self, previous: Option<&Identity>) -> io::Result<()> {
        self.tree.recheck()?;
        let actual = self.tree.read(self.kind)?;
        if actual.as_ref().map(|file| &file.identity) != previous {
            return Err(io::ErrorKind::InvalidData.into());
        }
        drop(actual);
        #[cfg(unix)]
        rustix::fs::renameat(
            &self.tree._handle,
            self.temporary.as_str(),
            &self.tree._handle,
            self.kind.name(),
        )?;
        #[cfg(windows)]
        {
            let _pin = self.tree.pin_path()?;
            let path = &self.tree.windows_path;
            cerebellum_windows::profile_fs::rename_write_through(
                &path.join(&self.temporary),
                &path.join(self.kind.name()),
                true,
            )?;
        }
        self.installed = true;
        Ok(())
    }
}

fn remove_temp(tree: &Tree, name: &str) {
    #[cfg(unix)]
    let _ = rustix::fs::unlinkat(&tree._handle, name, rustix::fs::AtFlags::empty());
    #[cfg(windows)]
    if let Ok(_pin) = tree.pin_path() {
        let _ = fs::remove_file(tree.windows_path.join(name));
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        if !self.installed {
            remove_temp(self.tree, &self.temporary);
        }
    }
}
