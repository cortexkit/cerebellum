//! The file side of an export: a private folder for another program to write
//! one picture into, the check of what it left there, and a complete copy
//! under a temporary name in Pictures › Alfonso.
//!
//! Nothing here knows which program wrote the picture. Any program of the
//! same account can reach the private folder, so its content is untrusted:
//! the picture is opened once, and everything after that uses the open file.
//!
//! The caller passes in the person's home and temporary folders, and closures
//! that decide whether the export may still go on.

#![cfg(unix)]
#![cfg_attr(
    not(test),
    allow(dead_code, reason = "the export command doesn't call this module yet")
)]

use std::{
    ffi::{OsStr, OsString},
    fs::{File, Metadata},
    io::{self, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{FileExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

use rustix::{
    fs::{fstat, mkdirat, open, openat, statat, unlinkat, AtFlags, Dir, FileType, Mode, OFlags},
    io::Errno,
};

const PRIVATE_FOLDER_PREFIX: &str = "alfonso-photoshop-export-";
const STAGING_PREFIX: &str = ".photoshop-export-";
const STAGING_SUFFIX: &str = ".partial";

/// The largest picture that is accepted: 200 MiB.
const MAX_BYTES: u64 = 200 * 1024 * 1024;
const COPY_BLOCK: usize = 256 * 1024;

/// How many markers are read in search of a JPEG's size. A segment holds up
/// to 64 KiB, so every accepted file made of full segments fits, while a file
/// made of millions of tiny ones is refused quickly.
const MAX_JPEG_MARKERS: usize = 4096;

const FOLDER: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PictureKind {
    Png,
    Jpeg,
}

impl PictureKind {
    fn file_name(self) -> &'static str {
        match self {
            Self::Png => "export.png",
            Self::Jpeg => "export.jpg",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FileRefusal {
    /// The private folder holds several entries, or a folder.
    SeveralFiles,
    TooLarge,
    /// Anything else that is wrong with the private folder or the picture.
    Invalid,
    /// A folder or file of our own couldn't be opened, made or written.
    NotSaved,
}

impl FileRefusal {
    pub(super) const fn code(self) -> &'static str {
        match self {
            Self::SeveralFiles => "export_several_files",
            Self::TooLarge => "export_too_large",
            Self::Invalid => "export_invalid",
            Self::NotSaved => "picture_not_saved",
        }
    }
}

fn invalid<E>(_: E) -> FileRefusal {
    FileRefusal::Invalid
}

fn not_saved<E>(_: E) -> FileRefusal {
    FileRefusal::NotSaved
}

/// What the finished copy's own header and length say.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Picture {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bytes: u64,
}

/// A new, empty folder for exactly one picture. Dropping it leaves the folder
/// in place, because the other program may still be writing into it.
pub(super) struct PrivateFolder {
    parent: File,
    name: String,
    folder: File,
    target: PathBuf,
    kind: PictureKind,
}

impl PrivateFolder {
    pub(super) fn create(temporary: &Path, kind: PictureKind) -> Result<Self, FileRefusal> {
        let parent = open_base(temporary)?;
        let name = format!("{PRIVATE_FOLDER_PREFIX}{}", random_hex()?);
        mkdirat(&parent, &name, Mode::RWXU).map_err(not_saved)?;
        let folder = open_folder(&parent, &name).map_err(invalid)?;
        let target = temporary.join(&name).join(kind.file_name());
        let created = Self {
            parent,
            name,
            folder,
            target,
            kind,
        };
        created.check()?;
        if !entries(&created.folder, 1).map_err(invalid)?.is_empty() {
            return Err(FileRefusal::Invalid);
        }
        Ok(created)
    }

    /// The full path the other program is asked to write.
    pub(super) fn target(&self) -> &Path {
        &self.target
    }

    /// Check what the other program left and open its picture. Keep the folder
    /// until the copy is done: removing the picture's name changes the times
    /// that the copy compares.
    pub(super) fn take(&self) -> Result<ExportedPicture, FileRefusal> {
        self.check()?;
        // Two are enough to know that there are several.
        let found = entries(&self.folder, 2).map_err(invalid)?;
        let entry = match found.as_slice() {
            [] => return Err(FileRefusal::Invalid),
            [entry] => entry,
            _ => return Err(FileRefusal::SeveralFiles),
        };
        // Looked at by name first, so that a pipe or a device is never opened.
        let named = statat(&self.folder, entry, AtFlags::SYMLINK_NOFOLLOW).map_err(invalid)?;
        match FileType::from_raw_mode(named.st_mode) {
            FileType::Directory => return Err(FileRefusal::SeveralFiles),
            FileType::RegularFile => {}
            _ => return Err(FileRefusal::Invalid),
        }
        if u64::try_from(named.st_size).map_err(invalid)? > MAX_BYTES {
            return Err(FileRefusal::TooLarge);
        }
        if entry != self.kind.file_name() {
            return Err(FileRefusal::Invalid);
        }
        // The entry can change after that look. This open follows no link and
        // doesn't wait for a pipe's other end, and the checks are repeated on
        // the file it returns.
        let file = File::from(
            openat(
                &self.folder,
                entry,
                OFlags::RDONLY
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::NOCTTY
                    | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(invalid)?,
        );
        let opened = file.metadata().map_err(invalid)?;
        check_exported(&opened, person())?;
        // The finished copy is what counts and is checked again. Looking here
        // too keeps a file that never was a picture from creating anything in
        // Pictures.
        picture_size(&file, opened.len(), self.kind).ok_or(FileRefusal::Invalid)?;
        Ok(ExportedPicture {
            file,
            opened,
            kind: self.kind,
        })
    }

    /// The name still leads to this folder, and only the person can use it.
    fn check(&self) -> Result<(), FileRefusal> {
        let named = open_folder(&self.parent, &self.name)
            .and_then(|folder| folder.metadata())
            .map_err(invalid)?;
        let held = self.folder.metadata().map_err(invalid)?;
        let ours = (named.dev(), named.ino()) == (held.dev(), held.ino())
            && is_own_folder(&held, person())
            && held.mode() & 0o777 == 0o700;
        ours.then_some(()).ok_or(FileRefusal::Invalid)
    }
}

/// The picture the other program wrote, open since it passed the check.
pub(super) struct ExportedPicture {
    file: File,
    opened: Metadata,
    kind: PictureKind,
}

impl ExportedPicture {
    /// Copy the picture to a temporary name in Pictures › Alfonso.
    ///
    /// `before_pictures` runs once, before anything in Pictures is opened,
    /// created or written. `before_block` runs before each block of the copy.
    /// If either refuses, or anything fails, no file is left in Alfonso.
    pub(super) fn stage<E: From<FileRefusal>>(
        self,
        home: &Path,
        before_pictures: impl FnOnce() -> Result<(), E>,
        before_block: impl FnMut() -> Result<(), E>,
    ) -> Result<StagedPicture, E> {
        before_pictures()?;
        let staging = StagingFile::create(open_alfonso(home)?)?;
        self.copy(&staging.file, before_block)?;
        staging.file.sync_all().map_err(not_saved)?;
        let bytes = staging.file.metadata().map_err(not_saved)?.len();
        if bytes != self.opened.len() {
            return Err(FileRefusal::Invalid.into());
        }
        let (width, height) =
            picture_size(&staging.file, bytes, self.kind).ok_or(FileRefusal::Invalid)?;
        Ok(StagedPicture {
            staging,
            picture: Picture {
                width,
                height,
                bytes,
            },
        })
    }

    fn copy<E: From<FileRefusal>>(
        &self,
        target: &File,
        mut before_block: impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        let mut block = vec![0; COPY_BLOCK];
        let mut copied = 0_u64;
        loop {
            before_block()?;
            // One byte past the limit is enough to know that the file grew.
            let room = (MAX_BYTES + 1 - copied).min(COPY_BLOCK as u64) as usize;
            let read = match self.file.read_at(&mut block[..room], copied) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(FileRefusal::Invalid.into()),
            };
            copied += read as u64;
            if copied > MAX_BYTES {
                return Err(FileRefusal::TooLarge.into());
            }
            write_block(target, &block[..read]).map_err(not_saved)?;
        }
        let now = self.file.metadata().map_err(invalid)?;
        if now.len() > MAX_BYTES {
            return Err(FileRefusal::TooLarge.into());
        }
        let change_time = |file: &Metadata| (file.ctime(), file.ctime_nsec());
        if copied != self.opened.len()
            || now.len() != self.opened.len()
            || change_time(&now) != change_time(&self.opened)
        {
            return Err(FileRefusal::Invalid.into());
        }
        Ok(())
    }
}

/// A complete, synced and checked picture in Pictures › Alfonso that still has
/// its temporary name. Dropping it removes the file.
pub(super) struct StagedPicture {
    staging: StagingFile,
    picture: Picture,
}

impl StagedPicture {
    pub(super) fn picture(&self) -> Picture {
        self.picture
    }
}

/// A file of ours under a temporary name. Dropping it removes the name, but
/// only while the name still leads to this file.
struct StagingFile {
    folder: File,
    name: String,
    file: File,
}

impl StagingFile {
    fn create(folder: File) -> Result<Self, FileRefusal> {
        let name = format!("{STAGING_PREFIX}{}{STAGING_SUFFIX}", random_hex()?);
        let file = openat(
            &folder,
            &name,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(not_saved)?
        .into();
        Ok(Self { folder, name, file })
    }

    fn name_is_ours(&self) -> bool {
        let named = statat(&self.folder, &self.name, AtFlags::SYMLINK_NOFOLLOW);
        match (named, fstat(&self.file)) {
            (Ok(named), Ok(held)) => (named.st_dev, named.st_ino) == (held.st_dev, held.st_ino),
            _ => false,
        }
    }
}

impl Drop for StagingFile {
    fn drop(&mut self) {
        if self.name_is_ours() {
            let _ = unlinkat(&self.folder, &self.name, AtFlags::empty());
        }
    }
}

fn person() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn random_hex() -> Result<String, FileRefusal> {
    let mut random = [0; 16];
    getrandom::getrandom(&mut random).map_err(not_saved)?;
    Ok(format!("{:032x}", u128::from_be_bytes(random)))
}

/// Open the person's home or temporary folder. The system names these, so a
/// link on the way to them is followed. Everything below is opened from the
/// returned handle without following links.
fn open_base(path: &Path) -> Result<File, FileRefusal> {
    if !path.is_absolute() {
        return Err(FileRefusal::NotSaved);
    }
    Ok(open(path, FOLDER, Mode::empty()).map_err(not_saved)?.into())
}

fn open_folder(parent: &File, name: &str) -> io::Result<File> {
    Ok(openat(parent, name, FOLDER | OFlags::NOFOLLOW, Mode::empty())?.into())
}

fn is_own_folder(folder: &Metadata, person: u32) -> bool {
    folder.is_dir() && folder.uid() == person
}

fn own_folder(folder: File) -> Result<File, FileRefusal> {
    let metadata = folder.metadata().map_err(not_saved)?;
    is_own_folder(&metadata, person())
        .then_some(folder)
        .ok_or(FileRefusal::NotSaved)
}

/// Open Pictures › Alfonso, creating only `Alfonso`.
fn open_alfonso(home: &Path) -> Result<File, FileRefusal> {
    let home = open_base(home)?;
    let pictures = own_folder(open_folder(&home, "Pictures").map_err(not_saved)?)?;
    let mut alfonso = open_folder(&pictures, "Alfonso");
    if matches!(&alfonso, Err(error) if error.kind() == io::ErrorKind::NotFound) {
        match mkdirat(&pictures, "Alfonso", Mode::RWXU) {
            // Another program may have created it since the look above.
            Ok(()) | Err(Errno::EXIST) => {}
            Err(_) => return Err(FileRefusal::NotSaved),
        }
        alfonso = open_folder(&pictures, "Alfonso");
    }
    own_folder(alfonso.map_err(not_saved)?)
}

/// At most `limit` names in the folder.
fn entries(folder: &File, limit: usize) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(folder)? {
        let entry = entry?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes());
        if name == "." || name == ".." {
            continue;
        }
        names.push(OsString::from_vec(name.as_bytes().to_vec()));
        if names.len() == limit {
            break;
        }
    }
    Ok(names)
}

fn check_exported(file: &Metadata, person: u32) -> Result<(), FileRefusal> {
    if file.is_dir() {
        return Err(FileRefusal::SeveralFiles);
    }
    if file.is_file() && file.len() > MAX_BYTES {
        return Err(FileRefusal::TooLarge);
    }
    if !file.is_file() || file.uid() != person || file.nlink() != 1 || file.len() == 0 {
        return Err(FileRefusal::Invalid);
    }
    Ok(())
}

fn write_block(mut target: &File, block: &[u8]) -> io::Result<()> {
    #[cfg(test)]
    tests::fill_disk(target, block)?;
    target.write_all(block)
}

/// Width and height from the header, both above 0. The picture itself isn't
/// decoded.
fn picture_size(file: &File, bytes: u64, kind: PictureKind) -> Option<(u32, u32)> {
    let (width, height) = match kind {
        PictureKind::Png => png_size(file),
        PictureKind::Jpeg => jpeg_size(file, bytes),
    }?;
    (width > 0 && height > 0).then_some((width, height))
}

fn png_size(file: &File) -> Option<(u32, u32)> {
    // The signature and the whole first chunk, which must be the header: 8
    // bytes, then length, type, 13 bytes of data and checksum.
    let mut header = [0; 8 + 4 + 4 + 13 + 4];
    file.read_exact_at(&mut header, 0).ok()?;
    // `png::Decoder` hands out the size before it has read the checksum, so
    // the whole chunk goes through the streaming decoder first.
    let mut decoder = png::StreamingDecoder::new();
    let mut rest = header.as_slice();
    while !rest.is_empty() {
        let (used, _) = decoder.update(rest, &mut Vec::new()).ok()?;
        rest = &rest[used..];
    }
    let info = decoder.info()?;
    Some((info.width, info.height))
}

fn jpeg_size(file: &File, bytes: u64) -> Option<(u32, u32)> {
    let mut start = [0; 2];
    file.read_exact_at(&mut start, 0).ok()?;
    if start != [0xff, 0xd8] {
        return None;
    }
    let mut at = 2_u64;
    for _ in 0..MAX_JPEG_MARKERS {
        let mut head = [0; 4];
        file.read_exact_at(&mut head, at).ok()?;
        let [0xff, marker, high, low] = head else {
            return None;
        };
        let length = u16::from_be_bytes([high, low]);
        match marker {
            // A marker may be padded with more of its first byte.
            0xff => at += 1,
            // The frame header. 0xc4, 0xc8 and 0xcc lie in its range but mean
            // something else.
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                // Sample precision, height, width and number of colour parts.
                let mut frame = [0; 6];
                file.read_exact_at(&mut frame, at + 4).ok()?;
                let [_, h1, h2, w1, w2, parts] = frame;
                let whole = parts > 0
                    && length == 8 + 3 * u16::from(parts)
                    && at + 2 + u64::from(length) <= bytes;
                return whole.then_some((
                    u16::from_be_bytes([w1, w2]).into(),
                    u16::from_be_bytes([h1, h2]).into(),
                ));
            }
            // Picture data, the end, or a marker without a length. None of
            // them can come before the frame header.
            0x00 | 0x01 | 0xd0..=0xda => return None,
            _ if length < 2 => return None,
            _ => at += 2 + u64::from(length),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        fs,
        os::unix::fs::{symlink, PermissionsExt},
        time::Duration,
    };

    thread_local! {
        /// How many more bytes this thread's disk takes. `None` is no limit.
        static DISK_ROOM: Cell<Option<usize>> = const { Cell::new(None) };
    }

    /// Behave like a full disk: take what still fits, then refuse the rest.
    pub(super) fn fill_disk(mut target: &File, block: &[u8]) -> io::Result<()> {
        let Some(room) = DISK_ROOM.get() else {
            return Ok(());
        };
        if block.len() <= room {
            DISK_ROOM.set(Some(room - block.len()));
            return Ok(());
        }
        target.write_all(&block[..room])?;
        DISK_ROOM.set(Some(0));
        Err(Errno::NOSPC.into())
    }

    #[derive(Debug, Eq, PartialEq)]
    struct Ended(&'static str);

    impl From<FileRefusal> for Ended {
        fn from(refusal: FileRefusal) -> Self {
            Self(refusal.code())
        }
    }

    fn go_on() -> Result<(), Ended> {
        Ok(())
    }

    /// A made-up home and temporary folder.
    struct Person(PathBuf);

    impl Person {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("cerebellum-picture-file-{}", random_hex().unwrap()));
            fs::create_dir_all(root.join("home/Pictures")).unwrap();
            fs::create_dir(root.join("temporary")).unwrap();
            Self(root)
        }

        fn home(&self) -> PathBuf {
            self.0.join("home")
        }

        fn pictures(&self) -> PathBuf {
            self.0.join("home/Pictures")
        }

        fn alfonso(&self) -> PathBuf {
            self.0.join("home/Pictures/Alfonso")
        }

        fn folder(&self, kind: PictureKind) -> PrivateFolder {
            PrivateFolder::create(&self.0.join("temporary"), kind).unwrap()
        }

        fn exported(&self, kind: PictureKind, picture: &[u8]) -> (PathBuf, ExportedPicture) {
            let folder = self.folder(kind);
            fs::write(folder.target(), picture).unwrap();
            (folder.target().to_owned(), folder.take().unwrap())
        }

        /// A whole export of what `write` puts at the target path.
        fn export(
            &self,
            kind: PictureKind,
            write: impl FnOnce(&Path),
        ) -> Result<StagedPicture, Ended> {
            let folder = self.folder(kind);
            write(folder.target());
            folder.take()?.stage(&self.home(), go_on, go_on)
        }

        fn export_png(&self) -> Result<StagedPicture, Ended> {
            self.export(PictureKind::Png, |target| {
                fs::write(target, png(3, 2)).unwrap()
            })
        }
    }

    impl Drop for Person {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn assert_random_name(name: &str, prefix: &str, suffix: &str) {
        let random = name
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
            .unwrap_or_else(|| panic!("{name}"));
        assert_eq!(random.len(), 32, "{name}");
        assert!(
            random
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "{name}"
        );
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&vec![7; (width * height * 4) as usize])
            .unwrap();
        bytes
    }

    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = Vec::new();
        jpeg_encoder::Encoder::new(&mut bytes, 80)
            .encode(
                &vec![7; usize::from(width) * usize::from(height) * 3],
                width,
                height,
                jpeg_encoder::ColorType::Rgb,
            )
            .unwrap();
        bytes
    }

    fn segment(marker: u8, data: &[u8]) -> Vec<u8> {
        let length = u16::try_from(data.len() + 2).unwrap().to_be_bytes();
        [&[0xff, marker], length.as_slice(), data].concat()
    }

    /// Make the file `bytes` long without writing the part in between.
    fn grow(path: &Path, bytes: u64) {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(bytes)
            .unwrap();
    }

    /// Some systems advance file times only every few milliseconds.
    fn let_file_times_advance() {
        std::thread::sleep(Duration::from_millis(30));
    }

    fn refused(result: Result<StagedPicture, Ended>) -> &'static str {
        match result {
            Ok(_) => panic!("the export was accepted"),
            Err(Ended(code)) => code,
        }
    }

    #[test]
    fn each_export_gets_its_own_empty_private_folder() {
        let person = Person::new();
        let first = person.folder(PictureKind::Png);
        let second = person.folder(PictureKind::Jpeg);
        for (folder, file) in [(&first, "export.png"), (&second, "export.jpg")] {
            let path = folder.target().parent().unwrap();
            assert_eq!(path.parent().unwrap(), person.0.join("temporary"));
            assert_eq!(folder.target().file_name().unwrap(), file);
            assert_random_name(
                path.file_name().unwrap().to_str().unwrap(),
                "alfonso-photoshop-export-",
                "",
            );
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o700);
            assert!(names(path).is_empty());
        }
        assert_ne!(first.target().parent(), second.target().parent());
    }

    #[test]
    fn a_private_folder_that_was_replaced_or_opened_up_is_refused() {
        let person = Person::new();

        let replaced = person.folder(PictureKind::Png);
        let path = replaced.target().parent().unwrap();
        fs::write(replaced.target(), png(3, 2)).unwrap();
        fs::rename(path, person.0.join("moved")).unwrap();
        symlink(person.0.join("moved"), path).unwrap();
        assert_eq!(replaced.take().err(), Some(FileRefusal::Invalid));
        fs::remove_file(path).unwrap();
        fs::create_dir(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(replaced.take().err(), Some(FileRefusal::Invalid));

        let opened_up = person.folder(PictureKind::Png);
        fs::write(opened_up.target(), png(3, 2)).unwrap();
        let path = opened_up.target().parent().unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(opened_up.take().err(), Some(FileRefusal::Invalid));
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(opened_up.take().is_ok());
    }

    #[test]
    fn anything_but_one_usable_picture_is_refused_and_pictures_stays_as_it_was() {
        type Write = fn(&Path);
        let cases: &[(&str, &str, Write)] = &[
            ("nothing", "export_invalid", |_| {}),
            ("wrong name", "export_invalid", |target| {
                fs::write(target.with_file_name("other.png"), png(3, 2)).unwrap()
            }),
            ("symbolic link", "export_invalid", |target| {
                let elsewhere = target.ancestors().nth(3).unwrap().join("elsewhere");
                fs::write(&elsewhere, png(3, 2)).unwrap();
                symlink(elsewhere, target).unwrap()
            }),
            ("second hard link", "export_invalid", |target| {
                fs::write(target, png(3, 2)).unwrap();
                let elsewhere = target.ancestors().nth(3).unwrap().join("second name");
                fs::hard_link(target, elsewhere).unwrap()
            }),
            ("special file", "export_invalid", make_special_file),
            ("empty", "export_invalid", |target| {
                fs::write(target, "").unwrap()
            }),
            ("text", "export_invalid", |target| {
                fs::write(target, "This is no picture, but long enough for a header.").unwrap()
            }),
            ("JPEG for PNG", "export_invalid", |target| {
                fs::write(target, jpeg(3, 2)).unwrap()
            }),
            ("cut header", "export_invalid", |target| {
                fs::write(target, &png(3, 2)[..32]).unwrap()
            }),
            ("damaged header", "export_invalid", |target| {
                let mut bytes = png(3, 2);
                bytes[19] = 9;
                fs::write(target, bytes).unwrap()
            }),
            ("width 0", "export_invalid", |target| {
                let mut bytes = png(1, 1);
                bytes[16..20].fill(0);
                // The checksum of this header, so that only the width is wrong.
                let sum = crc32(&bytes[12..29]);
                bytes[29..33].copy_from_slice(&sum.to_be_bytes());
                fs::write(target, bytes).unwrap()
            }),
            ("two files", "export_several_files", |target| {
                fs::write(target, png(3, 2)).unwrap();
                fs::write(target.with_file_name("export_02.png"), png(3, 2)).unwrap()
            }),
            ("a folder", "export_several_files", |target| {
                fs::create_dir(target.with_file_name("images")).unwrap()
            }),
            (
                "a folder with the picture's name",
                "export_several_files",
                |target| fs::create_dir(target).unwrap(),
            ),
            ("one byte too large", "export_too_large", |target| {
                fs::write(target, png(3, 2)).unwrap();
                grow(target, MAX_BYTES + 1)
            }),
            ("too large and wrong name", "export_too_large", |target| {
                let other = target.with_file_name("other.png");
                fs::write(&other, png(3, 2)).unwrap();
                grow(&other, MAX_BYTES + 1)
            }),
            (
                "two files, one too large",
                "export_several_files",
                |target| {
                    fs::write(target, png(3, 2)).unwrap();
                    grow(target, MAX_BYTES + 1);
                    fs::write(target.with_file_name("other.png"), "").unwrap()
                },
            ),
        ];
        for (case, code, write) in cases {
            let person = Person::new();
            assert_eq!(
                refused(person.export(PictureKind::Png, write)),
                *code,
                "{case}"
            );
            assert!(names(&person.pictures()).is_empty(), "{case}");
        }
    }

    /// A named pipe, which nobody ever writes to.
    #[cfg(not(target_os = "macos"))]
    fn make_special_file(target: &Path) {
        let mode = Mode::RUSR | Mode::WUSR;
        rustix::fs::mkfifoat(rustix::fs::CWD, target, mode).unwrap();
    }

    /// A socket: rustix makes no named pipes on macOS. Its address must be
    /// short, so it gets its long path afterwards.
    #[cfg(target_os = "macos")]
    fn make_special_file(target: &Path) {
        let short = PathBuf::from(format!("/tmp/cerebellum-{}", random_hex().unwrap()));
        std::os::unix::net::UnixListener::bind(&short).unwrap();
        fs::rename(short, target).unwrap();
    }

    fn crc32(bytes: &[u8]) -> u32 {
        !bytes.iter().fold(u32::MAX, |sum, byte| {
            (0..8).fold(sum ^ u32::from(*byte), |sum, _| {
                (sum >> 1) ^ (0xedb8_8320 * (sum & 1))
            })
        })
    }

    #[test]
    fn files_and_folders_of_another_account_are_refused() {
        let person = Person::new();
        let path = person.0.join("picture");
        fs::write(&path, png(3, 2)).unwrap();
        let file = fs::metadata(&path).unwrap();
        assert_eq!(check_exported(&file, file.uid()), Ok(()));
        assert_eq!(
            check_exported(&file, file.uid() + 1),
            Err(FileRefusal::Invalid)
        );
        let folder = fs::metadata(person.pictures()).unwrap();
        assert!(is_own_folder(&folder, folder.uid()));
        assert!(!is_own_folder(&folder, folder.uid() + 1));
    }

    #[test]
    fn a_picture_is_staged_under_a_temporary_name() {
        let person = Person::new();
        for (kind, picture) in [
            (PictureKind::Png, png(30, 20)),
            (PictureKind::Jpeg, jpeg(30, 20)),
        ] {
            let staged = person
                .export(kind, |target| fs::write(target, &picture).unwrap())
                .unwrap();
            assert_eq!(
                staged.picture(),
                Picture {
                    width: 30,
                    height: 20,
                    bytes: picture.len() as u64,
                }
            );
            let found = names(&person.alfonso());
            assert_eq!(found, [staged.staging.name.as_str()]);
            assert_random_name(&found[0], ".photoshop-export-", ".partial");
            let path = person.alfonso().join(&found[0]);
            assert_eq!(fs::read(&path).unwrap(), picture);
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
            drop(staged);
            assert!(names(&person.alfonso()).is_empty());
        }
    }

    #[test]
    fn a_picture_of_exactly_200_mib_is_accepted() {
        let person = Person::new();
        let staged = person
            .export(PictureKind::Png, |target| {
                fs::write(target, png(3, 2)).unwrap();
                grow(target, 200 * 1024 * 1024)
            })
            .unwrap();
        assert_eq!(staged.picture().bytes, 200 * 1024 * 1024);
        assert_eq!((staged.picture().width, staged.picture().height), (3, 2));
    }

    #[test]
    fn a_jpeg_size_is_found_behind_metadata() {
        let person = Person::new();
        let picture = jpeg(40, 25);
        // A small preview inside the metadata has a size of its own.
        let preview = segment(0xe1, &jpeg(4, 3));
        let profile = segment(0xe2, &vec![0xff; 65_533]);
        let bytes = [
            &picture[..2],
            &preview,
            &profile,
            &[0xff, 0xff],
            &segment(0xc4, &[0; 20]),
            &picture[2..],
        ]
        .concat();
        let staged = person
            .export(PictureKind::Jpeg, |target| {
                fs::write(target, bytes).unwrap()
            })
            .unwrap();
        assert_eq!((staged.picture().width, staged.picture().height), (40, 25));
    }

    #[test]
    fn a_jpeg_without_a_usable_size_is_refused() {
        let frame = |height: u8, width: u8| segment(0xc0, &[8, 0, height, 0, width, 1, 1, 0x11, 0]);
        let start = [0xff, 0xd8].as_slice();
        let whole = [start, &frame(2, 3)].concat();
        let cases = [
            ("PNG for JPEG", png(3, 2)),
            ("only the start", start.to_vec()),
            ("cut frame header", whole[..whole.len() - 1].to_vec()),
            ("width 0", [start, &frame(2, 0)].concat()),
            ("height 0", [start, &frame(0, 3)].concat()),
            (
                "picture data first",
                [start, &segment(0xda, &[0; 4]), &frame(2, 3)].concat(),
            ),
            (
                "more markers than are read",
                [
                    start,
                    &segment(0xfe, &[]).repeat(MAX_JPEG_MARKERS),
                    &frame(2, 3),
                ]
                .concat(),
            ),
        ];
        let person = Person::new();
        for (case, bytes) in cases {
            let result = person.export(PictureKind::Jpeg, |target| {
                fs::write(target, bytes).unwrap()
            });
            assert_eq!(refused(result), "export_invalid", "{case}");
        }
        assert!(names(&person.pictures()).is_empty());
        person
            .export(PictureKind::Jpeg, |target| {
                fs::write(target, whole).unwrap()
            })
            .unwrap();
    }

    #[test]
    fn a_refusal_before_pictures_creates_nothing() {
        let person = Person::new();
        let (_, exported) = person.exported(PictureKind::Png, &png(3, 2));
        let result = exported.stage(
            &person.home(),
            || {
                assert!(names(&person.pictures()).is_empty());
                Err(Ended("withdrawn"))
            },
            go_on,
        );
        assert_eq!(refused(result), "withdrawn");
        assert!(names(&person.pictures()).is_empty());
    }

    #[test]
    fn a_link_in_place_of_pictures_or_alfonso_is_not_followed() {
        let person = Person::new();
        let elsewhere = person.0.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();

        symlink(&elsewhere, person.alfonso()).unwrap();
        assert_eq!(refused(person.export_png()), "picture_not_saved");
        fs::remove_file(person.alfonso()).unwrap();

        fs::write(person.alfonso(), "a file").unwrap();
        assert_eq!(refused(person.export_png()), "picture_not_saved");
        assert_eq!(fs::read(person.alfonso()).unwrap(), b"a file");
        fs::remove_file(person.alfonso()).unwrap();

        fs::remove_dir(person.pictures()).unwrap();
        assert_eq!(refused(person.export_png()), "picture_not_saved");
        assert!(!person.pictures().exists());

        symlink(&elsewhere, person.pictures()).unwrap();
        assert_eq!(refused(person.export_png()), "picture_not_saved");
        assert!(names(&elsewhere).is_empty());
    }

    #[test]
    fn a_link_put_in_place_of_alfonso_during_the_copy_stays_untouched() {
        let person = Person::new();
        let elsewhere = person.0.join("elsewhere");
        let moved = person.0.join("moved");
        fs::create_dir(&elsewhere).unwrap();
        let (_, exported) = person.exported(PictureKind::Png, &png(3, 2));
        let staged = exported
            .stage(&person.home(), go_on, || {
                if !moved.exists() {
                    fs::rename(person.alfonso(), &moved).unwrap();
                    symlink(&elsewhere, person.alfonso()).unwrap();
                }
                go_on()
            })
            .unwrap();
        assert!(names(&elsewhere).is_empty());
        assert_eq!(names(&moved).len(), 1);
        drop(staged);
        assert!(names(&moved).is_empty());
    }

    #[test]
    fn a_stop_between_two_blocks_ends_the_copy_and_leaves_nothing() {
        let person = Person::new();
        let mut picture = png(3, 2);
        picture.resize(3 * COPY_BLOCK, 0);
        let (_, exported) = person.exported(PictureKind::Png, &picture);
        let mut blocks = 0;
        let result = exported.stage(&person.home(), go_on, || {
            if blocks == 2 {
                let staging = person.alfonso().join(&names(&person.alfonso())[0]);
                assert_eq!(fs::metadata(staging).unwrap().len(), 2 * COPY_BLOCK as u64);
                return Err(Ended("cancelled"));
            }
            blocks += 1;
            Ok(())
        });
        assert_eq!(refused(result), "cancelled");
        assert!(names(&person.alfonso()).is_empty());
    }

    #[test]
    fn a_picture_that_changes_during_the_copy_is_refused() {
        let mut picture = png(3, 2);
        picture.resize(3 * COPY_BLOCK, 0);
        type Change = fn(&Path);
        let cases: &[(&str, usize, &str, Change)] = &[
            ("cut short", 1, "export_invalid", |target| {
                grow(target, COPY_BLOCK as u64)
            }),
            ("longer", 1, "export_invalid", |target| {
                grow(target, 4 * COPY_BLOCK as u64)
            }),
            ("another header", 0, "export_invalid", |target| {
                let file = fs::OpenOptions::new().write(true).open(target).unwrap();
                file.write_all_at(&png(9, 9), 0).unwrap()
            }),
            // The copy holds the old bytes, so only the time tells.
            ("copied part", 2, "export_invalid", |target| {
                let file = fs::OpenOptions::new().write(true).open(target).unwrap();
                file.write_all_at(b"changed", 100).unwrap()
            }),
            ("grown past the limit", 1, "export_too_large", |target| {
                grow(target, 2 * MAX_BYTES)
            }),
        ];
        for (case, at, code, change) in cases {
            let person = Person::new();
            let (target, exported) = person.exported(PictureKind::Png, &picture);
            let mut blocks = 0;
            let result = exported.stage(&person.home(), go_on, || {
                if blocks == *at {
                    let_file_times_advance();
                    change(&target);
                }
                blocks += 1;
                go_on()
            });
            assert_eq!(refused(result), *code, "{case}");
            assert!(names(&person.alfonso()).is_empty(), "{case}");
            // The copy ends at the limit, not at the end of a growing file.
            assert!(blocks as u64 <= MAX_BYTES / COPY_BLOCK as u64 + 1, "{case}");
        }
    }

    #[test]
    fn a_link_put_in_place_of_the_checked_picture_is_never_copied() {
        let person = Person::new();
        let private = person.0.join("private");
        fs::write(&private, png(50, 50)).unwrap();
        let (target, exported) = person.exported(PictureKind::Png, &png(3, 2));
        let mut looked = false;
        let result = exported.stage(
            &person.home(),
            || {
                let_file_times_advance();
                fs::remove_file(&target).unwrap();
                symlink(&private, &target).unwrap();
                go_on()
            },
            || {
                let staging = person.alfonso().join(&names(&person.alfonso())[0]);
                let copied = fs::read(staging).unwrap();
                // Before the last block the copy is whole: it is the checked file.
                looked |= !copied.is_empty();
                assert!(copied.is_empty() || copied == png(3, 2));
                go_on()
            },
        );
        assert!(looked);
        assert_eq!(refused(result), "export_invalid");
        assert!(names(&person.alfonso()).is_empty());
        assert_eq!(fs::read(&private).unwrap(), png(50, 50));
    }

    #[test]
    fn an_entry_put_in_place_of_the_staging_file_is_not_removed() {
        let person = Person::new();
        let staged = person.export_png().unwrap();
        let staging = person.alfonso().join(&names(&person.alfonso())[0]);
        fs::remove_file(&staging).unwrap();
        fs::write(&staging, "not ours").unwrap();
        drop(staged);
        assert_eq!(fs::read(&staging).unwrap(), b"not ours");
    }

    #[test]
    fn a_full_disk_leaves_nothing_and_the_next_export_works() {
        let person = Person::new();
        let mut picture = png(3, 2);
        picture.resize(2 * COPY_BLOCK, 0);
        let (_, exported) = person.exported(PictureKind::Png, &picture);
        DISK_ROOM.set(Some(COPY_BLOCK + 1000));
        let result = exported.stage(&person.home(), go_on, go_on);
        assert_eq!(DISK_ROOM.take(), Some(0));
        assert_eq!(refused(result), "picture_not_saved");
        assert!(names(&person.alfonso()).is_empty());
        person.export_png().unwrap();
    }
}
