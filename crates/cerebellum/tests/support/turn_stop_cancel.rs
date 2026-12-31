use subc_protocol::{Frame, FrameType};

pub fn cancel(request: &Frame) -> Frame {
    Frame::build_with_version(
        request.header.ver,
        FrameType::Cancel,
        request.header.flags,
        request.header.channel,
        request.header.epoch,
        request.header.corr,
        Vec::new(),
    )
    .unwrap()
}
