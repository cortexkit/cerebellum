use super::{fs, AppIdentityUnproven, Refusal};

pub(super) fn with_initial_id_maps<T>(
    read: impl FnOnce(&[u8], &[u8]) -> Result<T, Refusal>,
) -> Result<T, Refusal> {
    let uid_map = fs::read("/proc/self/uid_map").map_err(|_| AppIdentityUnproven)?;
    let gid_map = fs::read("/proc/self/gid_map").map_err(|_| AppIdentityUnproven)?;
    read(&uid_map, &gid_map)
}

pub(super) fn check_id_maps(uid_map: &[u8], gid_map: &[u8]) -> Result<(), Refusal> {
    for map in [uid_map, gid_map] {
        if !map.strip_suffix(b"\n").is_some_and(|line| {
            line.split(|byte| matches!(byte, b' ' | b'\t'))
                .filter(|field| !field.is_empty())
                .eq([b"0".as_slice(), b"0", b"4294967295"])
        }) {
            return Err(AppIdentityUnproven);
        }
    }
    Ok(())
}
