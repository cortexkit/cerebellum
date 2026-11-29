use super::*;
use crate::writability::namespace_diagnostics::trace_access;

pub(crate) fn trace_image(label: &str, file: &LockedImageFile) {
    let namespace = match file.read_device_namespace(|step, component, error| {
        println!("protected-path {label}: failed at {step} {component:?}: {error:?}");
    }) {
        Ok(namespace) => namespace,
        Err(_) => return,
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
    println!(
        "protected-path {label}: ancestor evaluation={:?}",
        namespace.ancestor_writability()
    );
    trace_access(label, &namespace.ancestors, file.file());
}
