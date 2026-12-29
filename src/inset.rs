//! The webcam inset as it goes into a recording.
//!
//! The screen draws the inset on the GPU. A recording carries the device's
//! own frames and never visits the screen, so the inset is drawn into those
//! frames here: the webcam's capture queue scales its newest frame to the
//! size the recording needs, in the recording's own colour encoding, and the
//! recorder stamps that onto a copy of each frame before it is encoded.

use std::sync::Arc;

use objc2_core_media::CMSampleBuffer;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use parking_lot::Mutex;

use crate::capture::{matrix_tag, ColorMatrix, SampleTap};

/// Where the inset sits, as the UI describes it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct InsetSpec {
    /// x, y, w, h as fractions of the recorded frame.
    pub rect: [f32; 4],
    /// Shape of the inset as the viewer sees it. Differs from the pixel
    /// shape when the recording is anamorphic.
    pub aspect: f32,
    pub mirror: bool,
    /// Framing within the camera's picture; see `video::crop_window`.
    pub zoom: f32,
    pub pan: [f32; 2],
    /// Clip to a circle.
    pub round: bool,
}

/// What the recorder needs the webcam side to produce.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Want {
    pub w: usize,
    pub h: usize,
    pub aspect: f32,
    pub mirror: bool,
    pub zoom: f32,
    pub pan: [f32; 2],
    pub round: bool,
    pub matrix: ColorMatrix,
    pub full_range: bool,
}

/// A scaled webcam frame: full-resolution Y, Cb and Cr planes.
pub struct InsetImage {
    pub w: usize,
    pub h: usize,
    y: Vec<u8>,
    cb: Vec<u8>,
    cr: Vec<u8>,
    /// Coverage per pixel for shapes that do not fill the box.
    alpha: Option<Vec<u8>>,
}

#[derive(Default)]
pub struct InsetFeed {
    want: Mutex<Option<Want>>,
    image: Mutex<Option<Arc<InsetImage>>>,
}

impl InsetFeed {
    pub fn request(&self, want: Option<Want>) {
        let mut cur = self.want.lock();
        if *cur != want {
            *cur = want;
            if want.is_none() {
                *self.image.lock() = None;
            }
        }
    }

    /// The newest image. While the inset is being resized this can be a
    /// frame behind the size asked for; `stamp` clips it to fit, which
    /// beats the inset blinking out of the recording.
    pub fn latest(&self) -> Option<Arc<InsetImage>> {
        self.image.lock().clone()
    }
}

impl SampleTap for InsetFeed {
    fn video(&self, sample: &CMSampleBuffer, _decoded: bool) -> bool {
        let Some(want) = *self.want.lock() else {
            return false;
        };
        // SAFETY: plain accessors on a sample buffer that stays alive for this call.
        if let Some(buf) = unsafe { sample.image_buffer() } {
            if let Some(image) = render(&buf, want) {
                *self.image.lock() = Some(Arc::new(image));
            }
        }
        false
    }

    fn audio(&self, _sample: &CMSampleBuffer) {}
}

fn coefficients(matrix: ColorMatrix) -> (f32, f32) {
    match matrix {
        ColorMatrix::Bt601 => (0.299, 0.114),
        ColorMatrix::Bt709 => (0.2126, 0.0722),
        ColorMatrix::Bt2020 => (0.2627, 0.0593),
    }
}

/// 8-bit Y'CbCr to R'G'B' in 0..1.
pub fn to_rgb(ycc: [f32; 3], matrix: ColorMatrix, full_range: bool) -> [f32; 3] {
    let (kr, kb) = coefficients(matrix);
    let kg = 1.0 - kr - kb;
    let (y, cb, cr) = if full_range {
        (ycc[0] / 255.0, (ycc[1] - 128.0) / 255.0, (ycc[2] - 128.0) / 255.0)
    } else {
        ((ycc[0] - 16.0) / 219.0, (ycc[1] - 128.0) / 224.0, (ycc[2] - 128.0) / 224.0)
    };
    let r = y + 2.0 * (1.0 - kr) * cr;
    let b = y + 2.0 * (1.0 - kb) * cb;
    let g = (y - kr * r - kb * b) / kg;
    [r, g, b]
}

/// R'G'B' in 0..1 to 8-bit Y'CbCr.
pub fn from_rgb(rgb: [f32; 3], matrix: ColorMatrix, full_range: bool) -> [u8; 3] {
    let (kr, kb) = coefficients(matrix);
    let kg = 1.0 - kr - kb;
    let [r, g, b] = rgb.map(|v| v.clamp(0.0, 1.0));
    let y = kr * r + kg * g + kb * b;
    let cb = (b - y) / (2.0 * (1.0 - kb));
    let cr = (r - y) / (2.0 * (1.0 - kr));
    let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    if full_range {
        [q(y * 255.0), q(cb * 255.0 + 128.0), q(cr * 255.0 + 128.0)]
    } else {
        [q(y * 219.0 + 16.0), q(cb * 224.0 + 128.0), q(cr * 224.0 + 128.0)]
    }
}

/// Read-only view of a locked pixel buffer in one of the layouts cameras
/// deliver.
struct View {
    w: usize,
    h: usize,
    kind: Kind,
    base: [*const u8; 2],
    stride: [usize; 2],
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Nv12,
    Uyvy,
    Yuyv,
    Bgra,
}

fn kind_of(format: u32) -> Option<(Kind, bool)> {
    Some(match &format.to_be_bytes() {
        b"420v" => (Kind::Nv12, false),
        b"420f" => (Kind::Nv12, true),
        b"2vuy" => (Kind::Uyvy, false),
        b"yuvs" => (Kind::Yuyv, false),
        b"BGRA" => (Kind::Bgra, true),
        _ => return None,
    })
}

impl View {
    /// Y'CbCr (or B, G, R for BGRA) at a whole-pixel position.
    #[inline(always)]
    unsafe fn at(&self, x: usize, y: usize) -> [f32; 3] {
        let (x, y) = (x.min(self.w - 1), y.min(self.h - 1));
        match self.kind {
            Kind::Nv12 => {
                let luma = *self.base[0].add(y * self.stride[0] + x);
                let c = self.base[1].add((y / 2) * self.stride[1] + (x / 2) * 2);
                [luma as f32, *c as f32, *c.add(1) as f32]
            }
            Kind::Uyvy => {
                let p = self.base[0].add(y * self.stride[0] + (x / 2) * 4);
                [*p.add(1 + (x & 1) * 2) as f32, *p as f32, *p.add(2) as f32]
            }
            Kind::Yuyv => {
                let p = self.base[0].add(y * self.stride[0] + (x / 2) * 4);
                [*p.add((x & 1) * 2) as f32, *p.add(1) as f32, *p.add(3) as f32]
            }
            Kind::Bgra => {
                let p = self.base[0].add(y * self.stride[0] + x * 4);
                [*p as f32, *p.add(1) as f32, *p.add(2) as f32]
            }
        }
    }

    /// Bilinear sample at a continuous position in pixels.
    #[inline(always)]
    unsafe fn sample(&self, x: f32, y: f32) -> [f32; 3] {
        let (x, y) = (x.clamp(0.0, (self.w - 1) as f32), y.clamp(0.0, (self.h - 1) as f32));
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as usize, y0 as usize);
        let (a, b, c, d) = (self.at(x0, y0), self.at(x0 + 1, y0), self.at(x0, y0 + 1), self.at(x0 + 1, y0 + 1));
        let mut out = [0.0; 3];
        for i in 0..3 {
            let top = a[i] + (b[i] - a[i]) * fx;
            let bottom = c[i] + (d[i] - c[i]) * fx;
            out[i] = top + (bottom - top) * fy;
        }
        out
    }
}

/// Scale and crop a webcam frame to what the recording asked for.
fn render(buf: &CVPixelBuffer, want: Want) -> Option<InsetImage> {
    let (kind, src_full) = kind_of(CVPixelBufferGetPixelFormatType(buf))?;
    let (sw, sh) = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
    // Packed 4:2:2 stores pixels in pairs, so an odd width has no complete last pair.
    if sw < 2 || sh < 2 || sw % 2 != 0 || want.w < 2 || want.h < 2 {
        return None;
    }
    let src_matrix = matrix_tag(buf).unwrap_or(if sh >= 720 { ColorMatrix::Bt709 } else { ColorMatrix::Bt601 });
    let ro = CVPixelBufferLockFlags::ReadOnly;
    // SAFETY: the buffer is locked for reading across every read and unlocked before returning. `View`
    // clamps coordinates to the buffer's size, and the width was checked even, so reads stay inside
    // each row.
    unsafe {
        if CVPixelBufferLockBaseAddress(buf, ro) != 0 {
            return None;
        }
        let view = if kind == Kind::Nv12 {
            View {
                w: sw,
                h: sh,
                kind,
                base: [
                    CVPixelBufferGetBaseAddressOfPlane(buf, 0) as *const u8,
                    CVPixelBufferGetBaseAddressOfPlane(buf, 1) as *const u8,
                ],
                stride: [CVPixelBufferGetBytesPerRowOfPlane(buf, 0), CVPixelBufferGetBytesPerRowOfPlane(buf, 1)],
            }
        } else {
            View {
                w: sw,
                h: sh,
                kind,
                base: [CVPixelBufferGetBaseAddress(buf) as *const u8, std::ptr::null()],
                stride: [CVPixelBufferGetBytesPerRow(buf), 0],
            }
        };

        // The same window of the camera's picture the screen shows.
        let [fx, fy, ox, oy] = crate::video::crop_window(sw as f32 / sh as f32, Some(want.aspect), want.zoom, want.pan);
        let (cw, ch) = (sw as f32 * fx, sh as f32 * fy);
        let (cx, cy) = (sw as f32 * ox, sh as f32 * oy);
        let (step_x, step_y) = (cw / want.w as f32, ch / want.h as f32);
        // When shrinking, average four taps per pixel so detail does not shimmer.
        let taps: &[(f32, f32)] = if step_x.max(step_y) > 1.5 {
            &[(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)]
        } else {
            &[(0.5, 0.5)]
        };

        let n = want.w * want.h;
        let (mut y, mut cb, mut cr) = (vec![0u8; n], vec![0u8; n], vec![0u8; n]);
        for dy in 0..want.h {
            for dx in 0..want.w {
                let px = if want.mirror { want.w - 1 - dx } else { dx };
                let mut acc = [0.0f32; 3];
                for (ox, oy) in taps {
                    let s = view.sample(cx + (px as f32 + ox) * step_x - 0.5, cy + (dy as f32 + oy) * step_y - 0.5);
                    for i in 0..3 {
                        acc[i] += s[i];
                    }
                }
                let v = acc.map(|a| a / taps.len() as f32);
                let rgb = if kind == Kind::Bgra {
                    [v[2] / 255.0, v[1] / 255.0, v[0] / 255.0]
                } else {
                    to_rgb(v, src_matrix, src_full)
                };
                let out = from_rgb(rgb, want.matrix, want.full_range);
                let i = dy * want.w + dx;
                y[i] = out[0];
                cb[i] = out[1];
                cr[i] = out[2];
            }
        }
        CVPixelBufferUnlockBaseAddress(buf, ro);
        let alpha = want.round.then(|| disc(want.w, want.h));
        Some(InsetImage { w: want.w, h: want.h, y, cb, cr, alpha })
    }
}

/// Coverage of the ellipse inscribed in a `w` by `h` box, with a soft
/// one-pixel edge. An ellipse, because a squeezed recording stores a round
/// inset as one.
fn disc(w: usize, h: usize) -> Vec<u8> {
    let (rx, ry) = (w as f32 * 0.5, h as f32 * 0.5);
    let radius = rx.min(ry);
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = ((x as f32 + 0.5 - rx) / rx, (y as f32 + 0.5 - ry) / ry);
            let inside = (1.0 - (nx * nx + ny * ny).sqrt()) * radius + 0.5;
            out[y * w + x] = (inside.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    out
}

#[inline(always)]
fn blend(under: u8, over: u8, alpha: u16) -> u8 {
    ((under as u16 * (255 - alpha) + over as u16 * alpha + 127) / 255) as u8
}

/// Lay one sample over another. Fully covered samples are written without
/// reading what was there: the encoder's buffers are slow to read back.
#[inline(always)]
fn put(under: &mut u8, over: u8, alpha: u16) {
    if alpha >= 255 {
        *under = over;
    } else if alpha > 0 {
        *under = blend(*under, over, alpha);
    }
}

/// Copy one pixel buffer into another of the same format and size.
pub fn copy(src: &CVPixelBuffer, dst: &CVPixelBuffer) -> bool {
    let ro = CVPixelBufferLockFlags::ReadOnly;
    let rw = CVPixelBufferLockFlags::empty();
    // SAFETY: both buffers are locked for the duration. Each row copy is bounded by the smaller stride
    // and the smaller row count of the two.
    unsafe {
        if CVPixelBufferLockBaseAddress(src, ro) != 0 {
            return false;
        }
        if CVPixelBufferLockBaseAddress(dst, rw) != 0 {
            CVPixelBufferUnlockBaseAddress(src, ro);
            return false;
        }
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
        CVPixelBufferUnlockBaseAddress(dst, rw);
        CVPixelBufferUnlockBaseAddress(src, ro);
        ok
    }
}

/// Whether `stamp` can draw into this pixel format.
pub fn can_stamp(format: u32) -> bool {
    matches!(kind_of(format), Some((Kind::Nv12 | Kind::Uyvy | Kind::Yuyv, _)))
}

/// Draw the inset into a frame with its top-left corner at (x0, y0). Both
/// must be even, as must the image's size, so chroma pairs line up.
pub fn stamp(buf: &CVPixelBuffer, image: &InsetImage, x0: usize, y0: usize) {
    let Some((kind, _)) = kind_of(CVPixelBufferGetPixelFormatType(buf)) else {
        return;
    };
    let (fw, fh) = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
    if !x0.is_multiple_of(2) || !y0.is_multiple_of(2) || x0 >= fw || y0 >= fh {
        return;
    }
    let w = image.w.min(fw - x0) & !1;
    let h = image.h.min(fh - y0) & !1;
    let rw = CVPixelBufferLockFlags::empty();
    // SAFETY: the buffer is locked for writing. The box was clipped to the frame above, so every row
    // slice lies inside its plane.
    unsafe {
        if CVPixelBufferLockBaseAddress(buf, rw) != 0 {
            return;
        }
        let avg = |a: u8, b: u8| (a as u16 + b as u16).div_ceil(2) as u8;
        let alpha = |i: usize| image.alpha.as_ref().map_or(255u16, |a| a[i] as u16);
        match kind {
            Kind::Uyvy | Kind::Yuyv => {
                let stride = CVPixelBufferGetBytesPerRow(buf);
                let base = CVPixelBufferGetBaseAddress(buf) as *mut u8;
                for row in 0..h {
                    let out = std::slice::from_raw_parts_mut(base.add((y0 + row) * stride + x0 * 2), w * 2);
                    let i = row * image.w;
                    for (pair, px) in out.chunks_exact_mut(4).zip((0..w).step_by(2)) {
                        let (a0, a1) = (alpha(i + px), alpha(i + px + 1));
                        if a0 == 0 && a1 == 0 {
                            continue;
                        }
                        let ac = (a0 + a1).div_ceil(2);
                        let cb = avg(image.cb[i + px], image.cb[i + px + 1]);
                        let cr = avg(image.cr[i + px], image.cr[i + px + 1]);
                        // Byte positions of Y0, Cb, Y1, Cr in each layout.
                        let [y0i, cbi, y1i, cri] = if kind == Kind::Uyvy { [1, 0, 3, 2] } else { [0, 1, 2, 3] };
                        put(&mut pair[y0i], image.y[i + px], a0);
                        put(&mut pair[y1i], image.y[i + px + 1], a1);
                        put(&mut pair[cbi], cb, ac);
                        put(&mut pair[cri], cr, ac);
                    }
                }
            }
            Kind::Nv12 => {
                let stride = CVPixelBufferGetBytesPerRowOfPlane(buf, 0);
                let base = CVPixelBufferGetBaseAddressOfPlane(buf, 0) as *mut u8;
                for row in 0..h {
                    let out = std::slice::from_raw_parts_mut(base.add((y0 + row) * stride + x0), w);
                    let i = row * image.w;
                    for (px, v) in out.iter_mut().enumerate() {
                        put(v, image.y[i + px], alpha(i + px));
                    }
                }
                let stride = CVPixelBufferGetBytesPerRowOfPlane(buf, 1);
                let base = CVPixelBufferGetBaseAddressOfPlane(buf, 1) as *mut u8;
                let quad = |plane: &[u8], i: usize| {
                    ((plane[i] as u16
                        + plane[i + 1] as u16
                        + plane[i + image.w] as u16
                        + plane[i + image.w + 1] as u16
                        + 2)
                        / 4) as u8
                };
                for row in (0..h).step_by(2) {
                    let out = std::slice::from_raw_parts_mut(base.add((y0 + row) / 2 * stride + x0), w);
                    let i = row * image.w;
                    for (pair, px) in out.chunks_exact_mut(2).zip((0..w).step_by(2)) {
                        let j = i + px;
                        let ac = (alpha(j) + alpha(j + 1) + alpha(j + image.w) + alpha(j + image.w + 1) + 2) / 4;
                        put(&mut pair[0], quad(&image.cb, j), ac);
                        put(&mut pair[1], quad(&image.cr, j), ac);
                    }
                }
            }
            Kind::Bgra => {}
        }
        CVPixelBufferUnlockBaseAddress(buf, rw);
    }
}

/// Turn the UI's fractions into an even-aligned pixel box inside a frame.
pub fn pixel_box(rect: [f32; 4], frame_w: usize, frame_h: usize) -> Option<(usize, usize, usize, usize)> {
    let even = |v: f32| ((v.max(0.0) / 2.0).round() as usize) * 2;
    let w = even(rect[2] * frame_w as f32).min(frame_w & !1);
    let h = even(rect[3] * frame_h as f32).min(frame_h & !1);
    if w < 16 || h < 16 {
        return None;
    }
    let x = even(rect[0] * frame_w as f32).min((frame_w - w) & !1);
    let y = even(rect[1] * frame_h as f32).min((frame_h - h) & !1);
    Some((x, y, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_round_trips_between_encodings() {
        for matrix in [ColorMatrix::Bt601, ColorMatrix::Bt709] {
            for full in [false, true] {
                for rgb in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.8, 0.2, 0.1], [0.1, 0.6, 0.9], [0.5, 0.5, 0.5]] {
                    let ycc = from_rgb(rgb, matrix, full).map(|v| v as f32);
                    let back = to_rgb(ycc, matrix, full);
                    for i in 0..3 {
                        assert!((back[i] - rgb[i]).abs() < 0.012, "{matrix:?} {full} {rgb:?} -> {back:?}");
                    }
                }
            }
        }
        // Limited-range white and black land on the legal extremes.
        assert_eq!(from_rgb([1.0; 3], ColorMatrix::Bt709, false), [235, 128, 128]);
        assert_eq!(from_rgb([0.0; 3], ColorMatrix::Bt709, false), [16, 128, 128]);
    }

    #[test]
    fn disc_is_solid_inside_and_clear_at_the_corners() {
        let d = disc(64, 64);
        assert_eq!(d[32 * 64 + 32], 255);
        assert_eq!(d[0], 0);
        assert_eq!(d[63], 0);
        // Mid-edge pixels are covered: the circle touches the box there.
        assert!(d[32 * 64] > 100);
        // A squeezed box holds an ellipse that still reaches all four sides.
        let e = disc(48, 64);
        assert!(e[32 * 48] > 100 && e[24] > 100);
        assert_eq!(blend(10, 200, 0), 10);
        assert_eq!(blend(10, 200, 255), 200);
    }

    #[test]
    fn inset_box_is_even_and_inside_the_frame() {
        let (x, y, w, h) = pixel_box([0.76, 0.74, 0.22, 0.22], 1920, 1080).unwrap();
        assert_eq!((x % 2, y % 2, w % 2, h % 2), (0, 0, 0, 0));
        assert!(x + w <= 1920 && y + h <= 1080);
        let (x, y, w, h) = pixel_box([0.99, 0.99, 0.6, 0.6], 1280, 720).unwrap();
        assert!(x + w <= 1280 && y + h <= 720);
        assert!(pixel_box([0.0, 0.0, 0.001, 0.001], 1920, 1080).is_none());
    }
}
