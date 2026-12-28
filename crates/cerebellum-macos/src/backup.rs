//! Read and set the backup property of a directory, not of a path that may
//! refer to a different directory by the time the property is written.

use std::{io, path::Path};

use objc2::rc::{autoreleasepool, Retained};
use objc2_foundation::{NSNumber, NSURLIsExcludedFromBackupKey, NSURL};

pub struct Directory(Retained<NSURL>);

impl Directory {
    /// `path` is the canonical name of the directory held by the caller.
    pub fn open(path: &Path) -> io::Result<Self> {
        autoreleasepool(|_| {
            let url = NSURL::from_directory_path(path)
                .and_then(|url| url.fileReferenceURL())
                .ok_or_else(|| io::Error::other("no directory reference"))?;
            let resolved = url.filePathURL().and_then(|url| url.to_file_path());
            if !url.isFileReferenceURL() || resolved.as_deref() != Some(path) {
                return Err(io::Error::other("directory reference changed"));
            }
            Ok(Self(url))
        })
    }

    pub fn excluded_from_backup(&self) -> io::Result<bool> {
        autoreleasepool(|_| {
            // NSURL can cache a previous reading. The caller also uses this
            // function to check what the filesystem kept after a write.
            self.0.removeAllCachedResourceValues();
            let mut value = None;
            // SAFETY: this Foundation resource key returns an NSNumber through
            // the object output parameter. Check its class before using it.
            unsafe {
                self.0
                    .getResourceValue_forKey_error(&mut value, NSURLIsExcludedFromBackupKey)
            }
            .map_err(|_| io::Error::other("could not read backup property"))?;
            value
                .as_deref()
                .and_then(|value| value.downcast_ref::<NSNumber>())
                .map(NSNumber::as_bool)
                .ok_or_else(|| io::Error::other("missing backup property"))
        })
    }

    pub fn exclude_from_backup(&self) -> io::Result<()> {
        autoreleasepool(|_| {
            let yes = NSNumber::new_bool(true);
            // SAFETY: the backup key takes a Boolean NSNumber. Both it and
            // the directory reference live until the call returns.
            unsafe {
                self.0
                    .setResourceValue_forKey_error(Some(&yes), NSURLIsExcludedFromBackupKey)
            }
            .map_err(|_| io::Error::other("could not set backup property"))
        })
    }
}
