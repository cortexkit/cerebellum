use super::*;
use crate::writability::namespace_diagnostics::{filtered_namespace_writability, trace_access};
use crate::writability::InstallWritability;
use std::os::windows::io::OwnedHandle;

pub(crate) fn filtered_writability(
    namespace: &ImageNamespace<'_>,
    token: &OwnedHandle,
    executable: bool,
) -> InstallWritability {
    filtered_namespace_writability(
        token,
        &namespace.ancestors,
        namespace.image.file(),
        executable,
    )
}

pub(crate) fn trace_image(
    label: &str,
    file: &LockedImageFile,
    filtered: &OwnedHandle,
) -> Option<InstallWritability> {
    let namespace = match file.read_device_namespace(|step, component, error| {
        println!("protected-path {label}: failed at {step} {component:?}: {error:?}");
    }) {
        Ok(namespace) => namespace,
        Err(_) => return None,
    };
    println!(
        "protected-path {label}: final path and no-reparse walk succeeded: {:?}",
        namespace.provider_path
    );

    let volume = namespace.read_volume(|step, error| {
        println!("protected-path {label}: volume read failed at {step}: {error:?}");
    });
    match volume {
        Ok(volume) => {
            let device = device_information(&namespace.ancestors[0]);
            match device {
                Ok(device) => println!(
                    "protected-path {label}: volume fixed_local={} filesystem={} device_type={:#x} characteristics={:#x}",
                    volume.fixed_local, volume.filesystem, device.device_type, device.characteristics
                ),
                Err(error) => println!("protected-path {label}: repeat volume device read failed: {error:?}"),
            }
        }
        Err(error) => println!("protected-path {label}: volume reading unavailable: {error:?}"),
    }
    let elevated = namespace
        .executable_namespace_access(&DesktopAclToken::current().unwrap())
        .measured_writability();
    let filtered_result = filtered_writability(&namespace, filtered, true);
    println!("protected-path {label}: current={elevated:?} chrome-filtered={filtered_result:?}");
    trace_access(label, &namespace.ancestors, file.file(), true);
    Some(filtered_result)
}
