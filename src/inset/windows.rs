use super::{render, InsetFeed, View};
use crate::capture::{AudioBlock, Frame, SampleTap};

impl SampleTap for InsetFeed {
    fn video(&self, frame: &Frame) {
        let info = &frame.info;
        self.feed(|want, work| {
            frame.with_planes(|planes| {
                let view = View {
                    w: info.width as usize,
                    h: info.height as usize,
                    kind: info.layout,
                    planes: [planes[0].data, planes.get(1).map_or(&[][..], |p| p.data)],
                    stride: [planes[0].stride, planes.get(1).map_or(0, |p| p.stride)],
                    matrix: info.matrix,
                    full_range: info.full_range,
                };
                render(&view, want, work)
            })?
        });
    }

    fn audio(&self, _block: AudioBlock) {}
}
