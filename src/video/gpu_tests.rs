//! What the shader draws, compared with the same arithmetic on the CPU (`color.rs`, `tone.rs`, `geometry.rs`).
//!
//! No window and no GPU: DirectX 12 on WARP, the software adapter that every Windows has, which is also where the
//! window is drawn on a computer without a usable GPU.

use filmcraft_color::{ColorInfo, Matrix, Range, Transfer};
use filmcraft_frame::Chroma;

use super::super::geometry::rotate_uv;
use super::super::tone::{linear_to_srgb, tonemap_linear};
use super::*;

/// Neither side is a multiple of what a row of a copy is aligned to.
const SIZE: (u32, u32) = (62, 34);

/// A device of WARP, asked for as the window asks: with the 16-bit textures, or as in an adapter without them.
fn warp(sixteen: bool) -> (wgpu::Device, wgpu::Queue) {
    use eframe::egui_wgpu::WgpuSetup;
    let options = crate::with_16_bit_textures(eframe::NativeOptions::default());
    // A second start of the window clones the options: the request goes with them.
    let WgpuSetup::CreateNew(create) = options.wgpu_options.wgpu_setup.clone() else { panic!("a setup of its own") };
    let mut instance = eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle().instance_descriptor;
    instance.backends = wgpu::Backends::DX12;
    instance.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
    let instance = wgpu::Instance::new(instance);
    let software = wgpu::RequestAdapterOptions { force_fallback_adapter: true, ..Default::default() };
    let adapter = pollster::block_on(instance.request_adapter(&software)).expect("WARP");
    assert_eq!(adapter.get_info().device_type, wgpu::DeviceType::Cpu, "{:?}", adapter.get_info());
    let mut wanted = (create.device_descriptor)(&adapter);
    assert!(adapter.features().contains(wanted.required_features), "asks for what the adapter does not have");
    assert!(wanted.required_features.contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM), "WARP has them");
    if !sixteen {
        wanted.required_features.remove(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);
    }
    pollster::block_on(adapter.request_device(&wanted)).expect("a device")
}

/// The pixels of `frame`, turned `rotation` quarters, in a target of its own size.
fn draw(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, frame: &Frame, rotation: u8) -> (u32, u32, Vec<u8>) {
    let gpu = VideoGpu::on(device, queue, format).expect("the pipeline");
    gpu.upload(frame, (1, 1), rotation, Some(1000.0)).expect("the frame goes up");
    let (width, height) = if rotation % 2 == 1 { (frame.height, frame.width) } else { (frame.width, frame.height) };
    let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let read = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut pass = encoder
        .begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        })
        .forget_lifetime();
    let whole = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32));
    let info = egui::PaintCallbackInfo { viewport: whole, clip_rect: whole, pixels_per_point: 1.0, screen_size_px: [width, height] };
    VideoCallback { gpu: gpu.inner.clone(), aspect: gpu.aspect.clone() }.paint(info, &mut pass, &CallbackResources::default());
    drop(pass);
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &read,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(height) },
        },
        size,
    );
    queue.submit([encoder.finish()]);
    let (tell, told) = std::sync::mpsc::channel();
    read.slice(..).map_async(wgpu::MapMode::Read, move |mapped| tell.send(mapped).expect("the test waits"));
    device.poll(wgpu::PollType::wait_indefinitely()).expect("the drawing ends");
    told.recv().expect("an answer").expect("the pixels");
    let bytes = read.slice(..).get_mapped_range().expect("mapped").to_vec();
    (width, height, bytes.chunks(row as usize).flat_map(|line| line[..width as usize * 4].to_vec()).collect())
}

/// Four corners of different colours, as the codes of 8 bits of (Y, Cb, Cr): top left, top right, bottom left, bottom
/// right.
const CORNERS: [[f32; 3]; 4] = [[180.0, 128.0, 128.0], [81.0, 90.0, 240.0], [145.0, 54.0, 34.0], [41.0, 240.0, 110.0]];

/// A frame of [`CORNERS`], with `bits` in each sample, stored as the decoding thread stores them.
fn frame(bits: u32, chroma: Chroma, color: ColorInfo) -> Frame {
    let (w, h) = SIZE;
    let (cw, ch) = chroma_dims(w, h, chroma);
    let plane = |n: usize, w: u32, h: u32| -> Arc<Vec<u8>> {
        let mut out = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let code = CORNERS[usize::from(y >= h / 2) * 2 + usize::from(x >= w / 2)][n];
                if bits == 8 {
                    out.push(code as u8);
                } else {
                    out.extend_from_slice(&((code / 255.0 * 65535.0).round() as u16).to_le_bytes());
                }
            }
        }
        Arc::new(out)
    };
    let planes = [plane(0, w, h), plane(1, cw, ch), plane(2, cw, ch)];
    let planes = if bits == 8 { Planes::U8(planes) } else { Planes::U16(planes) };
    Frame { width: w, height: h, chroma, bits, planes, color, pts: 0.0 }
}

/// What the CPU says the middle of each corner of the screen has, in codes of 8 bits.
fn expected(color: &ColorInfo, rotation: u8) -> [[f32; 3]; 4] {
    [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)].map(|(u, v)| {
        let (u, v) = rotate_uv(rotation, u, v);
        let [y, cb, cr] = CORNERS[usize::from(v > 0.5) * 2 + usize::from(u > 0.5)];
        let rgb = yuv_to_rgb(color).apply(y, cb, cr);
        let tone = ToneMapParams::for_color(color, 1000.0, tone::env_operator());
        let shown = if tone.mode.is_active() { tonemap_linear(rgb, tone.mode, tone.peak_nits, tone.operator).map(linear_to_srgb) } else { rgb };
        shown.map(|v| v * 255.0)
    })
}

fn assert_drawn(what: &str, (width, height, pixels): (u32, u32, Vec<u8>), want: [[f32; 3]; 4]) {
    for (n, want) in want.into_iter().enumerate() {
        let (x, y) = (width as usize * (1 + n % 2 * 2) / 4, height as usize * (1 + n / 2 * 2) / 4);
        let at = (y * width as usize + x) * 4;
        let got = &pixels[at..at + 4];
        assert_eq!(got[3], 255, "{what}: nothing was drawn at {x},{y}");
        for (got, want) in got.iter().zip(want) {
            assert!((f32::from(*got) - want).abs() <= 2.0, "{what}: corner {n} is {:?} and the CPU says {want:?}", &pixels[at..at + 4]);
        }
    }
}

/// Video of 8 and of 10 bits, SDR and HDR, in every rotation, on a device with the 16-bit textures and on one without
/// them, into a target that encodes by itself and one that does not.
#[test]
fn the_picture_is_the_one_the_cpu_computes() {
    let limited = ColorInfo::REC709;
    let full = ColorInfo { range: Range::Full, matrix: Matrix::Bt601, ..ColorInfo::REC709 };
    let pq = ColorInfo { transfer: Transfer::Pq, matrix: Matrix::Bt2020Ncl, ..ColorInfo::REC709 };
    let hlg = ColorInfo { transfer: Transfer::Hlg, matrix: Matrix::Bt2020Ncl, ..ColorInfo::REC709 };
    for sixteen in [true, false] {
        let (device, queue) = warp(sixteen);
        for (name, bits, chroma, color) in [
            ("8-bit", 8, Chroma::C420, limited),
            ("8-bit full range", 8, Chroma::C444, full),
            ("10-bit", 10, Chroma::C420, limited),
            ("10-bit PQ", 10, Chroma::C420, pq),
            ("10-bit HLG", 10, Chroma::C422, hlg),
        ] {
            let frame = frame(bits, chroma, color);
            for format in [wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureFormat::Rgba8UnormSrgb] {
                for rotation in 0..4 {
                    let what = format!("{name}, 16-bit textures {sixteen}, {format:?}, rotation {rotation}");
                    assert_drawn(&what, draw(&device, &queue, format, &frame, rotation), expected(&color, rotation));
                }
            }
        }
    }
}

/// 10-bit video goes up in 16-bit textures where the device has them, and only there.
#[test]
fn ten_bits_take_the_16_bit_textures_where_there_are_any() {
    for (sixteen, texture) in [(true, "r16unorm"), (false, "r8unorm (device sem 16-bit norm)")] {
        let (device, queue) = warp(sixteen);
        let gpu = VideoGpu::on(&device, &queue, wgpu::TextureFormat::Rgba8Unorm).expect("the pipeline");
        gpu.upload(&frame(10, Chroma::C420, ColorInfo::REC709), (1, 1), 0, None).expect("the frame goes up");
        assert!(gpu.pipeline_label().is_some_and(|label| label.ends_with(texture)), "{:?}", gpu.pipeline_label());
    }
}

/// Graphics that refuse the pipeline cost the picture, and not the app.
#[test]
fn a_refused_pipeline_is_an_error_and_not_a_panic() {
    let (device, queue) = warp(true);
    // The shader writes floats, which this target cannot take.
    let refused = VideoGpu::on(&device, &queue, wgpu::TextureFormat::Rgba8Uint);
    assert!(refused.is_err_and(|why| !why.is_empty()));
    VideoGpu::on(&device, &queue, wgpu::TextureFormat::Rgba8Unorm).expect("the device still works");
}
