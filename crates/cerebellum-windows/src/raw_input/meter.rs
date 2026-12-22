//! Per-packet timing of the pump's own `WM_INPUT` work, for attended desk
//! probes and the hosted measurement only. Release builds never compile it.
//!
//! The pump stores `QueryPerformanceCounter` differences into fixed slots
//! with atomic stores, so measuring adds no allocation or lock to the path it
//! measures.

use super::readings::Packet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering::*};

const SLOTS: usize = 16_384;
const EMPTY: u8 = 0;

static ARMED: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicUsize = AtomicUsize::new(0);
static KIND: [AtomicU8; SLOTS] = [const { AtomicU8::new(EMPTY) }; SLOTS];
static READ: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];
static HANDLED: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];

/// How the pump sorted one timed packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SampledPacket {
    Ours,
    Untagged,
    Echo,
    /// The packet's contents could not be read.
    Unread,
}

/// One timed `WM_INPUT`, in `QueryPerformanceCounter` ticks from the pump's
/// first tick for that message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SinkSample {
    pub mouse: bool,
    pub packet: SampledPacket,
    /// Until the packet was copied out and sorted.
    pub read_ticks: u32,
    /// Until default cleanup returned and every store was done.
    pub handled_ticks: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SinkMeterReading {
    pub samples: Vec<SinkSample>,
    /// Packets timed after every slot was full.
    pub overflowed: usize,
}

pub(super) fn armed() -> bool {
    ARMED.load(Relaxed)
}

pub(super) fn arm() {
    ARMED.store(false, Release);
    for kind in &KIND {
        kind.store(EMPTY, Relaxed);
    }
    NEXT.store(0, Release);
    ARMED.store(true, Release);
}

pub(super) fn take() -> SinkMeterReading {
    ARMED.store(false, Release);
    let taken = NEXT.load(Acquire);
    let samples = (0..taken.min(SLOTS))
        .filter_map(|slot| {
            // A packet still being stored when the meter stopped has no kind yet.
            let (mouse, packet) = unpack(KIND[slot].load(Acquire))?;
            Some(SinkSample {
                mouse,
                packet,
                read_ticks: READ[slot].load(Relaxed),
                handled_ticks: HANDLED[slot].load(Relaxed),
            })
        })
        .collect();
    SinkMeterReading {
        samples,
        overflowed: taken.saturating_sub(SLOTS),
    }
}

pub(super) fn sample(start: u64, read: u64, handled: u64, packet: Option<(bool, Packet)>) {
    let slot = NEXT.fetch_add(1, AcqRel);
    if slot >= SLOTS {
        return;
    }
    let ticks = |end: u64| u32::try_from(end.saturating_sub(start)).unwrap_or(u32::MAX);
    READ[slot].store(ticks(read), Relaxed);
    HANDLED[slot].store(ticks(handled), Relaxed);
    KIND[slot].store(pack(packet), Release);
}

fn pack(packet: Option<(bool, Packet)>) -> u8 {
    let Some((mouse, packet)) = packet else {
        return 4;
    };
    let base = match packet {
        Packet::Ours => 1,
        Packet::Untagged => 2,
        Packet::Echo(_) => 3,
    };
    base | if mouse { 0x10 } else { 0 }
}

fn unpack(kind: u8) -> Option<(bool, SampledPacket)> {
    let packet = match kind & 0x0f {
        1 => SampledPacket::Ours,
        2 => SampledPacket::Untagged,
        3 => SampledPacket::Echo,
        4 => SampledPacket::Unread,
        _ => return None,
    };
    Some((kind & 0x10 != 0, packet))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_input_meter_kind_round_trips_and_empty_slots_are_skipped() {
        for mouse in [false, true] {
            for (packet, sampled) in [
                (Packet::Ours, SampledPacket::Ours),
                (Packet::Untagged, SampledPacket::Untagged),
                (Packet::Echo(3), SampledPacket::Echo),
            ] {
                assert_eq!(unpack(pack(Some((mouse, packet)))), Some((mouse, sampled)));
            }
        }
        assert_eq!(unpack(pack(None)), Some((false, SampledPacket::Unread)));
        assert_eq!(unpack(EMPTY), None);
    }
}
