//! The inset on macOS: reading the webcam's pixel buffers and drawing into
//! the encoder's.

use objc2_core_media::CMSampleBuffer;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount, CVPixelBufferGetWidth,
};

use super::*;
use crate::capture::{matrix_tag, Locked, SampleTap};

impl SampleTap for InsetFeed {
    fn video(&self, sample: &CMSampleBuffer, _decoded: bool) -> bool {
        self.feed(|want, work| {
            // SAFETY: plain accessors on a sample buffer that stays alive for this call.
            let buf = unsafe { sample.image_buffer() }?;
            render_buffer(&buf, want, work)
        });
        false
    }

    fn audio(&self, _sample: &CMSampleBuffer) {}
}

/// One plane of a pixel buffer as a slice, or `None` if it is missing or
/// too small for `rows` rows of `row_bytes`.
///
/// # Safety
/// `base` and `stride` must describe a plane of a buffer that holds at
/// least `rows` rows and stays locked for reading for as long as the slice
/// is in use.
unsafe fn plane<'a>(base: *const u8, stride: usize, rows: usize, row_bytes: usize) -> Option<&'a [u8]> {
    if base.is_null() || stride < row_bytes || rows == 0 {
        return None;
    }
    // The last row is not counted at full stride: nothing promises padding after it.
    Some(std::slice::from_raw_parts(base, stride * (rows - 1) + row_bytes))
}

/// Scale and crop a webcam's buffer to what the recording asked for.
fn render_buffer(buf: &CVPixelBuffer, want: Want, work: &mut Work) -> Option<InsetImage> {
    let (kind, full_range) = PixelLayout::of(CVPixelBufferGetPixelFormatType(buf))?;
    let (sw, sh) = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
    let matrix = matrix_tag(buf).unwrap_or(ColorMatrix::assumed(sh));
    let row_bytes = kind.row_bytes(sw);
    // SAFETY: the buffer is locked for reading until after `render` returns, and the slices made from
    // it do not leave this block. Each plane is asked for no more rows than CoreVideo reports it has.
    unsafe {
        let _lock = Locked::read(buf)?;
        let found = if kind == PixelLayout::Nv12 {
            let stride = [CVPixelBufferGetBytesPerRowOfPlane(buf, 0), CVPixelBufferGetBytesPerRowOfPlane(buf, 1)];
            let complete = CVPixelBufferGetPlaneCount(buf) >= 2
                && CVPixelBufferGetHeightOfPlane(buf, 0) >= sh
                && CVPixelBufferGetHeightOfPlane(buf, 1) >= sh.div_ceil(2);
            // Checked before any slice is made, so none claims rows a plane does not have.
            let luma = || plane(CVPixelBufferGetBaseAddressOfPlane(buf, 0) as *const u8, stride[0], sh, row_bytes);
            let chroma =
                || plane(CVPixelBufferGetBaseAddressOfPlane(buf, 1) as *const u8, stride[1], sh.div_ceil(2), row_bytes);
            if complete {
                luma().zip(chroma()).map(|(luma, chroma)| ([luma, chroma], stride))
            } else {
                None
            }
        } else {
            let stride = CVPixelBufferGetBytesPerRow(buf);
            plane(CVPixelBufferGetBaseAddress(buf) as *const u8, stride, sh, row_bytes)
                .map(|packed| ([packed, &[][..]], [stride, 0]))
        };
        let (planes, stride) = found?;
        render(&View { w: sw, h: sh, kind, planes, stride, matrix, full_range }, want, work)
    }
}

/// Copy one pixel buffer into another of the same format and size.
pub fn copy(src: &CVPixelBuffer, dst: &CVPixelBuffer) -> bool {
    // SAFETY: both buffers are locked for the duration. Each row copy is bounded by the smaller stride
    // and the smaller row count of the two.
    unsafe {
        let (Some(_src), Some(_dst)) = (Locked::read(src), Locked::write(dst)) else {
            return false;
        };
        let planes = CVPixelBufferGetPlaneCount(src);
        let mut ok = planes == CVPixelBufferGetPlaneCount(dst);
        let rows = |s: *const u8, ss: usize, d: *mut u8, ds: usize, h: usize| {
            if s.is_null() || d.is_null() {
                return false;
            }
            let n = ss.min(ds);
            for y in 0..h {
                std::ptr::copy_nonoverlapping(s.add(y * ss), d.add(y * ds), n);
            }
            true
        };
        if ok && planes == 0 {
            let h = CVPixelBufferGetHeight(src).min(CVPixelBufferGetHeight(dst));
            ok = rows(
                CVPixelBufferGetBaseAddress(src) as *const u8,
                CVPixelBufferGetBytesPerRow(src),
                CVPixelBufferGetBaseAddress(dst) as *mut u8,
                CVPixelBufferGetBytesPerRow(dst),
                h,
            );
        } else if ok {
            for p in 0..planes {
                let h = CVPixelBufferGetHeightOfPlane(src, p).min(CVPixelBufferGetHeightOfPlane(dst, p));
                ok &= rows(
                    CVPixelBufferGetBaseAddressOfPlane(src, p) as *const u8,
                    CVPixelBufferGetBytesPerRowOfPlane(src, p),
                    CVPixelBufferGetBaseAddressOfPlane(dst, p) as *mut u8,
                    CVPixelBufferGetBytesPerRowOfPlane(dst, p),
                    h,
                );
            }
        }
        ok
    }
}

/// Whether `stamp` can draw into this pixel format.
pub fn can_stamp(format: u32) -> bool {
    matches!(PixelLayout::of(format), Some((PixelLayout::Nv12 | PixelLayout::Uyvy | PixelLayout::Yuyv, _)))
}

/// Draw the inset into a frame. See `stamp`.
pub fn stamp_buffer(buf: &CVPixelBuffer, image: &InsetImage, x0: usize, y0: usize) {
    let Some((kind, _)) = PixelLayout::of(CVPixelBufferGetPixelFormatType(buf)) else {
        return;
    };
    let Some(_lock) = Locked::write(buf) else {
        return;
    };
    let (w, h) = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
    // SAFETY: the buffer is locked for writing until this returns, and each slice covers the rows
    // and stride CoreVideo reports for its own plane, so the two do not overlap.
    unsafe {
        let plane = |i: usize| {
            let (stride, rows) = (CVPixelBufferGetBytesPerRowOfPlane(buf, i), CVPixelBufferGetHeightOfPlane(buf, i));
            let base = CVPixelBufferGetBaseAddressOfPlane(buf, i) as *mut u8;
            (std::slice::from_raw_parts_mut(base, stride * rows), stride)
        };
        let ((first, stride), (second, chroma_stride)) = if kind == PixelLayout::Nv12 {
            (plane(0), plane(1))
        } else {
            let stride = CVPixelBufferGetBytesPerRow(buf);
            let base = CVPixelBufferGetBaseAddress(buf) as *mut u8;
            ((std::slice::from_raw_parts_mut(base, stride * h), stride), (&mut [][..], 0))
        };
        let mut canvas = Canvas { w, h, kind, planes: [first, second], stride: [stride, chroma_stride] };
        stamp(&mut canvas, image, x0, y0);
    }
}

#[cfg(test)]
mod tests {
    use std::ptr::NonNull;

    use objc2_core_foundation::CFRetained;
    use objc2_core_video::CVPixelBufferCreate;

    use super::*;
    use crate::inset::tests::{want_at, LAYOUTS};

    /// A pixel buffer of one flat grey, made the way CoreVideo lays it out.
    fn grey_buffer(format: &[u8; 4], w: usize, h: usize) -> CFRetained<CVPixelBuffer> {
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: plain creation with no attributes. `out` is a live local to write the result to,
        // and on success it holds an owned reference, which `CFRetained` takes over.
        let buf = unsafe {
            let status = CVPixelBufferCreate(None, w, h, u32::from_be_bytes(*format), None, NonNull::from(&mut out));
            assert_eq!(status, 0);
            CFRetained::from_raw(NonNull::new(out).unwrap())
        };
        // SAFETY: the buffer is locked for writing, and each fill covers the rows and stride
        // CoreVideo reports for that plane.
        unsafe {
            let _lock = Locked::write(&buf).unwrap();
            if CVPixelBufferGetPlaneCount(&buf) == 0 {
                let len = CVPixelBufferGetBytesPerRow(&buf) * CVPixelBufferGetHeight(&buf);
                std::ptr::write_bytes(CVPixelBufferGetBaseAddress(&buf) as *mut u8, 128, len);
            }
            for p in 0..CVPixelBufferGetPlaneCount(&buf) {
                let len = CVPixelBufferGetBytesPerRowOfPlane(&buf, p) * CVPixelBufferGetHeightOfPlane(&buf, p);
                std::ptr::write_bytes(CVPixelBufferGetBaseAddressOfPlane(&buf, p) as *mut u8, 128, len);
            }
        }
        buf
    }

    #[test]
    fn render_reads_real_pixel_buffers_and_reuses_its_mask() {
        let mut work = Work::default();
        for format in LAYOUTS {
            // An odd height, so NV12's chroma plane has a row more than half the luma's.
            let buf = grey_buffer(format, 64, 37);
            let want = Want { round: true, full_range: true, ..want_at(32, 18) };
            let image = render_buffer(&buf, want, &mut work).unwrap();
            let (kind, full) = PixelLayout::of(u32::from_be_bytes(*format)).unwrap();
            // Untagged and under 720 lines, so the source is taken as BT.601.
            let grey = if kind == PixelLayout::Bgra {
                [128.0 / 255.0; 3]
            } else {
                to_rgb([128.0; 3], ColorMatrix::Bt601, full)
            };
            let [y, cb, cr] = from_rgb(grey, want.matrix, want.full_range);
            assert_eq!((image.w, image.h), (32, 18));
            assert!(image.y.iter().all(|v| *v == y), "{kind:?} luma");
            assert!(image.cb.iter().all(|v| *v == cb) && image.cr.iter().all(|v| *v == cr), "{kind:?} chroma");
            // The mask is the one made for the first frame of this size.
            let again = render_buffer(&buf, want, &mut work).unwrap();
            assert!(Arc::ptr_eq(image.alpha.as_ref().unwrap(), again.alpha.as_ref().unwrap()));
            assert_eq!(**image.alpha.as_ref().unwrap(), disc(32, 18));
            let resized = render_buffer(&buf, Want { round: true, ..want_at(48, 26) }, &mut work).unwrap();
            assert_eq!(resized.alpha.as_ref().unwrap().len(), 48 * 26);
            assert!(render_buffer(&buf, Want { round: false, ..want }, &mut work).unwrap().alpha.is_none());
        }
    }
}
