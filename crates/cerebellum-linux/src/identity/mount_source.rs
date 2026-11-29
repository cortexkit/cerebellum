use super::*;

pub(super) struct BlockSource {
    pub(super) removable: bool,
    pub(super) loop_backing: Option<PathBuf>,
}

impl BlockSource {
    pub(super) fn read((major, minor): Device) -> io::Result<Self> {
        let device = fs::canonicalize(format!("/sys/dev/block/{major}:{minor}"))?;
        Self::read_at(&device, Path::new("/sys/devices"))
    }

    pub(super) fn read_at(device: &Path, devices: &Path) -> io::Result<Self> {
        let mut removable = None;
        let mut loop_backing = None;
        // A partition can omit both attributes; walk up to its parent disk.
        for dir in device
            .ancestors()
            .take_while(|dir| *dir != devices && dir.starts_with(devices))
        {
            match fs::read(dir.join("removable")) {
                Ok(value) => match value.as_slice() {
                    b"0\n" => {
                        removable.get_or_insert(false);
                    }
                    b"1\n" => removable = Some(true),
                    _ => return Err(invalid()),
                },
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            match fs::metadata(dir.join("loop")) {
                Ok(meta) if meta.is_dir() => {
                    let backing = fs::read(dir.join("loop/backing_file"))?;
                    let backing = backing.strip_suffix(b"\n").ok_or_else(invalid)?;
                    loop_backing = Some(PathBuf::from(OsStr::from_bytes(backing)));
                }
                Ok(_) => return Err(invalid()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            removable: removable.ok_or_else(invalid)?,
            loop_backing,
        })
    }
}
