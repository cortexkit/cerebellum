//! Read the program file of a running classic process, through the table of
//! what was already read from it.

use super::console_logon::ConsoleLogon;
use super::{
    classic_principal, read_fact, read_image_with, read_signature, refuse_shell_program, remaining,
    HeldLogon, IdentityError, ImageHash, ImageStamp, ReadImage, HELD_CATALOG_PROVEN,
};
use crate::platform::windows::identity::remembered::{prove_image, ImageReads, ImageTable};
use crate::platform::windows::identity::version::VersionFacts;
use crate::platform::windows::identity::Principal;
use cerebellum_windows::{
    desk_step, file_change_number, AuthenticodeFacts, FileIdentity, ImageNamespace, LockedImageFile,
};
use std::time::Instant;

type RunningImages = ImageTable<FileIdentity, ImageStamp, ImageFacts, ImageHash>;

static RUNNING_IMAGES: RunningImages = ImageTable::new();

/// What was read from a program file, and the signature Windows found for it.
#[derive(Clone)]
struct ImageFacts {
    image: ReadImage,
    signature: Option<AuthenticodeFacts>,
}

pub(super) struct RunningProgram {
    pub principal: Principal,
    pub version: VersionFacts,
    pub session_writable: bool,
}

struct LiveImage<'a> {
    file: &'a LockedImageFile,
    image_name: &'a str,
    deadline: Instant,
    allow_writable: bool,
    logon: &'a mut HeldLogon<ConsoleLogon>,
    namespace: Option<ImageNamespace<'a>>,
}

impl ImageReads for LiveImage<'_> {
    type File = FileIdentity;
    type Stamp = ImageStamp;
    type Contents = ReadImage;
    type Facts = ImageFacts;
    type Prefix = ImageHash;
    type Error = IdentityError;

    fn stamp(&mut self) -> Result<ImageStamp, IdentityError> {
        read_fact(desk_step!(
            "image.stamp",
            ImageStamp::read(self.file.read_only_handle())
        ))
    }

    fn change_number(&mut self) -> Option<i64> {
        desk_step!(
            "image.change_number",
            file_change_number(self.file.read_only_handle())
        )
        .ok()
        // Zero stands for a file without an entry in the change journal.
        .filter(|&number| number != 0)
    }

    fn contents(&mut self, prefix: &mut ImageHash) -> Result<ReadImage, IdentityError> {
        #[cfg(test)]
        tests::FILE_READS.set(tests::FILE_READS.get() + 1);
        let deadline = self.deadline;
        read_image_with(
            self.file,
            prefix,
            || Instant::now() < deadline,
            ImageStamp::read,
        )
    }

    fn folder_writable(&mut self) -> Result<bool, IdentityError> {
        remaining(self.deadline)?;
        let deadline = self.deadline;
        let logon = desk_step!(
            "signer.console_logon",
            self.logon
                .get(|| ConsoleLogon::read(deadline, HELD_CATALOG_PROVEN))
        )?;
        let namespace = read_fact(desk_step!(
            "signer.image.device_namespace",
            self.file.device_namespace()
        ))?;
        let writable = desk_step!(
            "signer.executable_namespace_writable",
            logon.executable_namespace_writable(&namespace, self.allow_writable)
        )?;
        self.namespace = Some(namespace);
        Ok(writable)
    }

    fn signature(&mut self, image: ReadImage) -> Result<ImageFacts, IdentityError> {
        remaining(self.deadline)?;
        let (Some(namespace), Some(logon)) = (&self.namespace, self.logon.held()) else {
            return Err(IdentityError::ReadingUnavailable);
        };
        let signature = desk_step!(
            "signer.read_target",
            read_signature(
                namespace,
                |catalog| logon.require_catalog_namespace(catalog),
                || Ok(())
            )
        )?;
        // Remember only a reading that names the program.
        classic_principal(signature.clone(), self.image_name, &image)?;
        Ok(ImageFacts { image, signature })
    }

    fn contents_of(facts: ImageFacts) -> ReadImage {
        facts.image
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn recheck_logon(&mut self) -> Result<(), IdentityError> {
        desk_step!(
            "signer.console_logon_recheck",
            self.logon.after_program(ConsoleLogon::recheck)
        )
    }

    fn out_of_time(error: &IdentityError) -> bool {
        matches!(
            error,
            IdentityError::Deadline | IdentityError::ImageHashDeadline
        )
    }
}

/// Read the program file that the process maps as its image. `file` is held
/// against writes, and `file_id` is its identity as the process maps it.
pub(super) fn read_running(
    pid: u32,
    generation: u64,
    file_id: FileIdentity,
    file: &LockedImageFile,
    image_name: &str,
    deadline: Instant,
    logon: &mut HeldLogon<ConsoleLogon>,
) -> Result<RunningProgram, IdentityError> {
    let mut reads = LiveImage {
        file,
        image_name,
        deadline,
        allow_writable: crate::platform::windows::identity::APP_IDENTITY_REVIEW.is_some(),
        logon,
        namespace: None,
    };
    let (facts, session_writable) =
        prove_image(&RUNNING_IMAGES, pid, generation, file_id, &mut reads).map_err(|error| {
            match error {
                IdentityError::ImageHashDeadline => IdentityError::Deadline,
                other => other,
            }
        })?;
    name_program(facts, image_name, session_writable)
}

/// Decide the program's identity. The rules run on every proof, also on
/// remembered facts.
fn name_program(
    facts: ImageFacts,
    image_name: &str,
    session_writable: bool,
) -> Result<RunningProgram, IdentityError> {
    refuse_shell_program(&facts.image.version)?;
    let principal = desk_step!(
        "image.classic_principal",
        classic_principal(facts.signature, image_name, &facts.image)
    )?;
    Ok(RunningProgram {
        principal,
        version: facts.image.version,
        session_writable,
    })
}

#[cfg(test)]
mod tests;
