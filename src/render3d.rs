//! 3D-отрисовка на wgpu. Один и тот же код рисует в окне (картинка внутри egui)
//! и в командной строке (`render файл.sc2 out.png`, без окна).
//! Цвет считается в линейном пространстве, цель — Rgba8UnormSrgb с 4× MSAA,
//! глубина обратная (1 — близко), бесконечная дальняя плоскость.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;

use blitz_formats::mesh::MeshData;
use blitz_formats::model::{self, Model};
use blitz_formats::picture::RgbaImage;
use blitz_formats::play::Player;
use blitz_formats::{sc2, skeleton};
use eframe::wgpu;
use wgpu::util::DeviceExt;

use crate::scene3d::{self, LoadedScene, TexImage};

pub const SAMPLES: u32 = 4;
pub const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
/// Тот же цвет без sRGB-пометки — так его ждёт egui.
pub const VIEW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const OBJECT_FLOATS: usize = 40;
const GLOBALS_FLOATS: usize = 40;
/// Признак листа SpeedTree в z нормали (см. `world_pos` в шейдере).
const BILLBOARD_FLAG: f32 = 1000.0;

const SHADER: &str = r#"
struct Globals {
    view_proj: mat4x4<f32>,
    cam_pos: vec4<f32>,
    light_dir: vec4<f32>,
    params: vec4<f32>,
    wire_color: vec4<f32>,
    cam_right: vec4<f32>,
    cam_up: vec4<f32>,
};
struct Object {
    model: mat4x4<f32>,
    normal: mat4x4<f32>,
    color: vec4<f32>,
    flags: vec4<f32>,
};
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var<storage, read> objects: array<Object>;
@group(1) @binding(0) var t_albedo: texture_2d<f32>;
@group(1) @binding(1) var s_albedo: sampler;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) nrm: vec3<f32>,
    @location(2) uv: vec2<f32>,
};
struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) nrm: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) wpos: vec3<f32>,
    @location(3) @interpolate(flat) color: vec4<f32>,
    @location(4) @interpolate(flat) flags: vec4<f32>,
};

// Лист SpeedTree: pos — опора, nrm.xy — смещение угла карточки, nrm.z > 500 — признак.
// Карточка откладывается вправо и вверх по экрану: всегда повёрнута к камере, как в игре.
fn world_pos(o: Object, pos: vec3<f32>, nrm: vec3<f32>) -> vec4<f32> {
    let w = o.model * vec4<f32>(pos, 1.0);
    if (nrm.z > 500.0) {
        let scale = length(o.model[0].xyz);
        return vec4<f32>(w.xyz + (g.cam_right.xyz * nrm.x + g.cam_up.xyz * nrm.y) * scale, 1.0);
    }
    return w;
}

@vertex
fn vs_main(v: VsIn, @builtin(instance_index) inst: u32) -> VsOut {
    let o = objects[inst];
    let w = world_pos(o, v.pos, v.nrm);
    var out: VsOut;
    out.clip = g.view_proj * w;
    out.nrm = (o.normal * vec4<f32>(v.nrm, 0.0)).xyz;
    if (v.nrm.z > 500.0) {
        // У листьев нормалей нет: свет как у кроны сверху.
        out.nrm = vec3<f32>(0.0, 0.0, 1.0);
    }
    out.uv = v.uv;
    out.wpos = w.xyz;
    out.color = o.color;
    out.flags = o.flags;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let texel = textureSample(t_albedo, s_albedo, in.uv);
    var base = in.color;
    if (g.params.y > 0.5) {
        base = base * texel;
    }
    if (in.flags.x > 0.0 && base.a < in.flags.x) {
        discard;
    }
    var col = base.rgb;
    if (g.params.x > 0.5) {
        var n = in.nrm;
        let len = length(n);
        if (len < 1e-6) {
            n = vec3<f32>(0.0, 0.0, 1.0);
        } else {
            n = n / len;
        }
        let v = normalize(g.cam_pos.xyz - in.wpos);
        // Освещение с двух сторон: нормаль всегда к зрителю.
        if (dot(n, v) < 0.0) {
            n = -n;
        }
        let l = normalize(g.light_dir.xyz);
        let diff = max(dot(n, l), 0.0);
        let sky = mix(0.16, 0.30, clamp(n.z * 0.5 + 0.5, 0.0, 1.0));
        let h = normalize(l + v);
        let spec = pow(max(dot(n, h), 0.0), 40.0) * 0.05;
        col = col * (sky + diff * 0.9) + vec3<f32>(spec);
    }
    if (in.flags.y > 0.5) {
        col = mix(col, vec3<f32>(1.0, 0.5, 0.08), 0.35);
    }
    // Непрозрачные части пишут альфу 1: иначе картинка просвечивает (альфа текстуры — не прозрачность).
    let a = select(1.0, base.a, in.flags.z > 0.5);
    return vec4<f32>(col, a);
}

struct WireIn {
    @location(0) pos: vec3<f32>,
    @location(1) nrm: vec3<f32>,
};

@vertex
fn vs_wire(v: WireIn, @builtin(instance_index) inst: u32) -> @builtin(position) vec4<f32> {
    let o = objects[inst];
    var c = g.view_proj * world_pos(o, v.pos, v.nrm);
    c.z = c.z * 1.002;
    return c;
}

@fragment
fn fs_wire() -> @location(0) vec4<f32> {
    return g.wire_color;
}

struct LineIn {
    @location(0) pos: vec3<f32>,
    @location(1) color: vec4<f32>,
};
struct LineOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_line(v: LineIn) -> LineOut {
    var out: LineOut;
    var c = g.view_proj * vec4<f32>(v.pos, 1.0);
    c.z = c.z * 1.002;
    out.clip = c;
    out.color = v.color;
    return out;
}

@fragment
fn fs_line(in: LineOut) -> @location(0) vec4<f32> {
    return in.color;
}
"#;

fn f32_bytes(v: &[f32]) -> &[u8] {
    // f32 без заполнителей, выравнивание u8 = 1.
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

fn u32_bytes(v: &[u32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

/// Выполнить future до конца (wgpu на ПК отвечает почти сразу).
pub fn block_on<F: std::future::Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Конвейеры и общие ресурсы (одни на всё окно).
pub struct Renderer {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    scene_layout: wgpu::BindGroupLayout,
    tex_layout: wgpu::BindGroupLayout,
    solid: wgpu::RenderPipeline,
    blend: wgpu::RenderPipeline,
    wire: wgpu::RenderPipeline,
    lines: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    white: wgpu::BindGroup,
    pub adapter_name: String,
}

const MESH_ATTRS: [wgpu::VertexAttribute; 3] = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2];
const WIRE_ATTRS: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3];
const LINE_ATTRS: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4];

#[allow(clippy::too_many_arguments)]
fn make_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    vs: &str,
    fs: &str,
    buffers: &[Option<wgpu::VertexBufferLayout>],
    topology: wgpu::PrimitiveTopology,
    blend: bool,
    depth_write: bool,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(vs),
        layout: Some(layout),
        vertex: wgpu::VertexState { module: shader, entry_point: Some(vs), compilation_options: Default::default(), buffers },
        primitive: wgpu::PrimitiveState {
            topology,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(depth_write),
            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState { count: SAMPLES, mask: !0, alpha_to_coverage_enabled: false },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: COLOR_FORMAT,
                blend: blend.then_some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

impl Renderer {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, adapter_name: String) -> Result<Renderer, String> {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("blitz3d"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: NonZeroU64::new((GLOBALS_FLOATS * 4) as u64) },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new((OBJECT_FLOATS * 4) as u64),
                    },
                    count: None,
                },
            ],
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("albedo"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let full = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("full"), bind_group_layouts: &[Some(&scene_layout), Some(&tex_layout)], immediate_size: 0 });
        let only_scene = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("scene"), bind_group_layouts: &[Some(&scene_layout)], immediate_size: 0 });
        let mesh_vb = [Some(wgpu::VertexBufferLayout { array_stride: 32, step_mode: wgpu::VertexStepMode::Vertex, attributes: &MESH_ATTRS })];
        let wire_vb = [Some(wgpu::VertexBufferLayout { array_stride: 32, step_mode: wgpu::VertexStepMode::Vertex, attributes: &WIRE_ATTRS })];
        let line_vb = [Some(wgpu::VertexBufferLayout { array_stride: 28, step_mode: wgpu::VertexStepMode::Vertex, attributes: &LINE_ATTRS })];
        let tri = wgpu::PrimitiveTopology::TriangleList;
        let lst = wgpu::PrimitiveTopology::LineList;
        let solid = make_pipeline(&device, &full, &shader, "vs_main", "fs_main", &mesh_vb, tri, false, true);
        let blend = make_pipeline(&device, &full, &shader, "vs_main", "fs_main", &mesh_vb, tri, true, false);
        let wire = make_pipeline(&device, &only_scene, &shader, "vs_wire", "fs_wire", &wire_vb, lst, true, false);
        let lines = make_pipeline(&device, &only_scene, &shader, "vs_line", "fs_line", &line_vb, lst, true, false);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("albedo"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 8,
            ..Default::default()
        });
        let white_img = TexImage { width: 1, height: 1, mips: vec![vec![255, 255, 255, 255]], name: "white".into(), source_size: (1, 1) };
        let mut r = Renderer {
            white: {
                let t = upload_texture(&device, &queue, &white_img);
                let v = t.create_view(&Default::default());
                texture_bind(&device, &tex_layout, &sampler, &v)
            },
            device,
            queue,
            scene_layout,
            tex_layout,
            solid,
            blend,
            wire,
            lines,
            sampler,
            adapter_name,
        };
        if let Some(e) = block_on(scope.pop()) {
            return Err(format!("ошибка видеоконвейера: {e}"));
        }
        r.adapter_name = r.adapter_name.trim().to_string();
        Ok(r)
    }

    /// Свой видеоадаптер без окна (для командной строки).
    pub fn headless() -> Result<Renderer, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() }))
            .map_err(|e| format!("нет подходящего видеоадаптера: {e}"))?;
        let info = adapter.get_info();
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("blitz-headless"),
            required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
            ..Default::default()
        }))
        .map_err(|e| format!("видеоадаптер не запустился: {e}"))?;
        Renderer::new(device, queue, format!("{} ({:?})", info.name, info.backend))
    }
}

fn upload_texture(device: &wgpu::Device, queue: &wgpu::Queue, t: &TexImage) -> wgpu::Texture {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(&t.name),
        size: wgpu::Extent3d { width: t.width, height: t.height, depth_or_array_layers: 1 },
        mip_level_count: t.mips.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: COLOR_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (i, px) in t.mips.iter().enumerate() {
        let (w, h) = ((t.width >> i).max(1), (t.height >> i).max(1));
        if px.len() != (w * h * 4) as usize {
            break;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: i as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            px,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
    tex
}

fn texture_bind(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, sampler: &wgpu::Sampler, view: &wgpu::TextureView) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) }],
    })
}

/// Гладкие нормали по треугольникам (если в файле их нет).
pub fn compute_normals(pos: &[[f32; 3]], idx: &[u32]) -> Vec<[f32; 3]> {
    let mut n = vec![[0f32; 3]; pos.len()];
    for t in idx.chunks_exact(3) {
        let (a, b, c) = (t[0] as usize, t[1] as usize, t[2] as usize);
        if a >= pos.len() || b >= pos.len() || c >= pos.len() {
            continue;
        }
        let e1 = [pos[b][0] - pos[a][0], pos[b][1] - pos[a][1], pos[b][2] - pos[a][2]];
        let e2 = [pos[c][0] - pos[a][0], pos[c][1] - pos[a][1], pos[c][2] - pos[a][2]];
        let f = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
        for &v in &[a, b, c] {
            for k in 0..3 {
                n[v][k] += f[k];
            }
        }
    }
    for v in &mut n {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        if l > 1e-20 {
            for k in v.iter_mut() {
                *k /= l;
            }
        }
    }
    n
}

struct GpuMesh {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    index_count: u32,
    wire: Option<(wgpu::Buffer, u32)>,
}

/// Отрезки в мировых координатах (сетка пола, габариты, нормали).
#[derive(Default)]
pub struct LineBatch {
    pub data: Vec<f32>,
}

impl LineBatch {
    pub fn line(&mut self, a: [f32; 3], b: [f32; 3], c: [f32; 4]) {
        self.data.extend_from_slice(&[a[0], a[1], a[2], c[0], c[1], c[2], c[3], b[0], b[1], b[2], c[0], c[1], c[2], c[3]]);
    }

    pub fn vertices(&self) -> u32 {
        (self.data.len() / 7) as u32
    }

    /// Рёбра коробки, повёрнутой матрицей `m`.
    pub fn box_lines(&mut self, m: &[f32; 16], mn: [f32; 3], mx: [f32; 3], c: [f32; 4]) {
        let p = |i: usize| {
            let v = [if i & 1 == 0 { mn[0] } else { mx[0] }, if i & 2 == 0 { mn[1] } else { mx[1] }, if i & 4 == 0 { mn[2] } else { mx[2] }];
            model::transform_point(m, v)
        };
        for (a, b) in [(0, 1), (2, 3), (4, 5), (6, 7), (0, 2), (1, 3), (4, 6), (5, 7), (0, 4), (1, 5), (2, 6), (3, 7)] {
            self.line(p(a), p(b), c);
        }
    }
}

/// Сцена на видеокарте.
pub struct GpuScene {
    meshes: Vec<Option<GpuMesh>>,
    /// Скин-сетки в позе скелета: свои вершины у каждой части (у одинаковых
    /// светофоров одна сетка, а позы разные). Нет записи — вершины как в файле.
    skinned: HashMap<usize, wgpu::Buffer>,
    /// Скин-части в позе, которые сейчас не рисуются и потому не пересчитаны.
    skin_stale: HashSet<usize>,
    textures: Vec<(wgpu::Texture, wgpu::BindGroup)>,
    mat_tex: Vec<Option<usize>>,
    objects: wgpu::Buffer,
    object_data: Vec<f32>,
    globals: wgpu::Buffer,
    scene_bg: wgpu::BindGroup,
    lines: Option<(wgpu::Buffer, u32)>,
    pub texture_bytes: usize,
    pub texture_count: usize,
    pub skipped_meshes: usize,
}

pub struct FrameParams<'a> {
    pub view_proj: [f32; 16],
    pub cam_pos: [f32; 3],
    /// Вправо и вверх по экрану (для листьев SpeedTree).
    pub cam_right: [f32; 3],
    pub cam_up: [f32; 3],
    pub light_dir: [f32; 3],
    pub textures: bool,
    pub lighting: bool,
    pub fill: bool,
    pub wire: bool,
    pub opaque: &'a [usize],
    pub blended: &'a [usize],
    pub clear: [f64; 3],
}

impl GpuScene {
    pub fn upload(r: &Renderer, s: &LoadedScene) -> Result<GpuScene, String> {
        let scope = r.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let model = &s.model;
        let mut skipped = 0;
        let meshes: Vec<Option<GpuMesh>> = model
            .meshes
            .iter()
            .map(|md| {
                let m = upload_mesh(r, md);
                if m.is_none() && !md.positions.is_empty() {
                    skipped += 1;
                }
                m
            })
            .collect();
        // Текстуры: каждую один раз, даже если она у нескольких материалов.
        let mut textures = Vec::new();
        let mut by_ptr: std::collections::HashMap<*const TexImage, usize> = std::collections::HashMap::new();
        let mut texture_bytes = 0;
        let mut mat_tex = Vec::with_capacity(model.materials.len());
        for i in 0..model.materials.len() {
            let t = s.textures.get(i).and_then(|t| t.as_ref());
            mat_tex.push(t.map(|t| {
                *by_ptr.entry(Arc::as_ptr(t)).or_insert_with(|| {
                    let tex = upload_texture(&r.device, &r.queue, t);
                    let view = tex.create_view(&Default::default());
                    let bg = texture_bind(&r.device, &r.tex_layout, &r.sampler, &view);
                    texture_bytes += t.bytes();
                    textures.push((tex, bg));
                    textures.len() - 1
                })
            }));
        }
        let mut object_data = Vec::with_capacity(model.parts.len().max(1) * OBJECT_FLOATS);
        for p in &model.parts {
            let w = model.part_world(p);
            let nm = model::normal_matrix(&w);
            let mat = &model.materials[p.material];
            let textured = mat_tex.get(p.material).copied().flatten().is_some();
            let shade = if textured { 1.0 } else { 0.72 };
            object_data.extend_from_slice(&w);
            object_data.extend_from_slice(&nm);
            object_data.extend_from_slice(&[shade, shade, shade, 1.0]);
            let cutoff = if mat.alpha_test {
                mat.alpha_cutoff
            } else if mat.alpha_blend {
                0.01
            } else {
                0.0
            };
            object_data.extend_from_slice(&[cutoff, 0.0, if mat.alpha_blend { 1.0 } else { 0.0 }, 0.0]);
        }
        if object_data.is_empty() {
            object_data.resize(OBJECT_FLOATS, 0.0);
        }
        let objects = r.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("objects"),
            contents: f32_bytes(&object_data),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });
        let globals = r.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: (GLOBALS_FLOATS * 4) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let scene_bg = r.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene"),
            layout: &r.scene_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: objects.as_entire_binding() },
            ],
        });
        if let Some(e) = block_on(scope.pop()) {
            return Err(format!("не хватило видеопамяти: {e}"));
        }
        let texture_count = textures.len();
        Ok(GpuScene {
            meshes,
            skinned: HashMap::new(),
            skin_stale: HashSet::new(),
            textures,
            mat_tex,
            objects,
            object_data,
            globals,
            scene_bg,
            lines: None,
            texture_bytes,
            texture_count,
            skipped_meshes: skipped,
        })
    }

    /// Скин-сетки узлов `nodes` — в позу скелета из сценария (вершины переносятся
    /// костями на процессоре). Узел без позы — сетка снова как в файле. `visible` —
    /// какие части сейчас рисуются: невидимые (другие LOD, скрытые узлы) не
    /// пересчитываются, пока их не покажут (`refresh_skins`).
    pub fn set_skins(&mut self, r: &Renderer, model: &Model, player: &Player, nodes: &[usize], visible: Option<&[bool]>) {
        let mut work: Vec<(usize, &skeleton::Pose)> = Vec::new();
        for &n in nodes {
            let Some(node) = model.nodes.get(n) else { continue };
            let pose = player.pose(n);
            for &pi in &node.parts {
                let p = &model.parts[pi];
                if p.joints.is_empty() {
                    continue;
                }
                let md = &model.meshes[p.mesh];
                let Some(sp) = pose.filter(|_| md.joints.len() == md.positions.len() && !md.positions.is_empty()) else {
                    self.skinned.remove(&pi);
                    self.skin_stale.remove(&pi);
                    continue;
                };
                if !matches!(self.meshes.get(p.mesh), Some(Some(_))) {
                    continue;
                }
                if visible.is_some_and(|v| !v.get(pi).copied().unwrap_or(false)) {
                    self.skin_stale.insert(pi);
                    continue;
                }
                self.skin_stale.remove(&pi);
                work.push((pi, &sp.pose));
            }
        }
        // В одном потоке: запуск потоков в Windows дороже самого счёта
        // (58 тыс. вершин хэллоуинского ангара — около 1,5 мс).
        for (pi, pose) in work {
            let p = &model.parts[pi];
            let md = &model.meshes[p.mesh];
            let (pos, nrm) = skeleton::skin_vertices(md, &p.joints, &pose.skin);
            let v = vertex_data(md, Some((&pos, &nrm)));
            let bytes = f32_bytes(&v);
            match self.skinned.get(&pi) {
                Some(b) if b.size() == bytes.len() as u64 => r.queue.write_buffer(b, 0, bytes),
                _ => {
                    let b = r.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("skin"),
                        contents: bytes,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    });
                    self.skinned.insert(pi, b);
                }
            }
        }
    }

    /// Досчитать скин-части, которые стали видны: сменили LOD, показали узел,
    /// включилось состояние (поза могла уже не меняться — анимация закончилась).
    pub fn refresh_skins(&mut self, r: &Renderer, model: &Model, player: &Player, visible: &[bool]) {
        let mut nodes: Vec<usize> = self.skin_stale.iter().filter(|&&pi| visible.get(pi).copied().unwrap_or(false)).map(|&pi| model.parts[pi].node).collect();
        if nodes.is_empty() {
            return;
        }
        nodes.sort_unstable();
        nodes.dedup();
        self.set_skins(r, model, player, &nodes, Some(visible));
    }

    /// Буфер вершин части: в позе скелета, если она есть, иначе общий у сетки.
    fn vertex_buffer<'a>(&'a self, pi: usize, m: &'a GpuMesh) -> &'a wgpu::Buffer {
        if self.skinned.is_empty() {
            return &m.vbuf;
        }
        self.skinned.get(&pi).unwrap_or(&m.vbuf)
    }

    /// Новые мировые матрицы частей узлов `nodes` (во время игры сцены).
    /// Соседние части записываются в видеопамять одним куском.
    pub fn set_node_worlds(&mut self, r: &Renderer, model: &Model, worlds: &[[f32; 16]], nodes: &[usize]) {
        let mut parts: Vec<usize> = nodes.iter().filter_map(|&n| model.nodes.get(n)).flat_map(|n| n.parts.iter().copied()).collect();
        if parts.is_empty() {
            return;
        }
        parts.sort_unstable();
        parts.dedup();
        for &pi in &parts {
            let off = pi * OBJECT_FLOATS;
            let Some(w) = worlds.get(model.parts[pi].node) else { continue };
            if off + 32 > self.object_data.len() {
                continue;
            }
            self.object_data[off..off + 16].copy_from_slice(w);
            self.object_data[off + 16..off + 32].copy_from_slice(&model::normal_matrix(w));
        }
        let mut i = 0;
        while i < parts.len() {
            let mut j = i;
            while j + 1 < parts.len() && parts[j + 1] == parts[j] + 1 {
                j += 1;
            }
            let (a, b) = (parts[i] * OBJECT_FLOATS, (parts[j] + 1) * OBJECT_FLOATS);
            if b <= self.object_data.len() {
                r.queue.write_buffer(&self.objects, (a * 4) as u64, f32_bytes(&self.object_data[a..b]));
            }
            i = j + 1;
        }
    }

    /// Подсветка выбранных частей.
    pub fn set_highlight(&mut self, r: &Renderer, part: usize, on: bool) {
        let off = part * OBJECT_FLOATS + 37;
        if off >= self.object_data.len() {
            return;
        }
        self.object_data[off] = if on { 1.0 } else { 0.0 };
        let start = part * OBJECT_FLOATS;
        r.queue.write_buffer(&self.objects, (start * 4) as u64, f32_bytes(&self.object_data[start..start + OBJECT_FLOATS]));
    }

    pub fn set_lines(&mut self, r: &Renderer, batch: &LineBatch) {
        self.lines = (batch.vertices() > 0).then(|| {
            let b = r.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("lines"), contents: f32_bytes(&batch.data), usage: wgpu::BufferUsages::VERTEX });
            (b, batch.vertices())
        });
    }

    /// Рёбра треугольников для каркаса (строятся при первом включении).
    fn ensure_wire(&mut self, r: &Renderer, model: &Model, parts: &[usize]) {
        for &pi in parts {
            let mi = model.parts[pi].mesh;
            let Some(Some(gm)) = self.meshes.get_mut(mi) else { continue };
            if gm.wire.is_some() {
                continue;
            }
            let md = &model.meshes[mi];
            let n = md.positions.len() as u32;
            let mut idx = Vec::with_capacity(md.indices.len() * 2);
            for t in md.indices.chunks_exact(3) {
                if t.iter().any(|&i| i >= n) {
                    continue;
                }
                idx.extend_from_slice(&[t[0], t[1], t[1], t[2], t[2], t[0]]);
            }
            if idx.is_empty() {
                idx.extend_from_slice(&[0, 0]);
            }
            let b = r.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("wire"), contents: u32_bytes(&idx), usage: wgpu::BufferUsages::INDEX });
            gm.wire = Some((b, idx.len() as u32));
        }
    }

    pub fn triangles(&self, model: &Model, parts: &[usize]) -> u64 {
        parts.iter().filter_map(|&pi| self.meshes.get(model.parts[pi].mesh)?.as_ref()).map(|m| (m.index_count / 3) as u64).sum()
    }

    fn draw_parts(&self, pass: &mut wgpu::RenderPass<'_>, r: &Renderer, model: &Model, parts: &[usize]) -> u32 {
        let mut cur_mat = usize::MAX;
        let mut cur_mesh = usize::MAX;
        // Часть со своими вершинами (скин в позе) — после неё буфер ставится заново.
        let mut cur_skin = usize::MAX;
        let mut draws = 0;
        for &pi in parts {
            let p = &model.parts[pi];
            let Some(Some(m)) = self.meshes.get(p.mesh) else { continue };
            if p.material != cur_mat {
                let bg = self.mat_tex.get(p.material).copied().flatten().map(|i| &self.textures[i].1).unwrap_or(&r.white);
                pass.set_bind_group(1, bg, &[]);
                cur_mat = p.material;
            }
            let skin = if !p.joints.is_empty() && self.skinned.contains_key(&pi) { pi } else { usize::MAX };
            if p.mesh != cur_mesh || skin != cur_skin {
                pass.set_vertex_buffer(0, self.vertex_buffer(pi, m).slice(..));
                pass.set_index_buffer(m.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                cur_mesh = p.mesh;
                cur_skin = skin;
            }
            pass.draw_indexed(0..m.index_count, 0, pi as u32..pi as u32 + 1);
            draws += 1;
        }
        draws
    }

    /// Нарисовать кадр в цель. Возвращает число вызовов отрисовки.
    pub fn render(&mut self, r: &Renderer, model: &Model, t: &Target, f: &FrameParams) -> u32 {
        let mut g = Vec::with_capacity(GLOBALS_FLOATS);
        g.extend_from_slice(&f.view_proj);
        g.extend_from_slice(&[f.cam_pos[0], f.cam_pos[1], f.cam_pos[2], 1.0]);
        g.extend_from_slice(&[f.light_dir[0], f.light_dir[1], f.light_dir[2], 0.0]);
        g.extend_from_slice(&[if f.lighting { 1.0 } else { 0.0 }, if f.textures { 1.0 } else { 0.0 }, 0.0, 0.0]);
        g.extend_from_slice(&if f.fill { [0.02, 0.02, 0.025, 0.55] } else { [0.45, 0.75, 1.0, 0.9] });
        g.extend_from_slice(&[f.cam_right[0], f.cam_right[1], f.cam_right[2], 0.0]);
        g.extend_from_slice(&[f.cam_up[0], f.cam_up[1], f.cam_up[2], 0.0]);
        r.queue.write_buffer(&self.globals, 0, f32_bytes(&g));
        if f.wire {
            self.ensure_wire(r, model, f.opaque);
            self.ensure_wire(r, model, f.blended);
        }
        let mut draws = 0;
        let mut enc = r.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("scene") });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.msaa_view,
                    depth_slice: None,
                    resolve_target: Some(&t.color_view),
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: f.clear[0], g: f.clear[1], b: f.clear[2], a: 1.0 }), store: wgpu::StoreOp::Discard },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.scene_bg, &[]);
            if f.fill {
                pass.set_pipeline(&r.solid);
                draws += self.draw_parts(&mut pass, r, model, f.opaque);
                if !f.blended.is_empty() {
                    pass.set_pipeline(&r.blend);
                    draws += self.draw_parts(&mut pass, r, model, f.blended);
                }
            }
            if f.wire {
                pass.set_pipeline(&r.wire);
                let mut cur_mesh = usize::MAX;
                let mut cur_skin = usize::MAX;
                for &pi in f.opaque.iter().chain(f.blended) {
                    let mi = model.parts[pi].mesh;
                    let Some(Some(m)) = self.meshes.get(mi) else { continue };
                    let Some((wb, wn)) = &m.wire else { continue };
                    let skin = if !model.parts[pi].joints.is_empty() && self.skinned.contains_key(&pi) { pi } else { usize::MAX };
                    if mi != cur_mesh || skin != cur_skin {
                        pass.set_vertex_buffer(0, self.vertex_buffer(pi, m).slice(..));
                        pass.set_index_buffer(wb.slice(..), wgpu::IndexFormat::Uint32);
                        cur_mesh = mi;
                        cur_skin = skin;
                    }
                    pass.draw_indexed(0..*wn, 0, pi as u32..pi as u32 + 1);
                    draws += 1;
                }
            }
            if let Some((b, n)) = &self.lines {
                pass.set_pipeline(&r.lines);
                pass.set_vertex_buffer(0, b.slice(..));
                pass.draw(0..*n, 0..1);
                draws += 1;
            }
        }
        r.queue.submit([enc.finish()]);
        draws
    }
}

/// Вершины для видеокарты: [положение, нормаль, uv]. `skinned` — положения и
/// нормали в позе скелета вместо тех, что в файле.
fn vertex_data(md: &MeshData, skinned: Option<(&[[f32; 3]], &[[f32; 3]])>) -> Vec<f32> {
    let n = md.positions.len();
    let positions = skinned.map(|s| s.0).unwrap_or(&md.positions);
    let computed = match skinned {
        Some(_) if md.normals.len() != n => Some(compute_normals(positions, &md.indices)),
        Some(_) => None,
        None => (md.normals.len() != n).then(|| compute_normals(&md.positions, &md.indices)),
    };
    let normals = computed.as_deref().or(skinned.filter(|_| md.normals.len() == n).map(|s| s.1)).unwrap_or(&md.normals);
    let mut v: Vec<f32> = Vec::with_capacity(n * 8);
    for i in 0..n {
        let p = positions[i];
        let uv = md.uv0.get(i).copied().unwrap_or([0.0, 0.0]);
        if skinned.is_none() && md.billboard(i) {
            let c = md.pivots[i];
            v.extend_from_slice(&[c[0], c[1], c[2], p[0] - c[0], p[1] - c[1], BILLBOARD_FLAG, uv[0], uv[1]]);
        } else {
            let nn = normals[i];
            v.extend_from_slice(&[p[0], p[1], p[2], nn[0], nn[1], nn[2], uv[0], uv[1]]);
        }
    }
    v
}

fn upload_mesh(r: &Renderer, md: &MeshData) -> Option<GpuMesh> {
    if md.lines || md.positions.is_empty() || md.indices.len() < 3 {
        return None;
    }
    let n = md.positions.len();
    let v = vertex_data(md, None);
    let count = md.indices.len() / 3 * 3;
    let idx: Vec<u32> = md.indices[..count].iter().map(|&i| if (i as usize) < n { i } else { 0 }).collect();
    let vbuf = r.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("vb"), contents: f32_bytes(&v), usage: wgpu::BufferUsages::VERTEX });
    let ibuf = r.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("ib"), contents: u32_bytes(&idx), usage: wgpu::BufferUsages::INDEX });
    Some(GpuMesh { vbuf, ibuf, index_count: count as u32, wire: None })
}

/// Цель отрисовки: MSAA-буферы + итоговая картинка (её же показывает egui).
pub struct Target {
    pub width: u32,
    pub height: u32,
    msaa_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    color: wgpu::Texture,
    color_view: wgpu::TextureView,
    pub view_unorm: wgpu::TextureView,
}

impl Target {
    pub fn new(device: &wgpu::Device, w: u32, h: u32) -> Target {
        let (width, height) = (w.clamp(1, 8192), h.clamp(1, 8192));
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let make = |label: &str, format, samples, usage, views: &[wgpu::TextureFormat]| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: views,
            })
        };
        let msaa = make("msaa", COLOR_FORMAT, SAMPLES, wgpu::TextureUsages::RENDER_ATTACHMENT, &[]);
        let depth = make("depth", DEPTH_FORMAT, SAMPLES, wgpu::TextureUsages::RENDER_ATTACHMENT, &[]);
        let color = make(
            "color",
            COLOR_FORMAT,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            &[VIEW_FORMAT],
        );
        Target {
            width,
            height,
            msaa_view: msaa.create_view(&Default::default()),
            depth_view: depth.create_view(&Default::default()),
            color_view: color.create_view(&Default::default()),
            view_unorm: color.create_view(&wgpu::TextureViewDescriptor { format: Some(VIEW_FORMAT), ..Default::default() }),
            color,
        }
    }

    /// Прочитать картинку обратно (для командной строки).
    pub fn read(&self, r: &Renderer) -> Result<RgbaImage, String> {
        let bpr = (self.width * 4).div_ceil(256) * 256;
        let buf = r.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (bpr * self.height) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = r.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("readback") });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &self.color, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(self.height) } },
            wgpu::Extent3d { width: self.width, height: self.height, depth_or_array_layers: 1 },
        );
        r.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        r.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let mut img = RgbaImage::new(self.width, self.height);
        {
            let data = slice.get_mapped_range().map_err(|e| e.to_string())?;
            let row = self.width as usize * 4;
            for y in 0..self.height as usize {
                img.pixels[y * row..(y + 1) * row].copy_from_slice(&data[y * bpr as usize..y * bpr as usize + row]);
            }
        }
        buf.unmap();
        Ok(img)
    }
}

/// Камера-орбита вокруг точки; Z вверх, как в игре.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub target: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub dist: f32,
    pub fov_y: f32,
    /// Ближняя плоскость отсечения в полёте; без неё — по расстоянию до цели.
    pub near_override: Option<f32>,
}

impl Default for Camera {
    fn default() -> Self {
        Camera { target: [0.0; 3], yaw: 2.4, pitch: 0.4, dist: 10.0, fov_y: 40f32.to_radians(), near_override: None }
    }
}

/// Скорость полёта (единиц сцены — метров — в секунду) для уровня 1–9:
/// уровень 5 — 0.4 размера сцены в секунду, каждый шаг — ×2.5.
pub fn fly_speed(scale: f32, level: u8) -> f32 {
    scale.max(0.01) * 0.4 * 2.5f32.powi(level.clamp(1, 9) as i32 - 5)
}

fn norm(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-20);
    [v[0] / l, v[1] / l, v[2] / l]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl Camera {
    /// Единичный вектор от цели к глазу.
    fn dir(&self) -> [f32; 3] {
        let (cp, sp) = (self.pitch.cos(), self.pitch.sin());
        [cp * self.yaw.cos(), cp * self.yaw.sin(), sp]
    }

    pub fn eye(&self) -> [f32; 3] {
        let d = self.dir();
        [self.target[0] + self.dist * d[0], self.target[1] + self.dist * d[1], self.target[2] + self.dist * d[2]]
    }

    /// Повернуть взгляд, оставив глаз на месте (полёт).
    pub fn look(&mut self, dyaw: f32, dpitch: f32) {
        let e = self.eye();
        self.yaw += dyaw;
        self.pitch = (self.pitch + dpitch).clamp(-1.55, 1.55);
        let d = self.dir();
        for i in 0..3 {
            self.target[i] = e[i] - self.dist * d[i];
        }
    }

    /// Сдвинуть глаз и цель вместе.
    pub fn translate(&mut self, v: [f32; 3]) {
        for i in 0..3 {
            self.target[i] += v[i];
        }
    }

    /// Направление полёта: вперёд — по взгляду, вправо — по горизонтали, вверх — по миру
    /// (доли −1…1). Единичный вектор, или нули, если стоим на месте.
    pub fn fly_dir(&self, forward: f32, right: f32, up: f32) -> [f32; 3] {
        let (f, s, _) = self.basis();
        let v = [f[0] * forward + s[0] * right, f[1] * forward + s[1] * right, f[2] * forward + s[2] * right + up];
        let l = dot(v, v).sqrt();
        if l < 1e-6 {
            [0.0; 3]
        } else {
            [v[0] / l, v[1] / l, v[2] / l]
        }
    }

    /// Вперёд, вправо, вверх.
    pub fn basis(&self) -> ([f32; 3], [f32; 3], [f32; 3]) {
        let e = self.eye();
        let f = norm([self.target[0] - e[0], self.target[1] - e[1], self.target[2] - e[2]]);
        let mut s = cross(f, [0.0, 0.0, 1.0]);
        if dot(s, s) < 1e-10 {
            s = [1.0, 0.0, 0.0];
        }
        let s = norm(s);
        let u = cross(s, f);
        (f, s, u)
    }

    fn near(&self) -> f32 {
        match self.near_override {
            Some(n) => n.max(1e-4),
            None => (self.dist * 0.002).clamp(0.002, 2.0),
        }
    }

    pub fn view_proj(&self, aspect: f32) -> [f32; 16] {
        let e = self.eye();
        let (f, s, u) = self.basis();
        let view = [s[0], u[0], -f[0], 0.0, s[1], u[1], -f[1], 0.0, s[2], u[2], -f[2], 0.0, -dot(s, e), -dot(u, e), dot(f, e), 1.0];
        let k = 1.0 / (self.fov_y * 0.5).tan();
        let near = self.near();
        // Обратная глубина, дальняя плоскость в бесконечности.
        let proj = [k / aspect.max(1e-6), 0.0, 0.0, 0.0, 0.0, k, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, near, 0.0];
        model::mul(&proj, &view)
    }

    /// Свет сверху-слева из-за плеча зрителя.
    pub fn light_dir(&self) -> [f32; 3] {
        let (f, s, u) = self.basis();
        norm([
            -f[0] * 0.45 - s[0] * 0.35 + u[0] * 0.5,
            -f[1] * 0.45 - s[1] * 0.35 + u[1] * 0.5,
            -f[2] * 0.45 - s[2] * 0.35 + u[2] * 0.5 + 0.35,
        ])
    }

    /// Луч через точку экрана (x, y в −1…1, y вверх).
    pub fn ray(&self, x: f32, y: f32, aspect: f32) -> ([f32; 3], [f32; 3]) {
        let (f, s, u) = self.basis();
        let t = (self.fov_y * 0.5).tan();
        let d = norm([
            f[0] + s[0] * x * t * aspect + u[0] * y * t,
            f[1] + s[1] * x * t * aspect + u[1] * y * t,
            f[2] + s[2] * x * t * aspect + u[2] * y * t,
        ]);
        (self.eye(), d)
    }

    /// Сдвиг цели на (dx, dy) точек экрана высотой `h`: точка цели идёт за курсором.
    pub fn pan(&mut self, dx: f32, dy: f32, h: f32) {
        let k = 2.0 * self.dist * (self.fov_y * 0.5).tan() / h.max(1.0);
        self.pan_scaled(dx, dy, k);
    }

    /// Сдвиг в плоскости экрана: `k` единиц сцены на точку экрана.
    pub fn pan_scaled(&mut self, dx: f32, dy: f32, k: f32) {
        let (_, s, u) = self.basis();
        for i in 0..3 {
            self.target[i] += (-s[i] * dx + u[i] * dy) * k;
        }
    }

    /// Показать габариты целиком.
    pub fn frame(&mut self, mn: [f32; 3], mx: [f32; 3], aspect: f32) {
        self.target = [(mn[0] + mx[0]) * 0.5, (mn[1] + mx[1]) * 0.5, (mn[2] + mx[2]) * 0.5];
        let r = (0..3).map(|i| (mx[i] - mn[i]) * 0.5).map(|x| x * x).sum::<f32>().sqrt().max(0.01);
        let hv = self.fov_y * 0.5;
        let hh = (hv.tan() * aspect.max(0.05)).atan();
        self.dist = r / hv.min(hh).sin() * 1.05;
    }
}

/// Какие части рисовать: непрозрачные (по материалу) и полупрозрачные отдельно.
/// `state_vis` — видимость от состояний переключателей (см. `play::Player::vis`):
/// выключенные состояния скрыты, включённые во время игры показываются, даже если
/// в файле они скрыты (обломки). «Скрытые в файле» (`show_hidden`) показывают всё.
pub fn visible_parts(model: &Model, node_vis: &[bool], state_vis: Option<&[i8]>, lod: i32, switch: i32, show_hidden: bool) -> (Vec<usize>, Vec<usize>) {
    let n = model.nodes.len();
    let mut eff = vec![true; n];
    let mut reveal = vec![false; n];
    for i in 0..n {
        let own = node_vis.get(i).copied().unwrap_or(true);
        let sv = state_vis.and_then(|s| s.get(i)).copied().unwrap_or(0);
        let (pe, pr) = model.nodes[i].parent.filter(|&p| p < i).map(|p| (eff[p], reveal[p])).unwrap_or((true, false));
        eff[i] = own && pe && (sv >= 0 || show_hidden);
        reveal[i] = pr || sv > 0;
    }
    let mut opaque = Vec::new();
    let mut blended = Vec::new();
    for (i, p) in model.parts.iter().enumerate() {
        let service = model.materials[p.material].service;
        let hidden = (p.hidden_in_file && !reveal[p.node]) || service;
        if !eff[p.node] || (hidden && !show_hidden) || !model.part_active(p, lod, switch) {
            continue;
        }
        if model.materials[p.material].alpha_blend {
            blended.push(i);
        } else {
            opaque.push(i);
        }
    }
    opaque.sort_by_key(|&i| (model.parts[i].material, model.parts[i].mesh));
    (opaque, blended)
}

/// Полупрозрачные — от дальних к ближним.
pub fn sort_back_to_front(model: &Model, parts: &mut [usize], eye: [f32; 3]) {
    let key = |pi: usize| {
        let p = &model.parts[pi];
        let md = &model.meshes[p.mesh];
        let c = [(md.aabb_min[0] + md.aabb_max[0]) * 0.5, (md.aabb_min[1] + md.aabb_max[1]) * 0.5, (md.aabb_min[2] + md.aabb_max[2]) * 0.5];
        let w = model::transform_point(&model.part_world(p), c);
        -((w[0] - eye[0]).powi(2) + (w[1] - eye[1]).powi(2) + (w[2] - eye[2]).powi(2))
    };
    parts.sort_by(|&a, &b| key(a).total_cmp(&key(b)));
}

/// «Красивый» шаг сетки: 1, 2 или 5 × 10^k.
pub fn nice_step(x: f32) -> f32 {
    let p = 10f32.powf(x.max(1e-6).log10().floor());
    let m = x / p;
    p * if m < 1.5 {
        1.0
    } else if m < 3.5 {
        2.0
    } else if m < 7.5 {
        5.0
    } else {
        10.0
    }
}

/// Сетка пола под моделью.
pub fn grid_lines(batch: &mut LineBatch, mn: [f32; 3], mx: [f32; 3]) {
    let size = (mx[0] - mn[0]).max(mx[1] - mn[1]).max(0.1);
    let step = nice_step(size / 12.0);
    let c = [(mn[0] + mx[0]) * 0.5, (mn[1] + mx[1]) * 0.5];
    let half = (size * 0.75 / step).ceil() * step;
    let (x0, x1) = (((c[0] - half) / step).floor() * step, ((c[0] + half) / step).ceil() * step);
    let (y0, y1) = (((c[1] - half) / step).floor() * step, ((c[1] + half) / step).ceil() * step);
    let z = mn[2];
    let col = [0.16, 0.17, 0.19, 0.8];
    let mut x = x0;
    while x <= x1 + step * 0.5 {
        let axis = x.abs() < step * 0.25;
        batch.line([x, y0, z], [x, y1, z], if axis { [0.1, 0.45, 0.12, 0.9] } else { col });
        x += step;
    }
    let mut y = y0;
    while y <= y1 + step * 0.5 {
        let axis = y.abs() < step * 0.25;
        batch.line([x0, y, z], [x1, y, z], if axis { [0.55, 0.1, 0.1, 0.9] } else { col });
        y += step;
    }
}

/// Нормали видимых частей отрезками (не больше `limit`).
pub fn normal_lines(batch: &mut LineBatch, model: &Model, parts: &[usize], len: f32, limit: usize) -> bool {
    let mut count = 0;
    for &pi in parts {
        let p = &model.parts[pi];
        let md = &model.meshes[p.mesh];
        let w = model.part_world(p);
        let nm = model::normal_matrix(&w);
        let computed = (md.normals.len() != md.positions.len()).then(|| compute_normals(&md.positions, &md.indices));
        let normals = computed.as_deref().unwrap_or(&md.normals);
        for (v, n) in md.positions.iter().zip(normals) {
            if count >= limit {
                return false;
            }
            let a = model::transform_point(&w, *v);
            let d = norm(model::transform_dir(&nm, *n));
            batch.line(a, [a[0] + d[0] * len, a[1] + d[1] * len, a[2] + d[2] * len], [0.9, 0.75, 0.1, 1.0]);
            count += 1;
        }
    }
    true
}

/// Папки для поиска файлов сцены без окна: сначала packs (они перекрывают Data), потом рядом с файлом.
pub fn disk_resolver_for(path: &Path) -> scene3d::ChainResolver {
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let mut chain: Vec<Box<dyn scene3d::Resolver>> = Vec::new();
    let (data, packs) = blitz_formats::vfs::default_roots();
    if let (Some(data), Some(packs)) = (data, packs) {
        let low = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\");
        let (d, f) = (low(&data), low(&dir));
        if let Some(rest) = f.strip_prefix(&d) {
            let rel = rest.trim_start_matches('\\');
            chain.push(Box::new(scene3d::DiskResolver { dir: packs.join(rel) }));
        }
    }
    chain.push(Box::new(scene3d::DiskResolver { dir }));
    scene3d::ChainResolver(chain)
}

fn arg_f32(args: &[String], name: &str) -> Option<f32> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1)?.parse().ok()
}

/// `render файл.sc2 out.png [--size 1600x1000] [--yaw 135] [--pitch 25] [--zoom 1] [--lod 0]
/// [--config N] [--wire] [--notex] [--nolight] [--all] [--grid] [--top]`
pub fn render_scene_cli(path: &Path, data: &[u8], args: &[String]) -> Result<RgbaImage, String> {
    let t0 = std::time::Instant::now();
    let (w, h) = args
        .iter()
        .position(|a| a == "--size")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.split_once('x'))
        .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
        .unwrap_or((1600u32, 1000u32));
    let resolver = disk_resolver_for(path);
    let name = path.to_string_lossy().to_string();
    let config = arg_f32(args, "--config").map(|x| x.max(0.0) as usize).unwrap_or(0);
    let scene = scene3d::load_scene(&name, data, &resolver, &|_| {}, config)?;
    if scene.config_names.len() > 1 {
        eprintln!("раскраски: {} (выбрана {} — «{}»)", scene.config_names.join(", "), scene.config, scene.config_names[scene.config]);
    }
    render_loaded_cli(&scene, &name, (w, h), args, t0)
}

/// Отрисовать уже загруженную сцену в картинку (ключи как у `render`).
pub fn render_loaded_cli(scene: &LoadedScene, name: &str, (w, h): (u32, u32), args: &[String], t0: std::time::Instant) -> Result<RgbaImage, String> {
    let has = |f: &str| args.iter().any(|a| a == f);
    let r = Renderer::headless()?;
    let mut gpu = GpuScene::upload(&r, scene)?;
    let model = &scene.model;
    let lod = arg_f32(args, "--lod").map(|x| x as i32).unwrap_or(0);
    let vis = if has("--all") { vec![true; model.nodes.len()] } else { scene3d::default_scene_visibility(scene) };
    let mut player = Player::new(model, &scene.scenario);
    let state_vis = |p: &Player| if has("--all") || scene.scenario.is_empty() { None } else { Some(p.vis.clone()) };
    let (mut opaque, mut blended) = visible_parts(model, &vis, state_vis(&player).as_deref(), lod, 0, has("--all"));
    let mut mask = vec![false; model.parts.len()];
    for &i in opaque.iter().chain(&blended) {
        mask[i] = true;
    }
    let (mn, mx) = model.bounds(|i, _| mask[i]).ok_or("нечего рисовать: нет видимой геометрии")?;
    let aspect = w as f32 / h as f32;
    let mut cam = Camera::default();
    if model.landscape.is_some() || has("--top") {
        cam.yaw = -90f32.to_radians();
        cam.pitch = 55f32.to_radians();
    }
    if let Some(y) = arg_f32(args, "--yaw") {
        cam.yaw = y.to_radians();
    }
    if let Some(p) = arg_f32(args, "--pitch") {
        cam.pitch = p.to_radians();
    }
    if has("--top") {
        cam.pitch = 89.5f32.to_radians();
    }
    // Карта: в кадре поле боя (ландшафт), а не горы-задник на полтора километра.
    match (&model.landscape, has("--all")) {
        (Some(l), false) => cam.frame(l.bbox_min, l.bbox_max, aspect),
        _ => cam.frame(mn, mx, aspect),
    }
    if let Some(z) = arg_f32(args, "--zoom") {
        cam.dist /= z.max(0.01);
    }
    // --frame имя: камера на узел (до сценария — чтобы целиться в него, и после — за самолётом).
    let frame_name = args.iter().position(|a| a == "--frame").and_then(|i| args.get(i + 1)).map(|s| s.to_lowercase());
    let frame_on = |cam: &mut Camera, player: &Player, say: bool| {
        let Some(low) = &frame_name else { return };
        // Сначала номер узла (#123), точное имя, потом часть имени; узлы без геометрии
        // (эффект, звук) пропускаются.
        let index = low.strip_prefix('#').and_then(|s| s.parse::<usize>().ok()).filter(|&i| i < model.nodes.len());
        let exact = index.into_iter().chain((0..model.nodes.len()).filter(|&i| index.is_none() && model.nodes[i].name.to_lowercase() == *low));
        let part = (0..model.nodes.len()).filter(|&i| model.nodes[i].name.to_lowercase().contains(low.as_str()));
        match exact.chain(part).find_map(|n| player.subtree_bounds(model, n).map(|b| (n, b))) {
            Some((n, (bmn, bmx))) => {
                cam.frame(bmn, bmx, aspect);
                cam.dist *= arg_f32(args, "--frame-zoom").map(|z| 1.0 / z.max(0.01)).unwrap_or(2.5);
                let c = cam.target;
                if say {
                    eprintln!("камера на «{}»: центр ({:.1}, {:.1}, {:.1})", model.nodes[n].name, c[0], c[1], c[2]);
                }
            }
            None => {
                if say {
                    eprintln!("узел «{low}» не найден или пуст");
                }
            }
        }
    };
    frame_on(&mut cam, &player, false);
    // --target x,y,z и --dist D: камера на точку мира (например, на табличку с червём).
    if let Some(t) = args.iter().position(|a| a == "--target").and_then(|i| args.get(i + 1)) {
        let v: Vec<f32> = t.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        if v.len() == 3 {
            cam.target = [v[0], v[1], v[2]];
            cam.dist = arg_f32(args, "--dist").unwrap_or(20.0).max(0.01);
        }
    }
    // Сценарий: --time T — сцена через T секунд после начала боя; --shoot x,y[@t] — выстрел
    // в точку экрана (−1…1) в момент t.
    let shots: Vec<(f32, f32, f32)> = args
        .windows(2)
        .filter(|w| w[0] == "--shoot")
        .filter_map(|w| {
            let (xy, t) = w[1].split_once('@').unwrap_or((w[1].as_str(), "0"));
            let (x, y) = xy.split_once(',')?;
            Some((x.parse().ok()?, y.parse().ok()?, t.parse().ok()?))
        })
        .collect();
    // --hit имя@t (или #номер@t): попадание прямо в узел, без прицеливания.
    let hits: Vec<(String, f32)> = args
        .windows(2)
        .filter(|w| w[0] == "--hit")
        .map(|w| {
            let (n, t) = w[1].rsplit_once('@').unwrap_or((w[1].as_str(), "0"));
            (n.to_lowercase(), t.parse().unwrap_or(0.0))
        })
        .collect();
    let play_time = arg_f32(args, "--time");
    if play_time.is_some() || !shots.is_empty() || !hits.is_empty() {
        let end = play_time.unwrap_or_else(|| shots.iter().map(|s| s.2).chain(hits.iter().map(|h| h.1)).fold(0.0, f32::max) + 3.0).max(0.0);
        let sc = &scene.scenario;
        player.start_battle(model, sc);
        let mut done = vec![false; shots.len()];
        let mut hit_done = vec![false; hits.len()];
        let step: f32 = 1.0 / 30.0;
        loop {
            for (k, (name, at)) in hits.iter().enumerate() {
                if hit_done[k] || *at > player.time + 1e-4 {
                    continue;
                }
                hit_done[k] = true;
                let idx = name.strip_prefix('#').and_then(|s| s.parse::<usize>().ok()).filter(|&i| i < model.nodes.len());
                let node = idx.or_else(|| (0..model.nodes.len()).find(|&i| model.nodes[i].name.to_lowercase() == *name)).or_else(|| (0..model.nodes.len()).find(|&i| model.nodes[i].name.to_lowercase().contains(name.as_str())));
                let Some(node) = node else {
                    eprintln!("попадание в «{name}»: узел не найден");
                    continue;
                };
                let w = player.world[node];
                let e = cam.eye();
                let res = player.shoot(model, sc, node, [w[12] - e[0], w[13] - e[1], w[14] - e[2]]);
                eprintln!("попадание в «{}» в {at:.1} с → {res:?}", model.nodes[node].name);
            }
            for (k, &(x, y, at)) in shots.iter().enumerate() {
                if done[k] || at > player.time + 1e-4 {
                    continue;
                }
                done[k] = true;
                let (o, d) = cam.ray(x, y, aspect);
                let all: Vec<usize> = opaque.iter().chain(&blended).copied().collect();
                match scene3d::pick_hit(model, &all, o, d, Some(&player)) {
                    Some((pi, t)) => {
                        let node = model.parts[pi].node;
                        let res = player.shoot(model, sc, node, d);
                        let p = [o[0] + d[0] * t, o[1] + d[1] * t, o[2] + d[2] * t];
                        eprintln!("выстрел {x},{y} в {at:.1} с: попал в «{}» ({:.1}, {:.1}, {:.1}) → {res:?}", model.nodes[node].name, p[0], p[1], p[2]);
                    }
                    None => eprintln!("выстрел {x},{y} в {at:.1} с: мимо"),
                }
            }
            if player.vis_dirty {
                player.vis_dirty = false;
                (opaque, blended) = visible_parts(model, &vis, state_vis(&player).as_deref(), lod, 0, has("--all"));
            }
            if player.time >= end - 1e-4 {
                break;
            }
            player.update(step.min(end - player.time), model, sc);
        }
        if player.vis_dirty {
            (opaque, blended) = visible_parts(model, &vis, state_vis(&player).as_deref(), lod, 0, has("--all"));
        }
        let changed = player.take_changed();
        gpu.set_node_worlds(&r, model, &player.world, &changed);
        let skins = player.take_skin_changed();
        let mut vis_mask = vec![false; model.parts.len()];
        for &pi in opaque.iter().chain(&blended) {
            vis_mask[pi] = true;
        }
        let t_skin = std::time::Instant::now();
        gpu.set_skins(&r, model, &player, &skins, Some(&vis_mask));
        if !skins.is_empty() {
            let ms = t_skin.elapsed().as_secs_f64() * 1000.0;
            let skinned: Vec<usize> = skins.iter().flat_map(|&n| model.nodes[n].parts.iter().copied()).filter(|&pi| !model.parts[pi].joints.is_empty()).collect();
            let shown: Vec<usize> = skinned.iter().copied().filter(|&pi| vis_mask[pi]).collect();
            let verts: usize = shown.iter().map(|&pi| model.meshes[model.parts[pi].mesh].positions.len()).sum();
            eprintln!("скелеты: объектов {}, сеток в кадре {} из {}, вершин {verts}, перенос по костям {ms:.1} мс", skins.len(), shown.len(), skinned.len());
        }
        eprintln!(
            "сценарий: {:.1} с, идёт анимаций {}, разрушено {}, упало {}, запусков эффектов {} и звуков {} (их не видно)",
            player.time,
            player.running_animations(),
            player.destroyed,
            player.toppled,
            player.effects_started,
            player.sounds_started
        );
        for l in player.log.iter().rev().take(25).collect::<Vec<_>>().into_iter().rev() {
            match model.nodes.get(l.node) {
                Some(n) => eprintln!("  {:6.1} с  {} — {}", l.time, n.name, l.text),
                None => eprintln!("  {:6.1} с  {}", l.time, l.text),
            }
        }
    }
    // --after-yaw/--after-pitch: снять итог с другой стороны (выстрел — с прежней).
    if let Some(y) = arg_f32(args, "--after-yaw") {
        cam.yaw = y.to_radians();
    }
    if let Some(p) = arg_f32(args, "--after-pitch") {
        cam.pitch = p.to_radians();
    }
    frame_on(&mut cam, &player, true);
    let mut lines = LineBatch::default();
    if has("--grid") {
        grid_lines(&mut lines, mn, mx);
    }
    if has("--bbox") {
        for &pi in opaque.iter().chain(&blended) {
            let (bmn, bmx) = player.part_bounds(model, pi);
            lines.box_lines(&player.world[model.parts[pi].node], bmn, bmx, [0.2, 0.9, 0.3, 1.0]);
        }
    }
    // --mark имя: рамки вокруг узлов с этим именем (видно даже мелкие самолёты на всей карте).
    if let Some(name) = args.iter().position(|a| a == "--mark").and_then(|i| args.get(i + 1)) {
        let low = name.to_lowercase();
        let mut n_marked = 0;
        for (i, n) in model.nodes.iter().enumerate() {
            if n.name.to_lowercase().contains(&low) {
                if let Some((bmn, bmx)) = player.subtree_bounds(model, i) {
                    let pad = ((bmx[0] - bmn[0]).max(bmx[1] - bmn[1]) * 0.5).max(6.0);
                    let c = [(bmn[0] + bmx[0]) * 0.5, (bmn[1] + bmx[1]) * 0.5, (bmn[2] + bmx[2]) * 0.5];
                    lines.box_lines(&sc2::IDENTITY, [c[0] - pad, c[1] - pad, c[2] - pad], [c[0] + pad, c[1] + pad, c[2] + pad], [1.0, 0.2, 0.6, 1.0]);
                    eprintln!("  «{}»: ({:.0}, {:.0}, {:.0})", n.name, c[0], c[1], c[2]);
                    n_marked += 1;
                }
            }
        }
        eprintln!("отмечено узлов «{name}»: {n_marked}");
    }
    if has("--normals") {
        let size = (0..3).map(|i| mx[i] - mn[i]).fold(0f32, f32::max);
        normal_lines(&mut lines, model, &opaque, size * 0.01, 400_000);
    }
    // --pick x,y (−1…1): выбор узла лучом, как щелчком в окне; выбранный подсвечивается.
    if let Some((px, py)) = args
        .iter()
        .position(|a| a == "--pick")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.split_once(','))
        .and_then(|(a, b)| Some((a.parse::<f32>().ok()?, b.parse::<f32>().ok()?)))
    {
        let (o, d) = cam.ray(px, py, aspect);
        let all: Vec<usize> = opaque.iter().chain(&blended).copied().collect();
        match scene3d::pick_hit(model, &all, o, d, Some(&player)) {
            Some((pi, _)) => {
                let node = model.parts[pi].node;
                let what = match player.breakable_at(model, &scene.scenario, node) {
                    Some(b) => format!(", ломается: «{}»", model.nodes[b].name),
                    None => String::new(),
                };
                eprintln!("выбран узел «{}» (часть {pi}){what}", model.nodes[node].name);
                for &p in &model.nodes[node].parts {
                    gpu.set_highlight(&r, p, true);
                    if model.part_active(&model.parts[p], lod, 0) {
                        let (bmn, bmx) = player.part_bounds(model, p);
                        lines.box_lines(&player.world[node], bmn, bmx, [1.0, 0.75, 0.1, 1.0]);
                    }
                }
            }
            None => eprintln!("луч никуда не попал"),
        }
    }
    gpu.set_lines(&r, &lines);
    sort_back_to_front(model, &mut blended, cam.eye());
    let target = Target::new(&r.device, w, h);
    let draws = gpu.render(
        &r,
        model,
        &target,
        &FrameParams {
            view_proj: cam.view_proj(aspect),
            cam_pos: cam.eye(),
            cam_right: cam.basis().1,
            cam_up: cam.basis().2,
            light_dir: cam.light_dir(),
            textures: !has("--notex"),
            lighting: !has("--nolight"),
            fill: !has("--wireonly"),
            wire: has("--wire") || has("--wireonly"),
            opaque: &opaque,
            blended: &blended,
            clear: [0.021, 0.024, 0.03],
        },
    );
    let img = target.read(&r)?;
    eprintln!(
        "{}: частей {} из {}, треугольников {}, вызовов {}, текстур {} ({:.1} МБ), видеокарта {}, {:.2} с",
        scene3d::bare_name(name),
        opaque.len() + blended.len(),
        model.parts.len(),
        gpu.triangles(model, &opaque) + gpu.triangles(model, &blended),
        draws,
        gpu.texture_count,
        gpu.texture_bytes as f64 / 1048576.0,
        r.adapter_name,
        t0.elapsed().as_secs_f32()
    );
    for wmsg in scene.warnings.iter().take(10) {
        eprintln!("  ⚠ {wmsg}");
    }
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() <= 1e-3 * (1.0 + a[i].abs().max(b[i].abs())))
    }

    #[test]
    fn look_turns_in_place() {
        let mut c = Camera { target: [10.0, -5.0, 2.0], dist: 50.0, ..Camera::default() };
        let eye = c.eye();
        c.look(0.7, -0.3);
        assert!(close(c.eye(), eye), "глаз сдвинулся: {eye:?} → {:?}", c.eye());
        // Взгляд — на новую цель, расстояние до неё прежнее.
        let t = c.target;
        let d = ((t[0] - eye[0]).powi(2) + (t[1] - eye[1]).powi(2) + (t[2] - eye[2]).powi(2)).sqrt();
        assert!((d - 50.0).abs() < 1e-2);
        // Вверх-вниз не дальше вертикали.
        c.look(0.0, 10.0);
        assert!(c.pitch <= 1.55);
        assert!(close(c.eye(), eye));
    }

    #[test]
    fn fly_dir_follows_the_view() {
        // Глаз на +X от цели — смотрим в сторону −X.
        let c = Camera { yaw: 0.0, pitch: 0.0, ..Camera::default() };
        assert!(close(c.fly_dir(1.0, 0.0, 0.0), [-1.0, 0.0, 0.0]));
        // Правая рука при взгляде на −X (Z вверх) — +Y.
        assert!(close(c.fly_dir(0.0, 1.0, 0.0), [0.0, 1.0, 0.0]));
        assert!(close(c.fly_dir(0.0, 0.0, -1.0), [0.0, 0.0, -1.0]));
        let diag = c.fly_dir(1.0, 1.0, 1.0);
        assert!((dot(diag, diag) - 1.0).abs() < 1e-4);
        assert_eq!(c.fly_dir(0.0, 0.0, 0.0), [0.0; 3]);
        // Сверху вниз «вперёд» уходит вниз, а «вправо» остаётся горизонтальным.
        let top = Camera { pitch: 1.5, ..Camera::default() };
        assert!(top.fly_dir(1.0, 0.0, 0.0)[2] < -0.99);
        assert!(top.fly_dir(0.0, 1.0, 0.0)[2].abs() < 1e-4);
    }

    #[test]
    fn translate_moves_eye_and_target_together() {
        let mut c = Camera::default();
        let (e0, t0) = (c.eye(), c.target);
        c.translate([1.0, 2.0, 3.0]);
        assert!(close(c.eye(), [e0[0] + 1.0, e0[1] + 2.0, e0[2] + 3.0]));
        assert!(close(c.target, [t0[0] + 1.0, t0[1] + 2.0, t0[2] + 3.0]));
    }

    #[test]
    fn fly_speed_levels() {
        assert!((fly_speed(10.0, 5) - 4.0).abs() < 1e-4);
        for l in 1..9 {
            assert!(fly_speed(10.0, l + 1) > fly_speed(10.0, l) * 2.4);
        }
        assert_eq!(fly_speed(10.0, 0), fly_speed(10.0, 1));
        assert_eq!(fly_speed(10.0, 42), fly_speed(10.0, 9));
    }

    #[test]
    fn near_plane_override() {
        let mut c = Camera { dist: 5000.0, ..Camera::default() };
        assert_eq!(c.near(), 2.0);
        c.near_override = Some(0.05);
        assert_eq!(c.near(), 0.05);
    }
}
