//! Bind the AT-SPI focus to the X11 client that will receive the key.

use cerebellum_linux::x11::Rect;

use super::Target;
use crate::platform::linux::{kernel_generation, pointer::client_geometry};

pub(in crate::platform::linux) const UNREADABLE: &str = "focus_unreadable";

pub(super) fn require_client(target: &Target<'_>) -> Result<(), &'static str> {
    let x = &target.seat.connection;
    let focus = x.input_focus().map_err(|_| UNREADABLE)?.ok_or(UNREADABLE)?;
    let xid = target.window.id;
    let mask = x.resource_id_mask();
    let base = xid & !mask;
    let focus_base = focus & !mask;
    let target_owner = x.resource_client(xid);
    let focus_owner = if focus == xid {
        target_owner
    } else {
        x.resource_client(focus)
    };
    // A reparented window can be inside the target and share its process, but
    // XTEST delivers to the focused X client, not to the app's process ID.
    #[cfg(feature = "desk-probe")]
    cerebellum_linux::desk_trace::note(
        "keyboard",
        "under-grab X focus client",
        format_args!(
            "target={xid:#x} base={base:#x} XRes={target_owner:?}; focus={focus:#x} base={focus_base:#x} XRes={focus_owner:?}"
        ),
    );
    (mask != 0 && base == focus_base && target_owner == Ok(base) && focus_owner == Ok(base))
        .then_some(())
        .ok_or(UNREADABLE)
}

pub(super) fn require_window(
    target: &Target<'_>,
    extents: Option<(i32, i32, i32, i32)>,
) -> Result<(), &'static str> {
    if let Some(extents) = extents {
        let client = client_geometry(&target.seat.connection, target.window.id, target.grant)
            .map_err(|_| UNREADABLE)?;
        #[cfg(feature = "desk-probe")]
        cerebellum_linux::desk_trace::note(
            "keyboard",
            "under-grab AT-SPI screen extents and X client geometry",
            format_args!("extents={extents:?} client={client:?}"),
        );
        return contains(client, extents).then_some(()).ok_or(UNREADABLE);
    }
    require_only_mapped_window(target)
}

fn contains(client: Rect, (x, y, width, height): (i32, i32, i32, i32)) -> bool {
    // A few pixels allow for rounding and edges without using the WM frame.
    const SLOP: i64 = 3;
    let (left, top) = (i64::from(client.x), i64::from(client.y));
    let (x, y) = (i64::from(x), i64::from(y));
    x >= left - SLOP
        && y >= top - SLOP
        && x + i64::from(width) <= left + i64::from(client.width) + SLOP
        && y + i64::from(height) <= top + i64::from(client.height) + SLOP
}

fn require_only_mapped_window(target: &Target<'_>) -> Result<(), &'static str> {
    let x = &target.seat.connection;
    let generation = (
        target.grant.pid,
        kernel_generation(&target.grant.process_generation_evidence),
    );
    let mut found = false;
    for window in x.client_windows().map_err(|_| UNREADABLE)? {
        let pid = x
            .owner_pid(window)
            .map_err(|_| UNREADABLE)?
            .ok_or(UNREADABLE)?;
        if pid != generation.0 || !x.window_mapped(window).map_err(|_| UNREADABLE)? {
            continue;
        }
        if x.window_generation(window).map_err(|_| UNREADABLE)? != generation {
            return Err(UNREADABLE);
        }
        if found || window != target.window.id {
            #[cfg(feature = "desk-probe")]
            cerebellum_linux::desk_trace::note(
                "keyboard",
                "under-grab ambiguous mapped windows without AT-SPI extents",
                format_args!(
                    "target={:#x} unexpected_client={window:#x}",
                    target.window.id
                ),
            );
            return Err(UNREADABLE);
        }
        found = true;
    }
    found.then_some(()).ok_or(UNREADABLE)
}
