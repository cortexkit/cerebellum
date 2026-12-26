use crate::private_fs;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

// Two such segments retain recent context without unbounded disk use.
const SEGMENT: u64 = 5_000_000;

pub(super) trait Disk: Send + 'static {
    fn write(&mut self, batch: &str) -> io::Result<()>;
}

pub(super) struct TestWriter<W>(pub W);

impl<W: Write + Send + 'static> Disk for TestWriter<W> {
    fn write(&mut self, batch: &str) -> io::Result<()> {
        self.0.write_all(batch.as_bytes())
    }
}

pub(super) struct FileDisk {
    folder: PathBuf,
    file: Option<File>,
    pub(super) limit: u64,
}
impl FileDisk {
    pub fn new(data: &Path) -> Self {
        Self {
            folder: data.join("activity"),
            file: None,
            limit: SEGMENT,
        }
    }
    fn open(&self, path: &Path) -> io::Result<File> {
        private_fs::create_dir_all(&self.folder)?;
        // This is the only writer. A read/write open lets us repair the tail
        // and leaves the cursor at EOF without needing a second file handle.
        let mut file = private_fs::open_lock(path)?;
        if file.metadata()?.len() > 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last != *b"\n" {
                file.write_all(b"\n")?;
            }
        }
        Ok(file)
    }
}
impl Disk for FileDisk {
    fn write(&mut self, batch: &str) -> io::Result<()> {
        let path = self.folder.join("activity.jsonl");
        let mut file = self.file.take().map_or_else(|| self.open(&path), Ok)?;
        let bytes = file.stream_position()?;
        if bytes >= self.limit {
            drop(file); // Windows must be able to rename the open file's path.
            if let Err(error) = fs::rename(&path, self.folder.join("activity.1.jsonl")) {
                // A failed rotation must not let this segment grow forever.
                writeln!(
                    private_fs::create_file(&path)?,
                    "{{\"t\":{},\"do\":\"lost\",\"bytes\":{bytes}}}",
                    super::now_ms()
                )?;
                return Err(error);
            }
            file = self.open(&path)?;
        }
        file.write_all(batch.as_bytes())?;
        self.file = Some(file);
        Ok(())
    }
}
impl Disk for Arc<Mutex<String>> {
    fn write(&mut self, batch: &str) -> io::Result<()> {
        self.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_str(batch);
        Ok(())
    }
}
