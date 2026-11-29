//! Read the device namespace of a retained image, without traversing reparses.

use crate::identity::{ambiguous_component, check_attributes, final_path, open_relative_component};
use crate::writability::{inspect_ancestors, inspect_image, ImageWritability, InstallWritability};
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
        let native = final_path(self.file(), VOLUME_NAME_NT)?;
        let (device, mut names) = native_components(&native)?;
        let root = OpenOptions::new()
            .access_mode(DIRECTORY_ACCESS)
            .share_mode(DIRECTORY_SHARE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(format!("{GLOBAL_ROOT}\\Device\\{device}\\"))?;
        check_attributes(&root, true).map_err(|_| invalid())?;
        let mut ancestors = vec![root];
        while let Some(name) = names.next() {
            let parent = ancestors.last().expect("the device root is retained");
            if names.peek().is_some() {
                let directory =
                    open_relative_component(parent, name, DIRECTORY_ACCESS, DIRECTORY_SHARE)?;
                check_attributes(&directory, true).map_err(|_| invalid())?;
                ancestors.push(directory);
            } else {
                let leaf = open_relative_component(
                    parent,
                    name,
                    FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                    FILE_SHARE_READ,
                )?;
                check_attributes(&leaf, false).map_err(|_| invalid())?;
                if file_identity(&leaf)? != file_identity(self.file())?
                    || final_path(&leaf, VOLUME_NAME_NT)? != native
                {
                    return Err(invalid());
                }
                return Ok(ImageNamespace {
                    image: self,
                    provider_path: format!("{GLOBAL_ROOT}{native}").into(),
                    ancestors,
                });
            }
        }
        Err(invalid())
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
    pub fn volume(&self) -> io::Result<ImageVolume> {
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
            return Err(io::Error::last_os_error());
        }
        let len = filesystem
            .iter()
            .position(|&ch| ch == 0)
            .ok_or_else(invalid)?;
        let filesystem = String::from_utf16(&filesystem[..len]).map_err(io::Error::other)?;
        let device = device_information(root)?;
        Ok(ImageVolume {
            fixed_local: device.device_type == FILE_DEVICE_DISK
                && device.characteristics & (FILE_REMOVABLE_MEDIA | FILE_REMOTE_DEVICE) == 0,
            filesystem,
        })
    }

    pub fn ancestor_writability(&self) -> InstallWritability {
        inspect_ancestors(&self.ancestors)
    }
}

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
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    Ok(information)
}
