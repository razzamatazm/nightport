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
    /// Coverage per pixel for shapes that do not fill the box. Shared with
    /// the feed, which makes it once per size.
    alpha: Option<Arc<Vec<u8>>>,
}

#[derive(Default)]
pub struct InsetFeed {
    want: Mutex<Option<Want>>,
    image: Mutex<Option<Arc<InsetImage>>>,
    /// Only the webcam's queue takes this, so it never waits.
    work: Mutex<Work>,
}

/// What the webcam's queue keeps from one frame to the next, so that a
/// frame costs little more than its arithmetic.
#[derive(Default)]
struct Work {
    /// Planes of an earlier image that the recorder had let go of.
    spare: Option<[Vec<u8>; 3]>,
    /// The coverage mask and the size it was made for.
    mask: Option<(usize, usize, Arc<Vec<u8>>)>,
    scaler: Scaler,
}

impl Work {
    /// The coverage mask for this size, made only when the size changes.
    fn mask(&mut self, w: usize, h: usize) -> Arc<Vec<u8>> {
        match &self.mask {
            Some((mw, mh, mask)) if (*mw, *mh) == (w, h) => mask.clone(),
            _ => {
                let mask = Arc::new(disc(w, h));
                self.mask = Some((w, h, mask.clone()));
                mask
            }
        }
    }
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
            let mut work = self.work.lock();
            if let Some(image) = render(&buf, want, &mut work) {
                let last = self.image.lock().replace(Arc::new(image));
                // If the recorder is not holding the image this one replaces, its planes are free to
                // fill next time. If it is, they go when it lets go, and the next frame allocates.
                if let Some(last) = last.and_then(Arc::into_inner) {
                    work.spare = Some([last.y, last.cb, last.cr]);
                }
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

/// 8-bit Y'CbCr to R'G'B' in 0..1. `scale` carries its own copy with the
/// constants worked out once per frame; this is the plain form the tests
/// hold it to.
#[cfg_attr(not(test), allow(dead_code))]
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

/// Read-only view of a frame in one of the layouts cameras deliver. Plain
/// slices, so the arithmetic below needs no CoreVideo and no `unsafe`.
struct View<'a> {
    w: usize,
    h: usize,
    kind: Kind,
    /// Luma (or the packed pixels) and, for NV12, the interleaved chroma.
    planes: [&'a [u8]; 2],
    stride: [usize; 2],
    /// How the samples encode colour. Unused for BGRA.
    matrix: ColorMatrix,
    full_range: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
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

impl Kind {
    /// Bytes in one row of a plane, for a frame `w` pixels wide. The width
    /// is even, so NV12's chroma row of `w / 2` pairs is `w` bytes too.
    fn row_bytes(self, w: usize) -> usize {
        match self {
            Kind::Nv12 => w,
            Kind::Uyvy | Kind::Yuyv => w * 2,
            Kind::Bgra => w * 4,
        }
    }
}

impl<'a> View<'a> {
    fn row(&self, plane: usize, y: usize) -> &'a [u8] {
        &self.planes[plane][y * self.stride[plane]..][..self.kind.row_bytes(self.w)]
    }
}

/// The source samples one output sample is made from along one axis, and
/// how much of each. A bilinear tap reads two neighbours; when shrinking,
/// two taps are averaged, which makes four.
#[derive(Clone, Copy)]
struct Taps {
    i: [u32; 4],
    w: [f32; 4],
}

impl Taps {
    /// Taps for output sample `index`, at each of `offsets` within it, on a
    /// source axis `len` samples long. Positions past either end take the
    /// edge sample.
    fn new(origin: f32, step: f32, index: usize, offsets: &[f32], len: usize) -> Self {
        let mut taps = Taps { i: [0; 4], w: [0.0; 4] };
        let share = 1.0 / offsets.len() as f32;
        for (k, offset) in offsets.iter().enumerate() {
            let pos = (origin + (index as f32 + offset) * step - 0.5).clamp(0.0, (len - 1) as f32);
            let first = pos.floor();
            let f = pos - first;
            let first = first as usize;
            taps.i[k * 2] = first as u32;
            taps.i[k * 2 + 1] = (first + 1).min(len - 1) as u32;
            taps.w[k * 2] = (1.0 - f) * share;
            taps.w[k * 2 + 1] = f * share;
        }
        if offsets.len() == 1 {
            // Unused, but kept in range so the span of columns read stays tight.
            taps.i[2] = taps.i[0];
            taps.i[3] = taps.i[0];
        }
        taps
    }
}

/// Working memory for `scale`, kept between frames.
#[derive(Default)]
struct Scaler {
    /// Horizontal taps for each output column.
    cols: Vec<Taps>,
    /// The source rows behind one output row, blended vertically, a channel
    /// each, at the source's own horizontal resolution.
    rows: [Vec<f32>; 3],
    /// One output row, a channel each, before colour conversion.
    line: [Vec<f32>; 3],
}

/// Scale and crop a frame to what the recording asked for, into Y, Cb and
/// Cr planes of `want.w` by `want.h`.
///
/// Bilinear sampling is separable, and so is the average of the four taps
/// used when shrinking (they are a two by two grid). So each output row
/// blends its two or four source rows first, a loop over contiguous bytes,
/// and then each output sample picks its two or four columns from that.
/// Chroma is read as if each sample were repeated across the pixels it
/// covers.
fn scale(view: &View, want: &Want, scaler: &mut Scaler, out: &mut [Vec<u8>; 3]) {
    let (sw, sh) = (view.w, view.h);
    // The same window of the camera's picture the screen shows.
    let [fx, fy, ox, oy] = crate::video::crop_window(sw as f32 / sh as f32, Some(want.aspect), want.zoom, want.pan);
    let (cw, ch) = (sw as f32 * fx, sh as f32 * fy);
    let (cx, cy) = (sw as f32 * ox, sh as f32 * oy);
    let (step_x, step_y) = (cw / want.w as f32, ch / want.h as f32);
    // When shrinking, average four taps per pixel so detail does not shimmer.
    let offsets: &[f32] = if step_x.max(step_y) > 1.5 { &[0.25, 0.75] } else { &[0.5] };

    let Scaler { cols, rows, line } = scaler;
    cols.clear();
    cols.extend((0..want.w).map(|dx| {
        let px = if want.mirror { want.w - 1 - dx } else { dx };
        Taps::new(cx, step_x, px, offsets, sw)
    }));
    // Only the columns the window covers need blending.
    let columns = cols.iter().flat_map(|t| t.i);
    let span = columns.clone().min().unwrap_or(0) as usize..columns.max().unwrap_or(0) as usize + 1;
    for row in rows.iter_mut() {
        row.resize(sw, 0.0);
    }
    for channel in line.iter_mut() {
        channel.resize(want.w, 0.0);
    }
    for plane in out.iter_mut() {
        plane.resize(want.w * want.h, 0);
    }
    let [out_y, out_cb, out_cr] = out;
    // Chroma shares a sample between two columns, except in BGRA.
    let shift = if view.kind == Kind::Bgra { 0 } else { 1 };

    // `to_rgb` with everything that depends only on the encoding worked out once, which leaves a
    // loop the compiler can vectorise.
    let (kr, kb) = coefficients(view.matrix);
    let (black, luma, chroma) =
        if view.full_range { (0.0, 1.0 / 255.0, 1.0 / 255.0) } else { (16.0, 1.0 / 219.0, 1.0 / 224.0) };
    let (red, blue, green) = (2.0 * (1.0 - kr), 2.0 * (1.0 - kb), 1.0 / (1.0 - kr - kb));

    for dy in 0..want.h {
        let taps = Taps::new(cy, step_y, dy, offsets, sh);
        if offsets.len() == 1 {
            blend_rows::<2>(view, &taps, span.clone(), rows);
            gather::<2>(&mut line[0], &rows[0], cols, 0);
            gather::<2>(&mut line[1], &rows[1], cols, shift);
            gather::<2>(&mut line[2], &rows[2], cols, shift);
        } else {
            blend_rows::<4>(view, &taps, span.clone(), rows);
            gather::<4>(&mut line[0], &rows[0], cols, 0);
            gather::<4>(&mut line[1], &rows[1], cols, shift);
            gather::<4>(&mut line[2], &rows[2], cols, shift);
        }
        let at = dy * want.w..(dy + 1) * want.w;
        let planes = [&mut out_y[at.clone()], &mut out_cb[at.clone()], &mut out_cr[at]];
        if view.kind == Kind::Bgra {
            encode(line, planes, want, |[b, g, r]| [r / 255.0, g / 255.0, b / 255.0]);
        } else {
            encode(line, planes, want, |[y, cb, cr]| {
                let (y, cb, cr) = ((y - black) * luma, (cb - 128.0) * chroma, (cr - 128.0) * chroma);
                let (r, b) = (y + red * cr, y + blue * cb);
                [r, (y - kr * r - kb * b) * green, b]
            });
        }
    }
}

/// Blend the `N` source rows in `taps` into one row per channel, for the
/// luma columns in `span` and the chroma samples under them.
fn blend_rows<const N: usize>(view: &View, taps: &Taps, span: std::ops::Range<usize>, rows: &mut [Vec<f32>; 3]) {
    let ys: [usize; N] = std::array::from_fn(|k| taps.i[k] as usize);
    let w: [f32; N] = std::array::from_fn(|k| taps.w[k]);
    let [a, b, c] = rows;
    let chroma = span.start / 2..(span.end - 1) / 2 + 1;
    match view.kind {
        Kind::Nv12 => {
            mix::<N, 1>(&mut a[span.clone()], ys.map(|y| &view.row(0, y)[span.start..]), w);
            let pairs = ys.map(|y| &view.row(1, y / 2)[chroma.start * 2..]);
            mix::<N, 2>(&mut b[chroma.clone()], pairs, w);
            mix::<N, 2>(&mut c[chroma], pairs.map(|r| &r[1..]), w);
        }
        Kind::Uyvy | Kind::Yuyv => {
            // Byte positions of Y, Cb and Cr within a pair of pixels.
            let [y, cb, cr] = if view.kind == Kind::Uyvy { [1, 0, 2] } else { [0, 1, 3] };
            let packed = ys.map(|y| view.row(0, y));
            mix::<N, 2>(&mut a[span.clone()], packed.map(|r| &r[span.start * 2 + y..]), w);
            mix::<N, 4>(&mut b[chroma.clone()], packed.map(|r| &r[chroma.start * 4 + cb..]), w);
            mix::<N, 4>(&mut c[chroma.clone()], packed.map(|r| &r[chroma.start * 4 + cr..]), w);
        }
        Kind::Bgra => {
            let packed = ys.map(|y| &view.row(0, y)[span.start * 4..]);
            mix::<N, 4>(&mut a[span.clone()], packed, w);
            mix::<N, 4>(&mut b[span.clone()], packed.map(|r| &r[1..]), w);
            mix::<N, 4>(&mut c[span], packed.map(|r| &r[2..]), w);
        }
    }
}

/// Weighted sum of `N` rows, taking every `STEP`th byte of each.
#[inline(always)]
fn mix<const N: usize, const STEP: usize>(out: &mut [f32], rows: [&[u8]; N], w: [f32; N]) {
    for (i, o) in out.iter_mut().enumerate() {
        *o = rows.iter().zip(&w).map(|(row, w)| row[i * STEP] as f32 * w).sum();
    }
}

/// Fill one output row of a channel from the blended source row. `shift`
/// turns a luma column into the index of the chroma sample that covers it.
#[inline(always)]
fn gather<const N: usize>(out: &mut [f32], row: &[f32], cols: &[Taps], shift: u32) {
    for (o, taps) in out.iter_mut().zip(cols) {
        *o = taps.i[..N].iter().zip(&taps.w[..N]).map(|(i, w)| row[(i >> shift) as usize] * w).sum();
    }
}

/// Convert one row of scaled samples to the recording's Y'CbCr. `rgb`
/// turns the source's three channels into R'G'B'. Going through R'G'B' even
/// when source and recording share an encoding is deliberate: it clips
/// colours outside the R'G'B' cube, as the screen does.
#[inline(always)]
fn encode(line: &[Vec<f32>; 3], out: [&mut [u8]; 3], want: &Want, rgb: impl Fn([f32; 3]) -> [f32; 3]) {
    let [a, b, c] = line;
    let [y, cb, cr] = out;
    let n = y.len();
    let (a, b, c, cb, cr) = (&a[..n], &b[..n], &c[..n], &mut cb[..n], &mut cr[..n]);
    for i in 0..n {
        [y[i], cb[i], cr[i]] = from_rgb(rgb([a[i], b[i], c[i]]), want.matrix, want.full_range);
    }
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

/// Scale and crop a webcam frame to what the recording asked for.
fn render(buf: &CVPixelBuffer, want: Want, work: &mut Work) -> Option<InsetImage> {
    let (kind, full_range) = kind_of(CVPixelBufferGetPixelFormatType(buf))?;
    let (sw, sh) = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
    // Packed 4:2:2 stores pixels in pairs, so an odd width has no complete last pair.
    if sw < 2 || sh < 2 || sw % 2 != 0 || want.w < 2 || want.h < 2 {
        return None;
    }
    let matrix = matrix_tag(buf).unwrap_or(if sh >= 720 { ColorMatrix::Bt709 } else { ColorMatrix::Bt601 });
    let ro = CVPixelBufferLockFlags::ReadOnly;
    let row_bytes = kind.row_bytes(sw);
    // SAFETY: the buffer is locked for reading until after `scale` returns, and the slices made from
    // it do not leave this block. Each plane is asked for no more rows than CoreVideo reports it has.
    let planes = unsafe {
        if CVPixelBufferLockBaseAddress(buf, ro) != 0 {
            return None;
        }
        let found = if kind == Kind::Nv12 {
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
        let planes = found.map(|(planes, stride)| {
            let view = View { w: sw, h: sh, kind, planes, stride, matrix, full_range };
            // Fill the last image's planes again if the recorder had finished with them.
            let mut planes = work.spare.take().unwrap_or_default();
            scale(&view, &want, &mut work.scaler, &mut planes);
            planes
        });
        CVPixelBufferUnlockBaseAddress(buf, ro);
        planes
    };
    let [y, cb, cr] = planes?;
    let alpha = want.round.then(|| work.mask(want.w, want.h));
    Some(InsetImage { w: want.w, h: want.h, y, cb, cr, alpha })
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
    use std::ptr::NonNull;

    use objc2_core_foundation::CFRetained;
    use objc2_core_video::CVPixelBufferCreate;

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

    /// Y'CbCr (or B, G, R for BGRA) at a whole-pixel position, as the
    /// implementation `scale` replaced read it.
    fn at(view: &View, x: usize, y: usize) -> [f32; 3] {
        let (x, y) = (x.min(view.w - 1), y.min(view.h - 1));
        let (p, s) = (view.planes, view.stride);
        let pair = y * s[0] + (x / 2) * 4;
        let [a, b, c] = match view.kind {
            Kind::Nv12 => {
                let c = (y / 2) * s[1] + (x / 2) * 2;
                [p[0][y * s[0] + x], p[1][c], p[1][c + 1]]
            }
            Kind::Uyvy => [p[0][pair + 1 + (x & 1) * 2], p[0][pair], p[0][pair + 2]],
            Kind::Yuyv => [p[0][pair + (x & 1) * 2], p[0][pair + 1], p[0][pair + 3]],
            Kind::Bgra => {
                let i = y * s[0] + x * 4;
                [p[0][i], p[0][i + 1], p[0][i + 2]]
            }
        };
        [a as f32, b as f32, c as f32]
    }

    /// Bilinear sample at a continuous position in pixels.
    fn sample(view: &View, x: f32, y: f32) -> [f32; 3] {
        let (x, y) = (x.clamp(0.0, (view.w - 1) as f32), y.clamp(0.0, (view.h - 1) as f32));
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as usize, y0 as usize);
        let (a, b, c, d) = (at(view, x0, y0), at(view, x0 + 1, y0), at(view, x0, y0 + 1), at(view, x0 + 1, y0 + 1));
        let mut out = [0.0; 3];
        for i in 0..3 {
            let top = a[i] + (b[i] - a[i]) * fx;
            let bottom = c[i] + (d[i] - c[i]) * fx;
            out[i] = top + (bottom - top) * fy;
        }
        out
    }

    /// The scaler `scale` replaced: every tap of every pixel sampled and
    /// converted on its own. Slow and plainly right, so `scale` is held to it.
    fn reference(view: &View, want: &Want) -> [Vec<u8>; 3] {
        let (sw, sh) = (view.w, view.h);
        let [fx, fy, ox, oy] = crate::video::crop_window(sw as f32 / sh as f32, Some(want.aspect), want.zoom, want.pan);
        let (cw, ch) = (sw as f32 * fx, sh as f32 * fy);
        let (cx, cy) = (sw as f32 * ox, sh as f32 * oy);
        let (step_x, step_y) = (cw / want.w as f32, ch / want.h as f32);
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
                    let s = sample(view, cx + (px as f32 + ox) * step_x - 0.5, cy + (dy as f32 + oy) * step_y - 0.5);
                    for i in 0..3 {
                        acc[i] += s[i];
                    }
                }
                let v = acc.map(|a| a / taps.len() as f32);
                let rgb = if view.kind == Kind::Bgra {
                    [v[2] / 255.0, v[1] / 255.0, v[0] / 255.0]
                } else {
                    to_rgb(v, view.matrix, view.full_range)
                };
                let out = from_rgb(rgb, want.matrix, want.full_range);
                let i = dy * want.w + dx;
                y[i] = out[0];
                cb[i] = out[1];
                cr[i] = out[2];
            }
        }
        [y, cb, cr]
    }

    /// A made-up frame in ordinary memory.
    struct Frame {
        w: usize,
        h: usize,
        kind: Kind,
        planes: [Vec<u8>; 2],
        stride: [usize; 2],
    }

    impl Frame {
        /// Ramps across the whole range (so some colours fall outside
        /// R'G'B' and get clipped), with one-pixel checks over the top third
        /// and noise over the middle third.
        fn new(kind: Kind, w: usize, h: usize) -> Self {
            let value = |x: usize, y: usize, channel: usize| -> u8 {
                let ramp = match channel {
                    0 => x * 255 / (w - 1),
                    1 => y * 255 / (h - 1),
                    _ => (x + y) * 255 / (w + h - 2),
                };
                let detail = if y < h / 3 {
                    ((x ^ y) & 1) * 90
                } else if y < 2 * h / 3 {
                    ((x * 7919 + y * 104_729 + channel * 31).wrapping_mul(2_654_435_761) >> 16) & 127
                } else {
                    0
                };
                (ramp + detail).min(255) as u8
            };
            // Rows are padded, as CoreVideo's are, with a value that would show if it were read.
            let stride = kind.row_bytes(w) + 12;
            let mut planes = [vec![0xEE; stride * h], Vec::new()];
            for y in 0..h {
                let row = &mut planes[0][y * stride..];
                for x in 0..w {
                    // Chroma is sited on the even pixel of each pair.
                    let (cb, cr) = (value(x & !1, y, 1), value(x & !1, y, 2));
                    match kind {
                        Kind::Nv12 => row[x] = value(x, y, 0),
                        Kind::Uyvy => {
                            row[x * 2 + 1] = value(x, y, 0);
                            row[(x / 2) * 4] = cb;
                            row[(x / 2) * 4 + 2] = cr;
                        }
                        Kind::Yuyv => {
                            row[x * 2] = value(x, y, 0);
                            row[(x / 2) * 4 + 1] = cb;
                            row[(x / 2) * 4 + 3] = cr;
                        }
                        Kind::Bgra => {
                            row[x * 4..x * 4 + 4].copy_from_slice(&[
                                value(x, y, 0),
                                value(x, y, 1),
                                value(x, y, 2),
                                255,
                            ]);
                        }
                    }
                }
            }
            if kind == Kind::Nv12 {
                planes[1] = vec![0xEE; stride * h.div_ceil(2)];
                for y in 0..h.div_ceil(2) {
                    for x in 0..w / 2 {
                        let at = y * stride + x * 2;
                        planes[1][at] = value(x * 2, y * 2, 1);
                        planes[1][at + 1] = value(x * 2, y * 2, 2);
                    }
                }
            }
            Frame { w, h, kind, planes, stride: [stride, stride] }
        }

        fn view(&self, matrix: ColorMatrix, full_range: bool) -> View<'_> {
            let Frame { w, h, kind, ref planes, stride } = *self;
            View { w, h, kind, planes: [&planes[0], &planes[1]], stride, matrix, full_range }
        }
    }

    /// Every pixel format the webcam side accepts, as `kind_of` reads it.
    const LAYOUTS: [&[u8; 4]; 5] = [b"420v", b"420f", b"2vuy", b"yuvs", b"BGRA"];

    fn want_at(w: usize, h: usize) -> Want {
        Want {
            w,
            h,
            aspect: w as f32 / h as f32,
            mirror: false,
            zoom: 1.0,
            pan: [0.0; 2],
            round: false,
            matrix: ColorMatrix::Bt709,
            full_range: false,
        }
    }

    /// The largest difference between two sets of planes.
    fn worst(a: &[Vec<u8>; 3], b: &[Vec<u8>; 3]) -> u8 {
        assert!(a.iter().zip(b).all(|(a, b)| a.len() == b.len()));
        a.iter().flatten().zip(b.iter().flatten()).map(|(a, b)| a.abs_diff(*b)).max().unwrap()
    }

    #[test]
    fn scale_matches_the_reference_to_one_code_value() {
        let mut scaler = Scaler::default();
        let mut out: [Vec<u8>; 3] = Default::default();
        let mut most = 0;
        // Odd heights leave NV12's last chroma row covering one luma row.
        let sources = LAYOUTS.map(|f| (f, 320, 180)).into_iter().chain([(b"420v", 162, 91)]);
        for (format, sw, sh) in sources {
            let (kind, src_full) = kind_of(u32::from_be_bytes(*format)).unwrap();
            let frame = Frame::new(kind, sw, sh);
            // From 320 wide at zoom 1 these steps are 4, 1.51, 1.5 (cropped to a square, the
            // round inset's shape) and 0.8: two that shrink, two that do not. At zoom 2.2 only
            // the first shrinks.
            for (w, h) in [(80, 44), (212, 120), (120, 120), (400, 226)] {
                for (zoom, pan) in [(1.0, [0.0, 0.0]), (2.2, [0.4, -0.7])] {
                    for mirror in [false, true] {
                        for src_matrix in [ColorMatrix::Bt601, ColorMatrix::Bt709] {
                            for (matrix, full_range) in [
                                (ColorMatrix::Bt709, false),
                                (ColorMatrix::Bt709, true),
                                (ColorMatrix::Bt601, false),
                                (ColorMatrix::Bt2020, true),
                            ] {
                                let view = frame.view(src_matrix, src_full);
                                let want = Want { zoom, pan, mirror, matrix, full_range, ..want_at(w, h) };
                                scale(&view, &want, &mut scaler, &mut out);
                                let diff = worst(&out, &reference(&view, &want));
                                assert!(diff <= 1, "{kind:?} {sw}x{sh} {src_matrix:?} -> {want:?}: off by {diff}");
                                most = most.max(diff);
                            }
                        }
                    }
                }
            }
        }
        println!("largest difference from the reference: {most}");
    }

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
        let rw = CVPixelBufferLockFlags::empty();
        // SAFETY: the buffer is locked for writing, and each fill covers the rows and stride
        // CoreVideo reports for that plane.
        unsafe {
            assert_eq!(CVPixelBufferLockBaseAddress(&buf, rw), 0);
            if CVPixelBufferGetPlaneCount(&buf) == 0 {
                let len = CVPixelBufferGetBytesPerRow(&buf) * CVPixelBufferGetHeight(&buf);
                std::ptr::write_bytes(CVPixelBufferGetBaseAddress(&buf) as *mut u8, 128, len);
            }
            for p in 0..CVPixelBufferGetPlaneCount(&buf) {
                let len = CVPixelBufferGetBytesPerRowOfPlane(&buf, p) * CVPixelBufferGetHeightOfPlane(&buf, p);
                std::ptr::write_bytes(CVPixelBufferGetBaseAddressOfPlane(&buf, p) as *mut u8, 128, len);
            }
            CVPixelBufferUnlockBaseAddress(&buf, rw);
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
            let image = render(&buf, want, &mut work).unwrap();
            let (kind, full) = kind_of(u32::from_be_bytes(*format)).unwrap();
            // Untagged and under 720 lines, so the source is taken as BT.601.
            let grey =
                if kind == Kind::Bgra { [128.0 / 255.0; 3] } else { to_rgb([128.0; 3], ColorMatrix::Bt601, full) };
            let [y, cb, cr] = from_rgb(grey, want.matrix, want.full_range);
            assert_eq!((image.w, image.h), (32, 18));
            assert!(image.y.iter().all(|v| *v == y), "{kind:?} luma");
            assert!(image.cb.iter().all(|v| *v == cb) && image.cr.iter().all(|v| *v == cr), "{kind:?} chroma");
            // The mask is the one made for the first frame of this size.
            let again = render(&buf, want, &mut work).unwrap();
            assert!(Arc::ptr_eq(image.alpha.as_ref().unwrap(), again.alpha.as_ref().unwrap()));
            assert_eq!(**image.alpha.as_ref().unwrap(), disc(32, 18));
            let resized = render(&buf, Want { round: true, ..want_at(48, 26) }, &mut work).unwrap();
            assert_eq!(resized.alpha.as_ref().unwrap().len(), 48 * 26);
            assert!(render(&buf, Want { round: false, ..want }, &mut work).unwrap().alpha.is_none());
        }
    }

    /// Prints what a frame costs, old and new. Not a test of anything: run
    /// it with `cargo test --release -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn time_per_frame() {
        let mut scaler = Scaler::default();
        let mut out: [Vec<u8>; 3] = Default::default();
        for format in LAYOUTS {
            let (kind, full) = kind_of(u32::from_be_bytes(*format)).unwrap();
            let frame = Frame::new(kind, 1280, 720);
            let view = frame.view(ColorMatrix::Bt709, full);
            // The inset in a 1080p and in a 4K recording, then one large enough not to be shrinking.
            for (w, h) in [(422, 238), (844, 476), (1066, 600)] {
                let want = want_at(w, h);
                let time = |runs: u32, frame: &mut dyn FnMut()| {
                    let best = (0..runs).map(|_| {
                        let start = std::time::Instant::now();
                        frame();
                        start.elapsed()
                    });
                    best.min().unwrap().as_secs_f64() * 1e3
                };
                let before = time(10, &mut || drop(std::hint::black_box(reference(&view, &want))));
                let after = time(200, &mut || {
                    scale(&view, &want, &mut scaler, &mut out);
                    std::hint::black_box(&out);
                });
                let name = String::from_utf8_lossy(format);
                println!("{name} 1280x720 -> {w}x{h}: reference {before:.2} ms, scale {after:.2} ms (best run)");
            }
        }
    }
}
