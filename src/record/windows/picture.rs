//! Frames made ready for the encoder: NV12 at ordinary limited range, which
//! is what hardware encoders take, in buffers that are used again.

use rayon::prelude::*;
use windows::core::Interface;
use windows::Win32::Media::MediaFoundation::{IMFMediaBuffer, MFCreateAlignedMemoryBuffer, MF_64_BYTE_ALIGNMENT};

use super::encoder::Picture;
use super::{expand_chroma, expand_luma};
use crate::capture::{init, Frame, PixelLayout, Plane, Shared};

/// Buffers for pictures of one size.
#[derive(Default)]
pub struct Pool {
    all: Vec<Shared<IMFMediaBuffer>>,
    bytes: usize,
}

/// How many hold a buffer, the caller among them.
fn holders(buffer: &IMFMediaBuffer) -> u32 {
    let table = &buffer.vtable().base__;
    // SAFETY: a reference is taken and given straight back on a live object, which tells how
    // many remain.
    unsafe {
        (table.AddRef)(buffer.as_raw());
        (table.Release)(buffer.as_raw())
    }
}

/// Buffers kept for the next frames while nothing uses them.
const IDLE: usize = 6;

impl Pool {
    /// A buffer of `bytes` that no encoder holds any more, filled by `fill`.
    pub fn picture(&mut self, bytes: usize, fill: impl FnOnce(&mut [u8])) -> windows::core::Result<Picture> {
        if self.bytes != bytes {
            self.all.clear();
            self.bytes = bytes;
        }
        // Many are needed while an encoder opens, and few after that.
        let mut idle = 0;
        self.all.retain(|buffer| {
            idle += usize::from(holders(buffer) == 1);
            idle <= IDLE || holders(buffer) != 1
        });
        let buffer = match self.all.iter().find(|buffer| holders(buffer) == 1) {
            Some(buffer) => (**buffer).clone(),
            None => {
                init();
                // SAFETY: makes an object, and says that all of it is in use.
                let buffer = unsafe {
                    let buffer = MFCreateAlignedMemoryBuffer(bytes as u32, MF_64_BYTE_ALIGNMENT)?;
                    buffer.SetCurrentLength(bytes as u32)?;
                    buffer
                };
                self.all.push(Shared(buffer.clone()));
                buffer
            }
        };
        // SAFETY: the buffer is `bytes` long, and nothing but the pool holds it, so nothing else
        // reads or writes it while it is locked here.
        unsafe {
            let mut start = std::ptr::null_mut();
            buffer.Lock(&mut start, None, None)?;
            fill(std::slice::from_raw_parts_mut(start, bytes));
            buffer.Unlock()?;
        }
        Ok(Picture::new(Shared(buffer)))
    }
}

/// How the code values of a frame become those of the file.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Range {
    /// They are limited range already.
    Same,
    /// Limited range was packed into itself once more on the way. See
    /// `video::Levels::LimitedTwice`.
    Expand,
    /// They use the full range.
    FromFull,
}

#[inline(always)]
fn limit_luma(v: u8) -> u8 {
    ((u32::from(v) * 219 * 257 + 16 * 65_536 + 32_768) >> 16) as u8
}

#[inline(always)]
fn limit_chroma(v: u8) -> u8 {
    (((i32::from(v) - 128) * 224 * 257 + 128 * 65_536 + 32_768) >> 16) as u8
}

/// Bytes an NV12 picture takes.
pub fn nv12_bytes(width: usize, height: usize) -> usize {
    width * height + width * height.div_ceil(2)
}

/// Write `frame` into `out` as NV12. `false` for a layout there is no
/// conversion for, which no device is opened in.
pub fn to_nv12(frame: &Frame, range: Range, out: &mut [u8]) -> bool {
    let (width, height, layout) = (frame.info.width as usize, frame.info.height as usize, frame.info.layout);
    let convert = |planes: &[Plane]| match range {
        Range::Same => convert(layout, planes, width, height, out, |v| v, |v| v),
        Range::Expand => convert(layout, planes, width, height, out, expand_luma, expand_chroma),
        Range::FromFull => convert(layout, planes, width, height, out, limit_luma, limit_chroma),
    };
    frame.with_planes(convert).unwrap_or(false)
}

/// Rows each core is given at a time.
const BAND: usize = 64;

#[inline(always)]
fn convert(
    layout: PixelLayout,
    planes: &[Plane],
    width: usize,
    height: usize,
    out: &mut [u8],
    luma: impl Fn(u8) -> u8 + Sync,
    chroma: impl Fn(u8) -> u8 + Sync,
) -> bool {
    let (y_out, c_out) = out.split_at_mut(width * height);
    let bands = y_out.par_chunks_mut(width * BAND).zip(c_out.par_chunks_mut(width * BAND / 2)).enumerate();
    // Where in four bytes the two lumas, Cb and Cr are.
    let order = match layout {
        PixelLayout::Nv12 => {
            bands.for_each(|(band, (ys, cs))| {
                let first = band * BAND;
                for (i, to) in ys.chunks_exact_mut(width).enumerate() {
                    let from = &planes[0].data[(first + i) * planes[0].stride..][..width];
                    to.iter_mut().zip(from).for_each(|(to, from)| *to = luma(*from));
                }
                for (i, to) in cs.chunks_exact_mut(width).enumerate() {
                    let from = &planes[1].data[(first / 2 + i) * planes[1].stride..][..width];
                    to.iter_mut().zip(from).for_each(|(to, from)| *to = chroma(*from));
                }
            });
            return true;
        }
        PixelLayout::Yuyv => [0, 2, 1, 3],
        PixelLayout::Uyvy => [1, 3, 0, 2],
        PixelLayout::Bgra => return false,
    };
    let [y0, y1, cb, cr] = order;
    let source = &planes[0];
    bands.for_each(|(band, (ys, cs))| {
        for (i, (ys, cs)) in ys.chunks_mut(width * 2).zip(cs.chunks_exact_mut(width)).enumerate() {
            let y = band * BAND + i * 2;
            let line = |y: usize| &source.data[y * source.stride..][..width * 2];
            // An odd last row is averaged with itself.
            let (top, bottom) = (line(y), line((y + 1).min(height - 1)));
            for (row, to) in [top, bottom].into_iter().zip(ys.chunks_exact_mut(width)) {
                for (to, from) in to.chunks_exact_mut(2).zip(row.chunks_exact(4)) {
                    (to[0], to[1]) = (luma(from[y0]), luma(from[y1]));
                }
            }
            for ((to, a), b) in cs.chunks_exact_mut(2).zip(top.chunks_exact(4)).zip(bottom.chunks_exact(4)) {
                let mean = |i: usize| chroma((u16::from(a[i]) + u16::from(b[i])).div_ceil(2) as u8);
                (to[0], to[1]) = (mean(cb), mean(cr));
            }
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{ColorMatrix, FrameInfo, Ticks};
    use std::time::Instant;

    fn frame(layout: PixelLayout, width: u32, height: u32, data: Vec<u8>) -> Frame {
        let info = FrameInfo {
            width,
            height,
            layout,
            full_range: false,
            matrix: ColorMatrix::Bt709,
            decoded: false,
            normalized: false,
            pts: 0.0,
            arrived: Instant::now(),
        };
        Frame::from_pixels(info, Ticks(0), data)
    }

    fn convert(frame: &Frame, range: Range) -> Vec<u8> {
        let mut out = vec![0; nv12_bytes(frame.info.width as usize, frame.info.height as usize)];
        assert!(to_nv12(frame, range, &mut out));
        out
    }

    #[test]
    fn packed_pictures_share_chroma_between_rows() {
        let yuyv = vec![1, 100, 2, 200, 3, 110, 4, 210, 5, 103, 6, 201, 7, 110, 8, 211];
        let uyvy = yuyv.chunks_exact(2).flat_map(|p| [p[1], p[0]]).collect();
        for (layout, data) in [(PixelLayout::Yuyv, yuyv), (PixelLayout::Uyvy, uyvy)] {
            let out = convert(&frame(layout, 4, 2, data), Range::Same);
            assert_eq!(out, [1, 2, 3, 4, 5, 6, 7, 8, 102, 201, 110, 211], "{layout:?}");
        }
    }

    #[test]
    fn bands_meet_without_a_seam() {
        let (w, h) = (16usize, 200usize);
        let data: Vec<u8> = (0..h).flat_map(|y| (0..w * 2).map(move |x| (y * 3 + x * 7) as u8)).collect();
        let out = convert(&frame(PixelLayout::Yuyv, w as u32, h as u32, data.clone()), Range::Same);
        for y in 0..h {
            for x in 0..w {
                assert_eq!(out[y * w + x], data[y * w * 2 + x * 2], "{x},{y}");
            }
        }
        let nv12: Vec<u8> = (0..nv12_bytes(w, h)).map(|i| (i * 31 % 251) as u8).collect();
        assert_eq!(convert(&frame(PixelLayout::Nv12, w as u32, h as u32, nv12.clone()), Range::Same), nv12);
    }

    #[test]
    fn levels_land_where_the_file_says_they_are() {
        let flat = |y: u8, c: u8| frame(PixelLayout::Nv12, 2, 2, vec![y, y, y, y, c, c]);
        let ends = |out: Vec<u8>| (out[0], out[4]);
        assert_eq!(ends(convert(&flat(0, 0), Range::FromFull)), (16, 16));
        assert_eq!(ends(convert(&flat(255, 255), Range::FromFull)), (235, 240));
        assert_eq!(ends(convert(&flat(128, 128), Range::FromFull)), (126, 128));
        // Black and white of a signal packed into limited range twice.
        assert_eq!(ends(convert(&flat(30, 128), Range::Expand)), (16, 128));
        assert_eq!(ends(convert(&flat(218, 128), Range::Expand)), (235, 128));
    }

    #[test]
    fn a_buffer_comes_back_once_nobody_holds_it() {
        let mut pool = Pool::default();
        let first = pool.picture(64, |b| b.fill(1)).unwrap();
        let second = pool.picture(64, |b| b.fill(2)).unwrap();
        assert_eq!(pool.all.len(), 2);
        let encoder = (**first).clone();
        drop((first, second));
        let _third = pool.picture(64, |_| {}).unwrap();
        assert_eq!(pool.all.len(), 2);
        let _fourth = pool.picture(64, |_| {}).unwrap();
        assert_eq!(pool.all.len(), 3, "one is still in the encoder's hands");
        drop(encoder);
        pool.picture(128, |_| {}).unwrap();
        assert_eq!(pool.all.len(), 1);
    }
}
