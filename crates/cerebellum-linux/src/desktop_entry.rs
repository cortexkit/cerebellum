//! Resolve a desktop launch from protected files, never the daemon's PATH.

use super::*;
use crate::session::Environment;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

#[path = "desktop_entry/discovery.rs"]
mod discovery;
#[path = "desktop_entry/names.rs"]
mod names;
#[path = "desktop_entry/system_helper.rs"]
mod system_helper;

pub use discovery::DiscoveryCache;
use discovery::{CachedScan, Capture, DesktopFiles, ParsedEntry};
pub use names::{AppNames, DesktopName, TargetMatch};

const ENTRY_LIMIT: u64 = 1024 * 1024;
// Count all directory entries, not just launchable files: nested directories
// and unrelated files also cost filesystem work.
const DISCOVERY_ENTRIES: usize = 4096;
// A populated desktop has hundreds of entries of a few KiB each. Leave room
// for larger entries and multiple data roots without allowing GiB of reads.
const DISCOVERY_BYTES: u64 = 16 * 1024 * 1024;
const INCOMPLETE_SCAN: LaunchRefusal = LaunchRefusal::Identity(AppIdentityUnproven);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchRefusal {
    Unsupported,
    Identity(Refusal),
    Ambiguous(Vec<DesktopName>),
    NotInstalled,
}

impl LaunchRefusal {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Unsupported => "launch_entry_unsupported",
            Self::Identity(reason) => reason.reason(),
            Self::Ambiguous(_) => "ambiguous_app",
            Self::NotInstalled => "no_installed_app_named",
        }
    }
}

impl From<Refusal> for LaunchRefusal {
    fn from(reason: Refusal) -> Self {
        Self::Identity(reason)
    }
}

struct Entry {
    path: PathBuf,
    file: File,
    key: ImageKey,
    bytes: Vec<u8>,
}

// An entry that can't be read, or that changes between open and read, is
// skipped and the scan goes on: one unreadable file in any data root must not
// block every launch. If it was the target's entry, the result is a
// NotInstalled refusal, never a launch of something unverified. Exceeding a
// size budget is different: it makes the scan incomplete.
enum EntryReadError {
    Skip,
    OverLimit,
}

impl From<io::Error> for EntryReadError {
    fn from(_: io::Error) -> Self {
        Self::Skip
    }
}

impl Entry {
    fn read(path: PathBuf, leaf: &File, remaining: &mut u64) -> Result<Self, EntryReadError> {
        let mut file = regular_read(leaf)?;
        let meta = file.metadata()?;
        let key = image_key(&meta);
        let limit = ENTRY_LIMIT.min(*remaining);
        if meta.len() > limit {
            return Err(EntryReadError::OverLimit);
        }
        let mut bytes = Vec::new();
        // Probe one byte past the limit in case the file grew after metadata().
        let read = (&mut file).take(limit + 1).read_to_end(&mut bytes);
        let len = bytes.len() as u64;
        if len > limit {
            return Err(EntryReadError::OverLimit);
        }
        // Charge bytes already read even if the read failed or the entry changed.
        *remaining -= len;
        read?;
        if image_key(&file.metadata()?) != key {
            return Err(EntryReadError::Skip);
        }
        Ok(Self {
            path,
            file,
            key,
            bytes,
        })
    }

    fn sha256(&self) -> sha2::digest::Output<Sha256> {
        Sha256::digest(&self.bytes)
    }
}

pub struct Program {
    path: PathBuf,
    _file: File,
    key: ImageKey,
    subject: String,
}

#[cfg_attr(test, derive(Debug, PartialEq))]
pub struct ExecArguments {
    pub argv: Vec<OsString>,
    pub has_field_codes: bool,
}

pub type ProgramPolicy = fn(ProgramReader<'_>, &ExecArguments) -> Result<Program, LaunchRefusal>;

/// A consent answer is for one resolved entry and one program. Hold both
/// original descriptors so unlinking their paths cannot recycle their inodes.
pub struct Snapshot {
    name: DesktopName,
    entry_path: PathBuf,
    entry_key: ImageKey,
    entry_sha256: sha2::digest::Output<Sha256>,
    _entry: File,
    program: Program,
    arguments: ExecArguments,
    program_policy: ProgramPolicy,
}

impl Snapshot {
    pub fn name(&self) -> &str {
        &self.name.name
    }
    pub fn subject(&self) -> &str {
        &self.program.subject
    }
    pub fn executable(&self) -> &Path {
        &self.program.path
    }
    pub fn arguments(&self) -> &[OsString] {
        &self.arguments.argv
    }

    pub fn recheck(&self, reader: &IdentityReader) -> Result<(), Refusal> {
        let root = open_path(Path::new("/")).map_err(|_| AppIdentityUnproven)?;
        self.recheck_at(reader, &root)
    }

    fn recheck_at(&self, reader: &IdentityReader, root: &File) -> Result<(), Refusal> {
        let leaf = walk(root, &self.entry_path, true).map_err(|_| StaleReference)?;
        let mut remaining = ENTRY_LIMIT;
        let mut entry = Entry::read(self.entry_path.clone(), &leaf, &mut remaining)
            .map_err(|_| StaleReference)?;
        if entry.key != self.entry_key || entry.sha256() != self.entry_sha256 {
            return Err(StaleReference);
        }
        if entry_subject(reader, root, &mut entry).as_deref() != Ok(self.subject()) {
            return Err(StaleReference);
        }
        let program = (self.program_policy)(
            ProgramReader::new(reader, root, self.executable()),
            &self.arguments,
        )
        .map_err(|_| ImageReplacedSinceLaunch)?;
        if program.key != self.program.key || program.subject != self.subject() {
            return Err(ImageReplacedSinceLaunch);
        }
        Ok(())
    }

    pub fn check_stopped(
        &self,
        reader: &IdentityReader,
        started: ProcessGeneration,
    ) -> Result<(), Refusal> {
        self.recheck(reader)?;
        let app = reader
            .prove(started.pid)
            .map_err(|_| ImageReplacedSinceLaunch)?;
        if app.generation != started
            || app.exe_device != self.program.key.dev
            || app.exe_inode != self.program.key.ino
            || app.subject != self.subject()
        {
            return Err(ImageReplacedSinceLaunch);
        }
        Ok(())
    }

    /// Catch path changes while logind is confirming the active session and
    /// lock state, without repeating the package queries just performed.
    pub fn check_paths_unchanged(&self) -> Result<(), Refusal> {
        let root = open_path(Path::new("/")).map_err(|_| AppIdentityUnproven)?;
        for (path, expected, reason) in [
            (self.entry_path.as_path(), self.entry_key, StaleReference),
            (
                self.executable(),
                self.program.key,
                ImageReplacedSinceLaunch,
            ),
        ] {
            let leaf = walk(&root, path, true).map_err(|_| reason)?;
            if image_key(&leaf.metadata().map_err(|_| reason)?) != expected {
                return Err(reason);
            }
        }
        Ok(())
    }
}

pub fn resolve(
    reader: &IdentityReader,
    env: &Environment,
    target: &str,
    stopped: &dyn Fn() -> bool,
    program_policy: ProgramPolicy,
) -> Result<Snapshot, LaunchRefusal> {
    let mut scan = Scan::new(stopped);
    resolve_scanned(reader, env, target, &mut scan, program_policy)
}

fn resolve_scanned(
    reader: &IdentityReader,
    env: &Environment,
    target: &str,
    scan: &mut Scan<'_>,
    program_policy: ProgramPolicy,
) -> Result<Snapshot, LaunchRefusal> {
    scan.check()?;
    let root = open_path(Path::new("/")).map_err(|_| AppIdentityUnproven)?;
    resolve_at(reader, &root, env, target.trim(), scan, program_policy)
}

#[cfg(feature = "desk-probe")]
#[doc(hidden)]
pub mod desk_probe {
    use super::*;

    /// Read the real resolver's counters rather than repeating discovery.
    pub fn resolve(
        reader: &IdentityReader,
        env: &Environment,
        target: &str,
        stopped: &dyn Fn() -> bool,
        program_policy: ProgramPolicy,
    ) -> (Result<Snapshot, LaunchRefusal>, usize, u64) {
        let mut scan = Scan::new(stopped);
        let outcome = resolve_scanned(reader, env, target, &mut scan, program_policy);
        (
            outcome,
            DISCOVERY_ENTRIES - scan.remaining,
            DISCOVERY_BYTES - scan.remaining_bytes,
        )
    }

    /// Parse a literal desktop Exec line and check its executable without running it.
    pub fn check_program(
        reader: &IdentityReader,
        exec: &str,
        program_policy: ProgramPolicy,
    ) -> Result<(), LaunchRefusal> {
        let (program, arguments) = exec_line(exec)?;
        let root = open_path(Path::new("/")).map_err(|_| AppIdentityUnproven)?;
        program_policy(ProgramReader::new(reader, &root, &program), &arguments).map(|_| ())
    }
}

fn resolve_at(
    reader: &IdentityReader,
    root: &File,
    env: &Environment,
    target: &str,
    scan: &mut Scan<'_>,
    program_policy: ProgramPolicy,
) -> Result<Snapshot, LaunchRefusal> {
    let subject = target.to_ascii_lowercase();
    let qualified = is_subject(&subject);
    let package_paths = match subject.split_once(':') {
        Some((scheme @ ("dpkg" | "rpm"), name)) => package_paths(reader, root, Some(scheme), name),
        None => package_paths(reader, root, None, &subject),
        _ => HashSet::new(),
    };
    let mut matched = LaunchMatches::default();
    let mut problem = None;
    scan_entries(root, env, scan, Some(target), |candidate, scan| {
        let direct = (!qualified)
            .then(|| names::desktop_match(candidate.id, candidate.parsed.name.as_deref(), target))
            .flatten();
        if direct.is_none() && !package_paths.contains(candidate.path) {
            return Ok(());
        }
        let (entry, name) = candidate.read(scan)?;
        match scan.proof(|| snapshot(reader, root, entry, name, program_policy))? {
            Ok(snapshot) => {
                let aliases = AppNames {
                    subject: snapshot.subject(),
                    desktop: std::slice::from_ref(&snapshot.name),
                };
                if let Some(rank) = aliases.matches(target) {
                    matched.add(rank, snapshot);
                }
            }
            Err(reason) => {
                if let Some(rank) =
                    direct.filter(|rank| problem.as_ref().is_none_or(|(prior, _)| rank > prior))
                {
                    problem = Some((rank, reason));
                }
            }
        }
        Ok(())
    })?;
    if let Some((_, reason)) =
        problem.filter(|(rank, _)| matched.rank.is_none_or(|matched| *rank > matched))
    {
        return Err(reason);
    }
    matched.finish()
}

fn package_paths(
    reader: &IdentityReader,
    root: &File,
    scheme: Option<&str>,
    name: &str,
) -> HashSet<PathBuf> {
    if !packages::package_name(name) {
        return HashSet::new();
    }
    let Ok(mut packages) = reader.packages.lock() else {
        return HashSet::new();
    };
    let mut paths = HashSet::new();
    if scheme != Some("rpm") {
        paths.extend(packages.dpkg_desktop_paths(root, name).unwrap_or_default());
    }
    if scheme != Some("dpkg") {
        paths.extend(
            packages
                .rpm_desktop_paths(root, name, |file, key, algorithm| {
                    reader.digest(file, key, algorithm)
                })
                .unwrap_or_default(),
        );
    }
    paths
}

#[derive(Default)]
struct LaunchMatches {
    rank: Option<TargetMatch>,
    first: Option<Snapshot>,
    candidates: Vec<DesktopName>,
    programs: HashSet<LaunchKey>,
}

#[derive(Eq, Hash, PartialEq)]
struct LaunchKey {
    subject: String,
    device: u64,
    inode: u64,
    path: PathBuf,
    argv: Vec<OsString>,
    has_field_codes: bool,
}

impl LaunchMatches {
    fn add(&mut self, rank: TargetMatch, snapshot: Snapshot) {
        let Some(current) = self.rank.filter(|current| *current >= rank) else {
            *self = Self {
                rank: Some(rank),
                ..Self::default()
            };
            self.insert(snapshot);
            return;
        };
        if current == rank {
            self.insert(snapshot);
        }
    }

    fn insert(&mut self, snapshot: Snapshot) {
        // Different entries can supply different arguments to the same
        // program. Do not pick one invocation on the caller's behalf.
        let key = LaunchKey {
            subject: snapshot.subject().to_owned(),
            device: snapshot.program.key.dev,
            inode: snapshot.program.key.ino,
            path: snapshot.executable().to_owned(),
            argv: snapshot.arguments().to_vec(),
            has_field_codes: snapshot.arguments.has_field_codes,
        };
        if self.programs.insert(key) {
            self.candidates.push(snapshot.name.clone());
            if self.first.is_none() {
                self.first = Some(snapshot);
            }
        }
    }

    fn finish(self) -> Result<Snapshot, LaunchRefusal> {
        if self.candidates.len() > 1 {
            return Err(LaunchRefusal::Ambiguous(self.candidates));
        }
        self.first.ok_or(LaunchRefusal::NotInstalled)
    }
}

fn running_names_at(
    reader: &IdentityReader,
    root: &File,
    env: &Environment,
    apps: &[&VerifiedApp],
    scan: &mut Scan<'_>,
    program_policy: ProgramPolicy,
) -> Result<Vec<Vec<DesktopName>>, LaunchRefusal> {
    let mut names = vec![Vec::new(); apps.len()];
    let mut programs = HashMap::<_, Vec<usize>>::new();
    for (index, app) in apps.iter().enumerate() {
        if app.subject.starts_with("dpkg:") || app.subject.starts_with("rpm:") {
            programs
                .entry((app.exe_device, app.exe_inode))
                .or_default()
                .push(index);
        }
    }
    if programs.is_empty() {
        return Ok(names);
    }
    scan_entries(root, env, scan, None, |candidate, scan| {
        let Some(exec) = &candidate.parsed.exec else {
            return Ok(());
        };
        // Check the file before querying package records. Most installed
        // entries are for programs that are not in the running inventory.
        let path = program_path(root, exec);
        let Ok(image) = walk(root, &path, true).and_then(|leaf| leaf.metadata()) else {
            return Ok(());
        };
        let Some(indices) = programs.get(&(image.dev(), image.ino())) else {
            return Ok(());
        };
        let (entry, name) = candidate.read(scan)?;
        if let Ok(snapshot) = scan.proof(|| snapshot(reader, root, entry, name, program_policy))? {
            for &index in indices {
                let app = apps[index];
                if snapshot.program.key.dev == app.exe_device
                    && snapshot.program.key.ino == app.exe_inode
                    && snapshot.subject() == app.subject
                {
                    names[index].push(snapshot.name.clone());
                }
            }
        }
        Ok(())
    })?;
    Ok(names)
}

struct Candidate<'a> {
    id: &'a str,
    path: &'a Path,
    parsed: ParsedEntry,
    leaf: File,
    entry: Option<Entry>,
}

impl Candidate<'_> {
    fn read(self, scan: &mut Scan<'_>) -> Result<(Entry, DesktopName), LaunchRefusal> {
        // A cache hit is a shortlist, not proof: reopen and reread the entry.
        let entry = match self.entry {
            Some(entry) => entry,
            None => scan
                .read_entry(self.path, &self.leaf)?
                .filter(|entry| entry.key == self.parsed.key)
                .ok_or(INCOMPLETE_SCAN)?,
        };
        Ok((
            entry,
            DesktopName {
                name: self.parsed.name.unwrap_or_else(|| self.id.to_owned()),
                id: self.id.to_owned(),
            },
        ))
    }
}

fn scan_entries(
    root: &File,
    env: &Environment,
    scan: &mut Scan<'_>,
    launch_target: Option<&str>,
    mut visit: impl FnMut(Candidate<'_>, &mut Scan<'_>) -> Result<(), LaunchRefusal>,
) -> Result<(), LaunchRefusal> {
    let target = launch_target.filter(|target| !is_subject(&target.to_ascii_lowercase()));
    let mut seen = HashSet::new();
    for data in data_dirs(env)
        .split(':')
        .map(Path::new)
        .filter(|path| path.is_absolute())
    {
        scan.count_entry()?;
        let applications = data.join("applications");
        let directory = match walk(root, &applications, false) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                scan.capture_directory(applications, Ok(None));
                continue;
            }
            Err(_) => return Err(INCOMPLETE_SCAN),
        };
        scan.check()?;
        let export = data.ends_with("flatpak/exports/share")
            || fs::read_link(fd_path(&directory))
                .is_ok_and(|path| path.ends_with("flatpak/exports/share/applications"));
        for (id, path) in application_files(&applications, &directory, scan)?.iter() {
            scan.check()?;
            let id_match =
                target.is_some_and(|target| names::desktop_match(id, None, target).is_some());
            if export && id_match {
                return Err(FlatpakApp.into());
            }
            let (leaf, protected_path) = match walk(root, path, true) {
                Ok(leaf) => (leaf, true),
                Err(_) if target.is_some() => {
                    scan.check()?;
                    let Ok(leaf) = walk(root, path, false) else {
                        scan.capture = None;
                        continue;
                    };
                    (leaf, false)
                }
                Err(_) => {
                    scan.capture = None;
                    continue;
                }
            };
            scan.check()?;
            let (parsed, entry) = match &scan.cached {
                Some(cached) => (
                    cached.entries.get(path).ok_or(INCOMPLETE_SCAN)?.clone(),
                    None,
                ),
                None => {
                    let Some(entry) = scan.read_entry(path, &leaf)? else {
                        continue;
                    };
                    let parsed = ParsedEntry::parse(&entry);
                    scan.capture_entry(path, &parsed);
                    (parsed, Some(entry))
                }
            };
            if export || parsed.flatpak {
                if target.is_some_and(|target| {
                    names::desktop_match(id, parsed.name.as_deref(), target).is_some()
                }) {
                    return Err(FlatpakApp.into());
                }
                continue;
            }
            if !protected_path || !seen.insert(id.clone()) || parsed.hidden {
                continue;
            }
            visit(
                Candidate {
                    id,
                    path,
                    parsed,
                    leaf,
                    entry,
                },
                scan,
            )?;
        }
    }
    scan.check()?;
    scan.finished = true;
    Ok(())
}

fn data_dirs(env: &Environment) -> &str {
    env.get("XDG_DATA_DIRS")
        .map(String::as_str)
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or("/usr/local/share:/usr/share")
}

struct Scan<'a> {
    remaining: usize,
    remaining_bytes: u64,
    stopped: &'a dyn Fn() -> bool,
    cached: Option<Arc<CachedScan>>,
    capture: Option<Capture>,
    finished: bool,
    #[cfg(test)]
    reads: usize,
}

impl<'a> Scan<'a> {
    fn new(stopped: &'a dyn Fn() -> bool) -> Self {
        Self {
            remaining: DISCOVERY_ENTRIES,
            remaining_bytes: DISCOVERY_BYTES,
            stopped,
            cached: None,
            capture: None,
            finished: false,
            #[cfg(test)]
            reads: 0,
        }
    }

    fn check(&self) -> Result<(), LaunchRefusal> {
        if (self.stopped)() {
            return Err(INCOMPLETE_SCAN);
        }
        Ok(())
    }

    fn proof<T>(&self, read: impl FnOnce() -> T) -> Result<T, LaunchRefusal> {
        self.check()?;
        let result = read();
        self.check()?;
        Ok(result)
    }

    fn count_entry(&mut self) -> Result<(), LaunchRefusal> {
        self.check()?;
        self.remaining = self.remaining.checked_sub(1).ok_or(INCOMPLETE_SCAN)?;
        Ok(())
    }

    fn read_entry(&mut self, path: &Path, leaf: &File) -> Result<Option<Entry>, LaunchRefusal> {
        self.check()?;
        #[cfg(test)]
        {
            self.reads += 1;
        }
        match Entry::read(path.to_owned(), leaf, &mut self.remaining_bytes) {
            Ok(entry) => Ok(Some(entry)),
            Err(EntryReadError::Skip) => {
                self.capture = None;
                Ok(None)
            }
            Err(EntryReadError::OverLimit) => Err(INCOMPLETE_SCAN),
        }
    }

    fn capture_directory(&mut self, path: PathBuf, key: io::Result<Option<ImageKey>>) {
        if let Some(capture) = &mut self.capture {
            match key {
                Ok(key) if key.is_none_or(|key| capture.predates_scan(key)) => {
                    capture.readings.directories.push((path, key));
                }
                _ => self.capture = None,
            }
        }
    }

    fn capture_entry(&mut self, path: &Path, parsed: &ParsedEntry) {
        if let Some(capture) = &mut self.capture {
            if capture.predates_scan(parsed.key) {
                capture
                    .readings
                    .entries
                    .insert(path.to_owned(), parsed.clone());
            } else {
                self.capture = None;
            }
        }
    }
}

enum ChildKind {
    Directory,
    FileOrSymlink,
    Other,
}

fn application_files(
    applications: &Path,
    directory: &File,
    scan: &mut Scan<'_>,
) -> Result<DesktopFiles, LaunchRefusal> {
    if let Some(cached) = &scan.cached {
        return cached
            .files
            .get(applications)
            .cloned()
            .ok_or(INCOMPLETE_SCAN);
    }
    let base = fd_path(directory);
    let files: DesktopFiles = desktop_files(applications, scan, |relative, scan| {
        let path = base.join(relative);
        let children = if scan.capture.is_some() {
            let directory = open_path(&path)?;
            scan.capture_directory(
                applications.join(relative),
                directory.metadata().map(|meta| Some(image_key(&meta))),
            );
            // Read the same opened directory whose stamp was recorded.
            fs::read_dir(fd_path(&directory))?
        } else {
            fs::read_dir(path)?
        };
        Ok(children.map(|child| {
            let child = child?;
            let kind = child.file_type()?;
            let kind = if kind.is_dir() {
                ChildKind::Directory
            } else if kind.is_file() || kind.is_symlink() {
                ChildKind::FileOrSymlink
            } else {
                ChildKind::Other
            };
            Ok((child.file_name(), kind))
        }))
    })?
    .into();
    if let Some(capture) = &mut scan.capture {
        capture
            .readings
            .files
            .insert(applications.to_owned(), files.clone());
    }
    Ok(files)
}

fn desktop_files<I>(
    applications: &Path,
    scan: &mut Scan<'_>,
    read_dir: impl Fn(&Path, &mut Scan<'_>) -> io::Result<I>,
) -> Result<Vec<(String, PathBuf)>, LaunchRefusal>
where
    I: Iterator<Item = io::Result<(OsString, ChildKind)>>,
{
    let mut result = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        scan.check()?;
        let mut children = read_dir(&relative, scan).map_err(|_| INCOMPLETE_SCAN)?;
        loop {
            scan.check()?;
            let Some(child) = children.next() else { break };
            scan.count_entry()?;
            let (name, kind) = child.map_err(|_| INCOMPLETE_SCAN)?;
            let path = relative.join(name);
            // Do not follow directory symlinks (including loops). A desktop
            // file may itself be an export symlink to the installed entry.
            match kind {
                ChildKind::Directory => pending.push(path),
                ChildKind::FileOrSymlink if path.extension() == Some(OsStr::new("desktop")) => {
                    if let Some(id) = path.to_str() {
                        result.push((id.replace('/', "-"), applications.join(path)));
                    }
                }
                _ => {}
            }
        }
    }
    scan.check()?;
    result.sort_unstable_by(|a, b| a.1.cmp(&b.1));
    Ok(result)
}

fn fields(bytes: &[u8]) -> BTreeMap<&str, &str> {
    let mut fields = BTreeMap::new();
    let Ok(text) = std::str::from_utf8(bytes) else {
        return fields;
    };
    let mut desktop = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            if desktop {
                break;
            }
            desktop = line == "[Desktop Entry]";
        } else if desktop && !line.starts_with('#') {
            if let Some((key, value)) = line.split_once('=') {
                fields.insert(key.trim_end(), value.trim_start());
            }
        }
    }
    fields
}

fn flag(fields: &BTreeMap<&str, &str>, key: &str) -> bool {
    fields
        .get(key)
        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

fn snapshot(
    reader: &IdentityReader,
    root: &File,
    mut entry: Entry,
    name: DesktopName,
    program_policy: ProgramPolicy,
) -> Result<Snapshot, LaunchRefusal> {
    let fields = fields(&entry.bytes);
    if fields.get("Type") != Some(&"Application") || flag(&fields, "Terminal") {
        return Err(LaunchRefusal::Unsupported);
    }
    let exec = fields.get("Exec").map(|exec| exec_line(exec));
    let entry_subject = entry_subject(reader, root, &mut entry)?;
    let (path, arguments) = exec.ok_or(LaunchRefusal::Unsupported)??;
    let path = program_path(root, &path);
    let program = program_policy(ProgramReader::new(reader, root, &path), &arguments)?;
    // A grant for the executable's package must not let other packages
    // launch their desktop entries through a shared executable.
    if program.subject != entry_subject {
        return Err(LaunchRefusal::Unsupported);
    }
    Ok(Snapshot {
        name,
        entry_path: entry.path.clone(),
        entry_key: entry.key,
        entry_sha256: entry.sha256(),
        _entry: entry.file,
        program,
        arguments,
        program_policy,
    })
}

fn program_path(root: &File, path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_owned();
    }
    let usr = Path::new("/usr/bin").join(path);
    match walk(root, &usr, true) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Path::new("/bin").join(path),
        _ => usr,
    }
}

fn entry_subject(
    reader: &IdentityReader,
    root: &File,
    entry: &mut Entry,
) -> Result<String, LaunchRefusal> {
    let mut packages = reader.packages.lock().map_err(|_| AppIdentityUnproven)?;
    let entry_fd = entry.file.as_raw_fd();
    let checksum = |file: &mut File, key, algorithm| {
        if file.as_raw_fd() == entry_fd {
            if key != entry.key {
                return Err(StaleReference);
            }
            return Ok(match algorithm {
                Algorithm::Md5 => format!("{:x}", Md5::digest(&entry.bytes)),
                Algorithm::Sha224 => format!("{:x}", Sha224::digest(&entry.bytes)),
                Algorithm::Sha256 => format!("{:x}", Sha256::digest(&entry.bytes)),
                Algorithm::Sha384 => format!("{:x}", Sha384::digest(&entry.bytes)),
                Algorithm::Sha512 => format!("{:x}", Sha512::digest(&entry.bytes)),
            });
        }
        // The RPM reader also checks the rpm program against its own record.
        reader.digest(file, key, algorithm)
    };
    let subject = packages
        .launch_subject(root, &entry.path, &mut entry.file, checksum)?
        .ok_or(LaunchRefusal::Unsupported)?;
    if image_key(&entry.file.metadata().map_err(|_| StaleReference)?) != entry.key {
        return Err(StaleReference.into());
    }
    Ok(subject)
}

pub use super::packages::PackageReading;
pub use system_helper::{
    read_dpkg_package_status, read_rpm_browser_owners_until, read_rpm_chrome_stable_status_until,
    read_system_helper, read_system_helper_until, DpkgPackageStatus, PackageSource, RpmBrowser,
    RpmBrowserOwner, RpmChromeStableStatus, SystemHelperReading,
};

/// A requested path and the handles needed to read it within the discovery root.
pub struct ProgramReader<'a> {
    identity: &'a IdentityReader,
    root: &'a File,
    path: &'a Path,
}

impl<'a> ProgramReader<'a> {
    fn new(identity: &'a IdentityReader, root: &'a File, path: &'a Path) -> Self {
        Self {
            identity,
            root,
            path,
        }
    }

    pub fn path(&self) -> &'a Path {
        self.path
    }

    /// Resolve and pin a path through root-owned system files and directories.
    pub fn program_at(self) -> io::Result<ProgramPathReading<'a>> {
        let leaf = walk(self.root, self.path, true)?;
        let resolved_path = fs::read_link(fd_path(&leaf))?;
        Ok(ProgramPathReading {
            reader: self,
            leaf,
            resolved_path,
        })
    }
}

pub struct ProgramPathReading<'a> {
    reader: ProgramReader<'a>,
    leaf: File,
    pub resolved_path: PathBuf,
}

impl<'a> ProgramPathReading<'a> {
    pub fn read_file(self) -> io::Result<ProgramFileReading<'a>> {
        let file = regular_read(&self.leaf)?;
        let before = file.metadata()?;
        Ok(ProgramFileReading {
            path: self,
            file,
            mode: before.mode(),
            before: image_key(&before),
        })
    }
}

pub struct ProgramFileReading<'a> {
    path: ProgramPathReading<'a>,
    file: File,
    pub mode: u32,
    pub before: ImageKey,
}

impl ProgramFileReading<'_> {
    pub fn read_magic(&mut self) -> io::Result<[u8; 4]> {
        let mut magic = [0; 4];
        self.file.read_exact(&mut magic)?;
        Ok(magic)
    }

    pub fn read_package(&mut self) -> Result<Option<PackageReading>, Refusal> {
        let ProgramReader {
            identity,
            root,
            path,
        } = self.path.reader;
        identity
            .packages
            .lock()
            .map_err(|_| AppIdentityUnproven)?
            .launch_package_reading(root, path, &mut self.file, |file, key, algorithm| {
                identity.digest(file, key, algorithm)
            })
    }

    pub fn image(&self) -> io::Result<ImageKey> {
        self.file.metadata().map(|meta| image_key(&meta))
    }

    /// Keep the original descriptor pinned once the caller has chosen a subject.
    pub fn into_program(self, subject: String) -> Program {
        Program {
            path: self.path.reader.path.to_owned(),
            _file: self.file,
            key: self.before,
            subject,
        }
    }
}

fn unescape(text: &str) -> Option<String> {
    let mut result = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        result.push(if ch == '\\' {
            match chars.next()? {
                's' => ' ',
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '\\' => '\\',
                _ => return None,
            }
        } else if ch == '\0' {
            return None;
        } else {
            ch
        });
    }
    Some(result)
}

fn exec_line(value: &str) -> Result<(PathBuf, ExecArguments), LaunchRefusal> {
    use LaunchRefusal::Unsupported;
    let text = unescape(value).ok_or(Unsupported)?;
    let mut chars = text.chars().peekable();
    let mut words = Vec::new();
    while chars.peek().is_some() {
        let mut word = String::new();
        if chars.next_if_eq(&'"').is_some() {
            loop {
                let ch = chars.next().ok_or(Unsupported)?;
                match ch {
                    '"' => break,
                    '\\' => {
                        let escaped = chars.next().ok_or(Unsupported)?;
                        if !matches!(escaped, '"' | '`' | '$' | '\\') {
                            return Err(Unsupported);
                        }
                        word.push(escaped);
                    }
                    '`' | '$' => return Err(Unsupported),
                    _ => word.push(ch),
                }
            }
            if chars.peek().is_some_and(|ch| !ch.is_ascii_whitespace()) {
                return Err(Unsupported);
            }
        } else if chars.next_if(|ch| ch.is_ascii_whitespace()).is_some() {
            continue;
        } else {
            while let Some(ch) = chars.next_if(|ch| !ch.is_ascii_whitespace()) {
                if "\"'\\><~|&;$*?#()`".contains(ch) || ch.is_control() {
                    return Err(Unsupported);
                }
                word.push(ch);
            }
        }
        words.push(word);
    }
    let mut words = words.into_iter();
    let program = words.next().ok_or(Unsupported)?;
    if program.is_empty()
        || program.contains(['%', '='])
        || (!program.starts_with('/') && program.contains('/'))
        || matches!(program.as_str(), "." | "..")
    {
        return Err(Unsupported);
    }
    let mut arguments = ExecArguments {
        argv: Vec::new(),
        has_field_codes: false,
    };
    for word in words {
        if matches!(
            word.as_str(),
            "%f" | "%F" | "%u" | "%U" | "%i" | "%c" | "%k"
        ) {
            arguments.has_field_codes = true;
            continue;
        }
        let mut chars = word.chars();
        let mut decoded = String::new();
        while let Some(ch) = chars.next() {
            if ch == '%' && chars.next() != Some('%') {
                return Err(Unsupported);
            }
            decoded.push(ch);
        }
        arguments.argv.push(decoded.into());
    }
    Ok((program.into(), arguments))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    pub(super) fn no_program_expected(
        _: ProgramReader<'_>,
        _: &ExecArguments,
    ) -> Result<Program, LaunchRefusal> {
        panic!("a discovery-only fixture reached program policy")
    }

    fn discover_sized_entries(name: &str, sizes: &[u64]) -> Option<LaunchRefusal> {
        let temp = std::env::temp_dir().join(format!("ck-discovery-{name}-{}", std::process::id()));
        fs::create_dir(&temp).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                fs::remove_dir_all(&self.0).unwrap();
            }
        }
        let _cleanup = Cleanup(temp.clone());
        let roots = [temp.join("first"), temp.join("second")];
        for root in &roots {
            fs::create_dir_all(root.join("applications")).unwrap();
        }
        for (index, &size) in sizes.iter().enumerate() {
            File::create(roots[index % 2].join(format!("applications/{index}.desktop")))
                .unwrap()
                .set_len(size)
                .unwrap();
        }
        let env = Environment::from([(
            "XDG_DATA_DIRS".into(),
            format!("{}:{}", roots[0].display(), roots[1].display()),
        )]);
        resolve(
            &IdentityReader::new().unwrap(),
            &env,
            "Fixture",
            &|| false,
            no_program_expected,
        )
        .err()
    }

    fn full_byte_budget() -> Vec<u64> {
        let mut sizes = vec![ENTRY_LIMIT; (DISCOVERY_BYTES / ENTRY_LIMIT) as usize];
        sizes.push(DISCOVERY_BYTES % ENTRY_LIMIT);
        sizes
    }

    #[test]
    fn discovery_byte_limits_allow_exactly_full_scan() {
        assert_eq!(
            discover_sized_entries("exact", &full_byte_budget()),
            Some(LaunchRefusal::NotInstalled)
        );
    }

    #[test]
    fn discovery_byte_budget_refuses_one_byte_over_across_roots() {
        let mut sizes = full_byte_budget();
        sizes.push(1);
        assert_eq!(
            discover_sized_entries("over", &sizes),
            Some(INCOMPLETE_SCAN)
        );
    }

    #[test]
    fn discovery_byte_budget_refuses_a_single_oversized_entry() {
        assert_eq!(
            discover_sized_entries("oversized", &[ENTRY_LIMIT + 1]),
            Some(INCOMPLETE_SCAN)
        );
    }

    #[test]
    fn discovery_budget_counts_unrelated_entries_across_roots() {
        let mut scan = Scan {
            remaining: 3,
            ..Scan::new(&|| false)
        };
        let read_dir = |_: &Path, _: &mut Scan<'_>| {
            Ok([
                Ok(("fixture.desktop".into(), ChildKind::FileOrSymlink)),
                Ok(("README".into(), ChildKind::FileOrSymlink)),
            ]
            .into_iter())
        };
        assert_eq!(
            desktop_files(Path::new("/first"), &mut scan, read_dir).unwrap(),
            [("fixture.desktop".into(), "/first/fixture.desktop".into())]
        );
        assert_eq!(
            desktop_files(Path::new("/second"), &mut scan, read_dir),
            Err(INCOMPLETE_SCAN)
        );
    }

    #[test]
    fn discovery_entry_count_accepts_exact_limit_with_a_nested_directory() {
        let applications = Path::new("/applications");
        let mut scan = Scan::new(&|| false);
        // The resolver charges the applications root before walking it.
        scan.count_entry().unwrap();
        let files = desktop_files(applications, &mut scan, |relative, _| {
            let children = if relative.as_os_str().is_empty() {
                vec![Ok(("nested".into(), ChildKind::Directory))]
            } else {
                assert_eq!(relative, Path::new("nested"));
                (0..DISCOVERY_ENTRIES - 2)
                    .map(|index| {
                        if index == DISCOVERY_ENTRIES - 3 {
                            Ok(("fixture.desktop".into(), ChildKind::FileOrSymlink))
                        } else {
                            Ok((format!("other-{index}").into(), ChildKind::Other))
                        }
                    })
                    .collect()
            };
            Ok(children.into_iter())
        })
        .unwrap();
        assert_eq!(
            files,
            [(
                "nested-fixture.desktop".into(),
                applications.join("nested/fixture.desktop")
            )]
        );
        assert_eq!(scan.remaining, 0);
    }

    #[test]
    fn discovery_deadline_stops_before_reading_the_next_entry() {
        let now = Cell::new(Instant::now());
        let deadline = now.get() + Duration::from_secs(2);
        let stopped = || now.get() >= deadline;
        let mut scan = Scan {
            remaining: 8,
            ..Scan::new(&stopped)
        };
        let reads = Cell::new(0);
        let result = desktop_files(Path::new("/applications"), &mut scan, |_, _| {
            Ok(std::iter::from_fn(|| {
                reads.set(reads.get() + 1);
                now.set(deadline);
                Some(Ok(("fixture.desktop".into(), ChildKind::FileOrSymlink)))
            })
            .take(2))
        });
        assert_eq!(result, Err(INCOMPLETE_SCAN));
        assert_eq!(reads.get(), 1);
    }

    #[test]
    fn discovery_deadline_discards_an_earlier_proven_candidate() {
        let now = Cell::new(Instant::now());
        let deadline = now.get() + Duration::from_secs(2);
        let stopped = || now.get() >= deadline;
        let scan = Scan::new(&stopped);
        let mut proofs = Vec::new();
        let result: Result<Vec<_>, _> = ["earlier", "later"]
            .into_iter()
            .map(|candidate| {
                scan.proof(|| {
                    proofs.push(candidate);
                    if candidate == "later" {
                        now.set(deadline);
                    }
                    candidate
                })
            })
            .collect();
        assert_eq!(proofs, ["earlier", "later"]);
        assert_eq!(result, Err(INCOMPLETE_SCAN));
        assert!(!scan.finished);
    }

    #[test]
    fn exec_is_literal_and_removes_file_codes_without_adding_empty_arguments() {
        assert_eq!(
            exec_line(r#"fixture --view "a file" %U %% --scale=100%% """#).unwrap(),
            (
                PathBuf::from("fixture"),
                ExecArguments {
                    argv: ["--view", "a file", "%", "--scale=100%", ""]
                        .map(OsString::from)
                        .to_vec(),
                    has_field_codes: true,
                }
            )
        );
        for invalid in [
            "fixture %Z",
            "fixture --file=%f",
            "fixture test%",
            "./fixture",
            "VAR=1 fixture",
            "fixture 'quoted'",
            "fixture a;command",
            "fixture \"bad $NAME\"",
            "fixture \"unterminated",
        ] {
            assert_eq!(
                exec_line(invalid),
                Err(LaunchRefusal::Unsupported),
                "{invalid}"
            );
        }
    }

    #[test]
    fn flatpak_export_ids_and_marked_entries_take_precedence_even_in_writable_dirs() {
        let temp = std::env::temp_dir().join(format!("ck-flatpak-entries-{}", std::process::id()));
        std::fs::create_dir(&temp).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                std::fs::remove_dir_all(&self.0).unwrap();
            }
        }
        let _cleanup = Cleanup(temp.clone());
        let root = open_path(&temp).unwrap();
        let reader = IdentityReader::new().unwrap();
        let flatpak = [
            "/var/lib/flatpak/exports/share",
            "/user/share/flatpak/exports/share",
        ];
        for data in flatpak.into_iter().chain(["/ordinary", "/writable"]) {
            let dir = temp.join(data.trim_start_matches('/')).join("applications");
            fs::create_dir_all(&dir).unwrap();
            let entry = dir.join("org.example.Fixture.desktop");
            let marker = if data == "/writable" {
                "X-Flatpak=org.example.Other"
            } else {
                ""
            };
            fs::write(
                entry,
                format!("[Desktop Entry]\nName=Fixture\nHidden=true\nExec=anything\n{marker}\n"),
            )
            .unwrap();
        }
        for data in flatpak.into_iter().chain(["/writable"]) {
            let env = Environment::from([("XDG_DATA_DIRS".into(), format!("/ordinary:{data}"))]);
            for target in ["org.example.Fixture", "Fixture"] {
                let mut scan = Scan::new(&|| false);
                assert_eq!(
                    resolve_at(&reader, &root, &env, target, &mut scan, no_program_expected).err(),
                    Some(FlatpakApp.into()),
                    "{data}: {target}"
                );
            }
        }
    }
}
