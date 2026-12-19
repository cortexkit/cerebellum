//! Read the device namespace of a retained image, without traversing reparses.

use crate::identity::{
    ambiguous_component, attribute_tag, check_attribute_kind, final_path, open_relative_component,
};
use crate::writability::{inspect_image, DesktopAclToken, ImageWritability, NamespaceAccessFacts};
use crate::{file_identity, LockedImageFile};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::PathBuf;
use std::ptr::null_mut;
use windows_sys::Wdk::Storage::FileSystem::{
    FileFsDeviceInformation, NtQueryVolumeInformationFile,
};
use windows_sys::Win32::{
    Foundation::RtlNtStatusToDosError,
    Storage::FileSystem::{
        GetVolumeInformationByHandleW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, READ_CONTROL,
        SYNCHRONIZE, VOLUME_NAME_NT,
    },
    System::IO::IO_STATUS_BLOCK,
};

const GLOBAL_ROOT: &str = r"\\?\GLOBALROOT";
const DIRECTORY_ACCESS: u32 = FILE_TRAVERSE | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE;
const DIRECTORY_SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

#[derive(Debug)]
pub struct ImageNamespace<'a> {
    pub(crate) image: &'a LockedImageFile,
    pub(crate) provider_path: PathBuf,
    ancestors: Vec<File>,
    leaf: File,
}

#[derive(Debug)]
pub struct ImageVolume {
    pub fixed_local: bool,
    pub filesystem: String,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl LockedImageFile {
    /// Walk the normalized path of the held file from its global device root.
    /// The walked leaf must name the same file as the original handle.
    pub fn device_namespace(&self) -> io::Result<ImageNamespace<'_>> {
        self.read_device_namespace(|_step, _, _error| {
            crate::desk_note!(_step, "{_error:?}");
        })
    }

    /// The walk `device_namespace` makes, passing each failing step to
    /// `observe` with the path component it was reading. Component names can
    /// hold user names, so only a caller whose image sits in Windows' own
    /// package folders should record them.
    pub fn device_namespace_observed(
        &self,
        observe: impl FnMut(&'static str, &str, &io::Error),
    ) -> io::Result<ImageNamespace<'_>> {
        self.read_device_namespace(observe)
    }

    fn read_device_namespace(
        &self,
        mut observe_error: impl FnMut(&'static str, &str, &io::Error),
    ) -> io::Result<ImageNamespace<'_>> {
        let native = final_path(self.file(), VOLUME_NAME_NT)
            .inspect_err(|error| observe_error("held image final NT path", "", error))?;
        let (device, mut names) = native_components(&native)
            .inspect_err(|error| observe_error("final NT path shape", &native, error))?;
        let root_name = format!("{GLOBAL_ROOT}\\Device\\{device}\\");
        let root = OpenOptions::new()
            .access_mode(DIRECTORY_ACCESS)
            .share_mode(DIRECTORY_SHARE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&root_name)
            .inspect_err(|error| observe_error("open device root", &root_name, error))?;
        namespace_attributes(&root, true)
            .inspect_err(|error| observe_error("root attributes/reparse", &root_name, error))?;
        let mut ancestors = vec![root];
        while let Some(name) = names.next() {
            let parent = ancestors.last().expect("the device root is retained");
            if names.peek().is_some() {
                let directory =
                    open_relative_component(parent, name, DIRECTORY_ACCESS, DIRECTORY_SHARE)
                        .inspect_err(|error| observe_error("open ancestor", name, error))?;
                namespace_attributes(&directory, true).inspect_err(|error| {
                    observe_error("ancestor attributes/reparse", name, error)
                })?;
                ancestors.push(directory);
            } else {
                let leaf = open_relative_component(
                    parent,
                    name,
                    FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                    FILE_SHARE_READ,
                )
                .inspect_err(|error| observe_error("open leaf", name, error))?;
                namespace_attributes(&leaf, false)
                    .inspect_err(|error| observe_error("leaf attributes/reparse", name, error))?;
                if file_identity(&leaf)
                    .inspect_err(|error| observe_error("leaf file ID", name, error))?
                    != file_identity(self.file())
                        .inspect_err(|error| observe_error("held image file ID", name, error))?
                    || final_path(&leaf, VOLUME_NAME_NT)
                        .inspect_err(|error| observe_error("leaf final NT path", name, error))?
                        != native
                {
                    let error = invalid();
                    observe_error("walked leaf differs from held file", name, &error);
                    return Err(error);
                }
                return Ok(ImageNamespace {
                    image: self,
                    provider_path: format!("{GLOBAL_ROOT}{native}").into(),
                    ancestors,
                    leaf,
                });
            }
        }
        let error = invalid();
        observe_error("no file component", &native, &error);
        Err(error)
    }

    /// Measure the executable and the direct contents of its load directory
    /// using the current process token. Failure to locate the directory does
    /// not turn a conclusive executable ACL reading into an unknown one.
    pub fn image_writability(&self) -> ImageWritability {
        let namespace = self.device_namespace().ok();
        inspect_image(
            self.file(),
            namespace.as_ref().and_then(|n| n.ancestors.last()),
        )
    }
}

fn namespace_attributes(file: &File, directory: bool) -> io::Result<()> {
    let tag = attribute_tag(file)?;
    check_attribute_kind(tag, directory).map_err(|reason| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{reason:?}; attributes={:#x} reparse_tag={:#x}",
                tag.FileAttributes, tag.ReparseTag
            ),
        )
    })
}

fn native_components(
    path: &str,
) -> io::Result<(&str, std::iter::Peekable<std::str::Split<'_, char>>)> {
    let (device, rest) = path
        .strip_prefix(r"\Device\")
        .and_then(|p| p.split_once('\\'))
        .ok_or_else(invalid)?;
    if !device.strip_prefix("HarddiskVolume").is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    }) || rest
        .split('\\')
        .any(|name| ambiguous_component(name) || name.encode_utf16().count() > 255)
    {
        return Err(invalid());
    }
    Ok((device, rest.split('\\').peekable()))
}

impl ImageNamespace<'_> {
    pub(crate) fn recheck_provider_file(&self) -> io::Result<()> {
        let named = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&self.provider_path)?;
        namespace_attributes(&named, false)?;
        let id = file_identity(self.image.file())?;
        if file_identity(&self.leaf)? != id || file_identity(&named)? != id {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn volume(&self) -> io::Result<ImageVolume> {
        self.read_volume(|_step, _error| {
            crate::desk_note!(_step, "{_error:?}");
        })
    }

    fn read_volume(
        &self,
        mut observe_error: impl FnMut(&'static str, &io::Error),
    ) -> io::Result<ImageVolume> {
        let mut filesystem = [0; 32];
        let root = &self.ancestors[0];
        // The root is held and the optional outputs are null; only the filesystem name is read.
        if unsafe {
            GetVolumeInformationByHandleW(
                root.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                filesystem.as_mut_ptr(),
                filesystem.len() as u32,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            observe_error("GetVolumeInformationByHandleW", &error);
            return Err(error);
        }
        let len = filesystem
            .iter()
            .position(|&ch| ch == 0)
            .ok_or_else(invalid)?;
        let filesystem = String::from_utf16(&filesystem[..len]).map_err(io::Error::other)?;
        let device = device_information(root)
            .inspect_err(|error| observe_error("NtQueryVolumeInformationFile", error))?;
        Ok(ImageVolume {
            fixed_local: device.device_type == FILE_DEVICE_DISK
                && device.characteristics & (FILE_REMOVABLE_MEDIA | FILE_REMOTE_DEVICE) == 0,
            filesystem,
        })
    }

    pub fn executable_namespace_access(&self, token: &DesktopAclToken) -> NamespaceAccessFacts {
        token.namespace_access_facts(&self.ancestors, self.image.file(), true)
    }

    /// The identity of each directory that holds the image, the device root
    /// first, read from the handles this walk retains.
    pub fn ancestor_identities(&self) -> io::Result<Vec<crate::FileIdentity>> {
        self.ancestors.iter().map(file_identity).collect()
    }

    /// The executable namespace reading, with the ancestor at
    /// `extra_load_directory` also checked for added files and folders, as
    /// the image's own folder is.
    pub fn executable_namespace_access_with_load_directory(
        &self,
        token: &DesktopAclToken,
        extra_load_directory: usize,
    ) -> NamespaceAccessFacts {
        token.namespace_access_facts_with_load_directory(
            &self.ancestors,
            self.image.file(),
            extra_load_directory,
        )
    }

    pub fn catalog_namespace_access(&self, token: &DesktopAclToken) -> NamespaceAccessFacts {
        token.namespace_access_facts(&self.ancestors, self.image.file(), false)
    }
}

#[cfg(test)]
pub(crate) mod diagnostics;

// FILE_FS_DEVICE_INFORMATION and device characteristics from WDK ntifs.h.
const FILE_DEVICE_DISK: u32 = 7;
const FILE_REMOVABLE_MEDIA: u32 = 0x01;
const FILE_REMOTE_DEVICE: u32 = 0x10;

#[repr(C)]
#[derive(Default)]
struct FileFsDeviceInformation {
    device_type: u32,
    characteristics: u32,
}

fn device_information(root: &File) -> io::Result<FileFsDeviceInformation> {
    let mut information = FileFsDeviceInformation::default();
    let mut result = IO_STATUS_BLOCK::default();
    // The root is held on a synchronous handle; both outputs have the required layout.
    let status = unsafe {
        NtQueryVolumeInformationFile(
            root.as_raw_handle(),
            &mut result,
            (&mut information as *mut FileFsDeviceInformation).cast(),
            size_of::<FileFsDeviceInformation>() as u32,
            FileFsDeviceInformation,
        )
    };
    if status != 0 {
        crate::desk_note!("NtQueryVolumeInformationFile", "NTSTATUS={status:#010x}");
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    Ok(information)
}
