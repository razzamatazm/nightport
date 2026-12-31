//! GPU side of the picture: plane upload, YCbCr conversion at source
//! resolution, and the presentation pass used both on screen and for stills.

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use eframe::egui_wgpu::{self, wgpu};

use crate::capture::{ColorMatrix, Frame, FrameInfo, PixelLayout};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Effect {
    #[default]
    None,
    Sharpen,
    Crt,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Scaling {
    #[default]
    Smooth,
    Pixel,
}

/// Everything that shapes how one source is drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Look {
    pub effect: Effect,
    pub scaling: Scaling,
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub mirror: bool,
    /// Aspect ratio of the destination when the source should be
    /// centre-cropped to fill it. `None` draws the whole frame.
    pub cover: Option<f32>,
    /// Magnification within the cover crop, 1 or more.
    pub zoom: f32,
    /// Where the zoomed window sits in the source, -1..1 on each axis.
    pub pan: [f32; 2],
    /// Clip to the circle inscribed in the destination.
    pub round: bool,
}

/// The part of a source that fills a destination: scale x, scale y, offset
/// x, offset y, all as fractions of the source. Shared by the screen and
/// the recorder so both frame the picture identically.
pub fn crop_window(src_aspect: f32, cover: Option<f32>, zoom: f32, pan: [f32; 2]) -> [f32; 4] {
    let (mut sx, mut sy) = match cover {
        Some(dst_aspect) if src_aspect > dst_aspect => (dst_aspect / src_aspect, 1.0),
        Some(dst_aspect) => (1.0, src_aspect / dst_aspect),
        None => (1.0, 1.0),
    };
    let zoom = zoom.max(1.0);
    sx /= zoom;
    sy /= zoom;
    let place = |size: f32, pan: f32| (1.0 - size) * (0.5 + 0.5 * pan.clamp(-1.0, 1.0));
    [sx, sy, place(sx, pan[0]), place(sy, pan[1])]
}

impl Default for Look {
    fn default() -> Self {
        Self {
            effect: Effect::None,
            scaling: Scaling::Smooth,
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            mirror: false,
            cover: None,
            zoom: 1.0,
            pan: [0.0; 2],
            round: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ConvertParams {
    r: [f32; 4],
    g: [f32; 4],
    b: [f32; 4],
    layout: u32,
    pad: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PresentParams {
    src_size: [f32; 2],
    dst_size: [f32; 2],
    bcs: [f32; 3],
    mirror: f32,
    crop: [f32; 4],
    mode: u32,
    filter: u32,
    round: u32,
    pad: u32,
}

/// How the code values in a frame map to black and white.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Levels {
    Full,
    Limited,
    /// Limited-range video that was range-compressed a second time. This is
    /// what macOS hands back for a capture card's MJPEG stream: the card
    /// stores 16-235 video in a JPEG, and the system decoder, taking JPEG to
    /// mean 0-255, squeezes it into 16-235 again. Undoing both steps
    /// restores the levels the uncompressed modes deliver.
    LimitedTwice,
}

/// Rows of the YCbCr -> RGB transform, offsets folded in.
fn conversion(matrix: ColorMatrix, levels: Levels) -> [[f32; 4]; 3] {
    let (kr, kb) = match matrix {
        ColorMatrix::Bt601 => (0.299f64, 0.114f64),
        ColorMatrix::Bt709 => (0.2126, 0.0722),
        ColorMatrix::Bt2020 => (0.2627, 0.0593),
    };
    let kg = 1.0 - kr - kb;
    let (ys, cs) = (255.0 / 219.0, 255.0 / 224.0);
    let o = 16.0 / 255.0;
    // y' = (y - y_off) * y_scale, c' = (c - 128/255) * c_scale
    let (y_off, y_scale, c_scale) = match levels {
        Levels::Full => (0.0, 1.0, 1.0),
        Levels::Limited => (o, ys, cs),
        // ((y - o) * ys - o) * ys
        Levels::LimitedTwice => (o + o / ys, ys * ys, cs * cs),
    };
    let row = |cb: f64, cr: f64| -> [f32; 4] {
        let (cb, cr) = (cb * c_scale, cr * c_scale);
        // Neutral chroma is code 128, not the midpoint 127.5. Using 0.5 here
        // would tint every grey by most of a code value.
        let neutral = 128.0 / 255.0;
        [y_scale as f32, cb as f32, cr as f32, (-y_off * y_scale - neutral * (cb + cr)) as f32]
    };
    [
        row(0.0, 2.0 * (1.0 - kr)),
        row(-2.0 * kb * (1.0 - kb) / kg, -2.0 * kr * (1.0 - kr) / kg),
        row(2.0 * (1.0 - kb), 0.0),
    ]
}

/// Pipelines and samplers shared by every source.
pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    convert_layout: wgpu::BindGroupLayout,
    convert_pipeline: wgpu::RenderPipeline,
    present_layout: wgpu::BindGroupLayout,
    present_screen: wgpu::RenderPipeline,
    present_still: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

const RGB_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

impl Gpu {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, screen_format: wgpu::TextureFormat) -> Arc<Self> {
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let sampler_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let uniform_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };

        let convert_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("convert"),
            entries: &[tex_entry(0), tex_entry(1), sampler_entry(2), uniform_entry(3)],
        });
        let present_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("present"),
            entries: &[tex_entry(0), sampler_entry(1), uniform_entry(2)],
        });

        let pipeline = |label, source: &str, layout: &wgpu::BindGroupLayout, format| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };

        let convert_src = include_str!("shaders/convert.wgsl");
        let present_src = include_str!("shaders/present.wgsl");
        let convert_pipeline = pipeline("convert", convert_src, &convert_layout, RGB_FORMAT);
        let present_screen = pipeline("present-screen", present_src, &present_layout, screen_format);
        let present_still = pipeline("present-still", present_src, &present_layout, RGB_FORMAT);

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Arc::new(Self {
            device,
            queue,
            convert_layout,
            convert_pipeline,
            present_layout,
            present_screen,
            present_still,
            sampler,
        })
    }
}

struct Planes {
    width: u32,
    height: u32,
    layout: PixelLayout,
    textures: Vec<wgpu::Texture>,
    rgb: wgpu::Texture,
    convert_bind: wgpu::BindGroup,
    screen_bind: wgpu::BindGroup,
    still_bind: wgpu::BindGroup,
}

/// One video input on the GPU.
pub struct Source {
    gpu: Arc<Gpu>,
    planes: Option<Planes>,
    convert_params: wgpu::Buffer,
    screen_params: wgpu::Buffer,
    still_params: wgpu::Buffer,
    /// When the frame now on screen left the device, for latency readout.
    pub last_arrived: Option<std::time::Instant>,
}

impl Source {
    pub fn new(gpu: Arc<Gpu>) -> Self {
        let uniform = |label, size| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Self {
            convert_params: uniform("convert-params", size_of::<ConvertParams>() as u64),
            screen_params: uniform("screen-params", size_of::<PresentParams>() as u64),
            still_params: uniform("still-params", size_of::<PresentParams>() as u64),
            planes: None,
            last_arrived: None,
            gpu,
        }
    }

    pub fn clear(&mut self) {
        self.planes = None;
        self.last_arrived = None;
    }

    /// Source size, once a frame has been uploaded.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.planes.as_ref().map(|p| (p.width, p.height))
    }

    fn ensure(&mut self, info: &FrameInfo) {
        if let Some(p) = &self.planes {
            if p.width == info.width && p.height == info.height && p.layout == info.layout {
                return;
            }
        }
        let gpu = &self.gpu;
        let (w, h) = (info.width, info.height);
        let texture = |label, w: u32, h: u32, format, usage| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let upload = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        let textures = match info.layout {
            PixelLayout::Nv12 => vec![
                texture("luma", w, h, wgpu::TextureFormat::R8Unorm, upload),
                texture("chroma", w.div_ceil(2), h.div_ceil(2), wgpu::TextureFormat::Rg8Unorm, upload),
            ],
            PixelLayout::Uyvy | PixelLayout::Yuyv => {
                vec![texture("packed", w.div_ceil(2), h, wgpu::TextureFormat::Rgba8Unorm, upload)]
            }
            PixelLayout::Bgra => vec![texture("bgra", w, h, wgpu::TextureFormat::Bgra8Unorm, upload)],
        };
        let rgb = texture(
            "rgb",
            w,
            h,
            RGB_FORMAT,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let views: Vec<wgpu::TextureView> = textures.iter().map(|t| t.create_view(&Default::default())).collect();
        let rgb_view = rgb.create_view(&Default::default());
        let convert_bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("convert"),
            layout: &gpu.convert_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&views[0]) },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(views.get(1).unwrap_or(&views[0])),
                },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&gpu.sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: self.convert_params.as_entire_binding() },
            ],
        });
        let present_bind = |params: &wgpu::Buffer| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("present"),
                layout: &gpu.present_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&rgb_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&gpu.sampler) },
                    wgpu::BindGroupEntry { binding: 2, resource: params.as_entire_binding() },
                ],
            })
        };
        self.planes = Some(Planes {
            width: w,
            height: h,
            layout: info.layout,
            screen_bind: present_bind(&self.screen_params),
            still_bind: present_bind(&self.still_params),
            convert_bind,
            textures,
            rgb,
        });
    }

    /// Upload a frame and convert it to RGB.
    pub fn upload(&mut self, frame: &Frame, matrix: ColorMatrix, levels: Levels) {
        self.ensure(&frame.info);
        let gpu = &self.gpu;
        let planes = self.planes.as_ref().unwrap();
        let info = &frame.info;

        frame.with_planes(|src| {
            for (texture, plane) in planes.textures.iter().zip(src) {
                let size = texture.size();
                gpu.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    plane.data,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(plane.stride as u32),
                        rows_per_image: Some(size.height),
                    },
                    wgpu::Extent3d { width: size.width, height: size.height, depth_or_array_layers: 1 },
                );
            }
        });

        let m = conversion(matrix, levels);
        let params = ConvertParams {
            r: m[0],
            g: m[1],
            b: m[2],
            layout: match info.layout {
                PixelLayout::Nv12 => 0,
                PixelLayout::Uyvy => 1,
                PixelLayout::Yuyv => 2,
                PixelLayout::Bgra => 3,
            },
            pad: [0; 3],
        };
        gpu.queue.write_buffer(&self.convert_params, 0, bytemuck::bytes_of(&params));

        let view = planes.rgb.create_view(&Default::default());
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("convert"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&gpu.convert_pipeline);
            pass.set_bind_group(0, &planes.convert_bind, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit([encoder.finish()]);
        self.last_arrived = Some(info.arrived);
    }

    fn params(&self, look: &Look, dst: (f32, f32)) -> Option<PresentParams> {
        let p = self.planes.as_ref()?;
        let (w, h) = (p.width as f32, p.height as f32);
        let crop = crop_window(w / h, look.cover, look.zoom, look.pan);
        Some(PresentParams {
            src_size: [w, h],
            dst_size: [dst.0.max(1.0), dst.1.max(1.0)],
            bcs: [look.brightness, look.contrast, look.saturation],
            mirror: look.mirror as u32 as f32,
            crop,
            mode: match look.effect {
                Effect::None => 0,
                Effect::Sharpen => 1,
                Effect::Crt => 2,
            },
            filter: match look.scaling {
                Scaling::Smooth => 0,
                Scaling::Pixel => 1,
            },
            round: look.round as u32,
            pad: 0,
        })
    }

    /// Build the egui paint callback that draws this source into `rect`.
    pub fn paint(&self, rect: egui::Rect, pixels_per_point: f32, look: &Look) -> Option<egui::PaintCallback> {
        let dst = (rect.width() * pixels_per_point, rect.height() * pixels_per_point);
        let params = self.params(look, dst)?;
        self.gpu.queue.write_buffer(&self.screen_params, 0, bytemuck::bytes_of(&params));
        let planes = self.planes.as_ref()?;
        Some(egui_wgpu::Callback::new_paint_callback(
            rect,
            Paint { pipeline: self.gpu.present_screen.clone(), bind: planes.screen_bind.clone() },
        ))
    }

    /// Draw this source into a viewport of an offscreen pass.
    fn draw_still(&self, pass: &mut wgpu::RenderPass<'_>, viewport: [f32; 4], look: &Look) {
        let Some(params) = self.params(look, (viewport[2], viewport[3])) else {
            return;
        };
        let Some(planes) = &self.planes else {
            return;
        };
        self.gpu.queue.write_buffer(&self.still_params, 0, bytemuck::bytes_of(&params));
        pass.set_viewport(viewport[0], viewport[1], viewport[2], viewport[3], 0.0, 1.0);
        pass.set_pipeline(&self.gpu.present_still);
        pass.set_bind_group(0, &planes.still_bind, &[]);
        pass.draw(0..3, 0..1);
    }
}

struct Paint {
    pipeline: wgpu::RenderPipeline,
    bind: wgpu::BindGroup,
}

impl egui_wgpu::CallbackTrait for Paint {
    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _resources: &egui_wgpu::CallbackResources,
    ) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Size of a still shown at `aspect` (width over height): the source's
/// pixels with one side shortened, so nothing is invented by upscaling.
pub fn still_size(w: u32, h: u32, aspect: Option<f32>) -> (u32, u32) {
    match aspect {
        Some(a) if a > 0.0 && (a / (w as f32 / h as f32) - 1.0).abs() > 0.005 => {
            if a > w as f32 / h as f32 {
                (w, ((w as f32 / a).round() as u32).max(1))
            } else {
                (((h as f32 * a).round() as u32).max(1), h)
            }
        }
        _ => (w, h),
    }
}

/// An inset drawn over the main picture in a still. Coordinates are
/// fractions of the main picture.
pub struct Inset<'a> {
    pub source: &'a Source,
    pub rect: [f32; 4],
    pub look: Look,
}

/// Render the main source (and an optional inset) at source resolution and
/// hand the pixels to `done` on a worker thread.
pub fn capture_still(
    gpu: &Arc<Gpu>,
    main: &Source,
    look: &Look,
    inset: Option<Inset<'_>>,
    aspect: Option<f32>,
    done: impl FnOnce(u32, u32, Vec<u8>) + Send + 'static,
) -> bool {
    let Some((w, h)) = main.size() else {
        return false;
    };
    let (w, h) = still_size(w, h, aspect);
    let device = &gpu.device;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("still"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: RGB_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let row = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("still-readback"),
        size: row as u64 * h as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("still"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        main.draw_still(&mut pass, [0.0, 0.0, w as f32, h as f32], look);
        if let Some(inset) = inset {
            let [x, y, iw, ih] = inset.rect;
            let vp = [
                (x * w as f32).round().clamp(0.0, w as f32 - 1.0),
                (y * h as f32).round().clamp(0.0, h as f32 - 1.0),
                (iw * w as f32).round().max(1.0),
                (ih * h as f32).round().max(1.0),
            ];
            let vp = [vp[0], vp[1], vp[2].min(w as f32 - vp[0]), vp[3].min(h as f32 - vp[1])];
            inset.source.draw_still(&mut pass, vp, &inset.look);
        }
    }
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    gpu.queue.submit([encoder.finish()]);

    let device = device.clone();
    std::thread::spawn(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        if !matches!(rx.recv(), Ok(Ok(()))) {
            return;
        }
        let Ok(mapped) = buffer.get_mapped_range(..) else {
            return;
        };
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for line in mapped.chunks(row as usize).take(h as usize) {
            pixels.extend_from_slice(&line[..(w * 4) as usize]);
        }
        drop(mapped);
        done(w, h, pixels);
    });
    true
}

/// Write RGBA pixels out as a PNG.
pub fn write_png(path: &str, w: u32, h: u32, pixels: &[u8]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    encode_png(file, w, h, pixels)
}

pub fn encode_png(file: std::fs::File, w: u32, h: u32, pixels: &[u8]) -> Result<(), String> {
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(pixels).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(m: &[[f32; 4]; 3], y: f32, cb: f32, cr: f32) -> [f32; 3] {
        let v = [y / 255.0, cb / 255.0, cr / 255.0];
        [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2] + m[i][3])
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.003)
    }

    #[test]
    fn limited_range_black_and_white() {
        let m = conversion(ColorMatrix::Bt709, Levels::Limited);
        assert!(close(rgb(&m, 16.0, 128.0, 128.0), [0.0; 3]));
        assert!(close(rgb(&m, 235.0, 128.0, 128.0), [1.0; 3]));
    }

    #[test]
    fn full_range_black_and_white() {
        let m = conversion(ColorMatrix::Bt601, Levels::Full);
        assert!(close(rgb(&m, 0.0, 128.0, 128.0), [0.0; 3]));
        assert!(close(rgb(&m, 255.0, 128.0, 128.0), [1.0; 3]));
    }

    #[test]
    fn bt709_primaries() {
        // 100% red in limited-range BT.709 is Y 63, Cb 102, Cr 240.
        let m = conversion(ColorMatrix::Bt709, Levels::Limited);
        let [r, g, b] = rgb(&m, 62.56, 102.3, 240.0);
        assert!((r - 1.0).abs() < 0.01 && g.abs() < 0.01 && b.abs() < 0.01, "{r} {g} {b}");
    }

    #[test]
    fn twice_limited_undoes_the_decoder_squeeze() {
        // What the decoder does to a device's limited-range code value.
        let squeeze_y = |y: f32| 16.0 + y * 219.0 / 255.0;
        let squeeze_c = |c: f32| 128.0 + (c - 128.0) * 224.0 / 255.0;
        let plain = conversion(ColorMatrix::Bt709, Levels::Limited);
        let twice = conversion(ColorMatrix::Bt709, Levels::LimitedTwice);
        for (y, cb, cr) in [(16.0, 128.0, 128.0), (235.0, 128.0, 128.0), (63.0, 102.0, 240.0), (120.0, 90.0, 160.0)] {
            let want = rgb(&plain, y, cb, cr);
            let got = rgb(&twice, squeeze_y(y), squeeze_c(cb), squeeze_c(cr));
            assert!(close(want, got), "{want:?} vs {got:?}");
        }
    }
}
