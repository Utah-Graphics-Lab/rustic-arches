//! 3D view of the scene's triangles, drawn with wgpu into an offscreen texture that egui shows as an
//! image. It renders only when the camera, the triangle colors, the lines or the size change.
//!
//! The camera starts at Arches' own and orbits around a point ahead of it: drag to orbit, right-drag
//! (or shift-drag) to pan, scroll to zoom.

use eframe::egui::{self, Color32, Rect, Sense, Ui};
use eframe::egui_wgpu::{self, wgpu};
use wgpu::util::DeviceExt as _;

use crate::bvh::{ArchesCamera, Mesh};

type Vec3 = [f32; 3];

fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn scale(a: Vec3, s: f32) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn length(a: Vec3) -> f32 {
    dot(a, a).sqrt()
}
fn normalize(a: Vec3) -> Vec3 {
    let l = length(a);
    if l > 0.0 { scale(a, 1.0 / l) } else { a }
}

const WORLD_UP: Vec3 = [0.0, 1.0, 0.0];
const MSAA: u32 = 4;
/// egui samples native textures as gamma-encoded values, so the viewport writes sRGB values as is.
const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Width of rays and the frustum, in points.
const LINE_WIDTH: f32 = 2.5;

/// A camera orbiting `pivot` at `distance`, looking along the direction given by `yaw` and `pitch`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Orbit {
    pivot: Vec3,
    yaw: f32,
    pitch: f32,
    distance: f32,
    /// Horizontal basis that yaw 0 looks along, and the one to its right.
    forward0: Vec3,
    right0: Vec3,
    /// Vertical field of view in radians.
    fov_y: f32,
}

impl Orbit {
    /// Arches' camera, orbiting a point `distance` ahead of it.
    fn arches(camera: &ArchesCamera, distance: f32) -> Self {
        let look = normalize(scale(camera.z, -1.0));
        let flat = sub(look, scale(WORLD_UP, dot(look, WORLD_UP)));
        let forward0 = if length(flat) > 1e-4 { normalize(flat) } else { normalize(cross(WORLD_UP, normalize(camera.x))) };
        let right0 = normalize(cross(forward0, WORLD_UP));
        let pitch = dot(look, WORLD_UP).clamp(-1.0, 1.0).asin();
        // ray directions reach |y| / 2 up at the top of the image, for |z| = 1 ahead
        let fov_y = 2.0 * (length(camera.y) * 0.5 / length(camera.z).max(1e-6)).atan();
        let mut orbit = Self { pivot: [0.0; 3], yaw: 0.0, pitch, distance, forward0, right0, fov_y };
        orbit.pivot = add(camera.position, scale(orbit.forward(), distance));
        orbit
    }

    fn frame(&mut self, min: Vec3, max: Vec3, aspect: f32) {
        let radius = (length(sub(max, min)) * 0.5).max(1e-6);
        self.pivot = scale(add(min, max), 0.5);
        // the box's bounding sphere fits the narrower of the two fields of view, with a margin
        let half_y = self.fov_y * 0.5;
        let half_x = (half_y.tan() * aspect).atan();
        self.distance = radius / half_x.min(half_y).sin().max(1e-3) * 1.15;
    }

    fn forward(&self) -> Vec3 {
        let horizontal = add(scale(self.forward0, self.yaw.cos()), scale(self.right0, self.yaw.sin()));
        add(scale(horizontal, self.pitch.cos()), scale(WORLD_UP, self.pitch.sin()))
    }

    fn eye(&self) -> Vec3 {
        sub(self.pivot, scale(self.forward(), self.distance))
    }

    /// Right and up in view.
    fn basis(&self) -> (Vec3, Vec3) {
        let f = self.forward();
        let r = normalize(cross(f, WORLD_UP));
        (r, cross(r, f))
    }

    /// Column-major view-projection with reversed, infinite depth: 1 at `near`, 0 at infinity.
    fn view_proj(&self, aspect: f32, near: f32) -> [f32; 16] {
        let (f, eye) = (self.forward(), self.eye());
        let (r, u) = self.basis();
        let fy = 1.0 / (self.fov_y * 0.5).tan();
        let fx = fy / aspect;
        let rows = [
            [fx * r[0], fx * r[1], fx * r[2], -fx * dot(r, eye)],
            [fy * u[0], fy * u[1], fy * u[2], -fy * dot(u, eye)],
            [0.0, 0.0, 0.0, near],
            [f[0], f[1], f[2], -dot(f, eye)],
        ];
        std::array::from_fn(|i| rows[i % 4][i / 4])
    }
}

/// A colored line segment a few pixels wide, faint where hidden behind the mesh.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    pub from: Vec3,
    pub to: Vec3,
    pub color: Color32,
}

/// What the viewport draws this frame, besides the mesh.
pub struct Scene<'a> {
    pub mesh: &'a Mesh,
    /// Identifies the mesh, so a new run's is uploaded.
    pub mesh_id: usize,
    /// Changes whenever the triangle colors do.
    pub colors_key: u64,
    pub lines: Vec<Line>,
}

#[derive(Default)]
pub struct Viewport {
    pub orbit: Option<Orbit>,
    home: Option<Orbit>,
    gpu: Option<Gpu>,
    /// What the texture shows, to skip rendering when nothing changed.
    drawn: Option<Drawn>,
}

#[derive(PartialEq)]
struct Drawn {
    mesh_id: usize,
    colors_key: u64,
    lines: Vec<Line>,
    orbit: Orbit,
    size: [u32; 2],
    clear: Color32,
}

impl Viewport {
    /// Forgets the camera and GPU data, for a new run.
    pub fn reset(&mut self) {
        self.orbit = None;
        self.home = None;
        self.drawn = None;
        if let Some(gpu) = &mut self.gpu {
            gpu.mesh = None;
        }
    }

    pub fn at_home(&self) -> bool {
        self.orbit.is_some() && self.orbit == self.home
    }

    /// Orbits the center of the box `min..max` from just far enough to fit it, keeping the direction.
    /// Returns false before the view has a camera, that is before it was first shown.
    pub fn frame(&mut self, min: Vec3, max: Vec3) -> bool {
        // the shape the view was last drawn at, for the horizontal field of view
        let aspect = self.drawn.as_ref().map_or(1.0, |d| d.size[0] as f32 / d.size[1].max(1) as f32);
        match &mut self.orbit {
            Some(orbit) => {
                orbit.frame(min, max, aspect);
                true
            }
            None => false,
        }
    }

    /// `colors` gives one sRGBA color per triangle; it's called only when `scene.colors_key` changes.
    /// Returns the area the view took.
    pub fn show(&mut self, ui: &mut Ui, render_state: Option<&egui_wgpu::RenderState>, size: egui::Vec2, scene: Scene, colors: impl FnOnce() -> Vec<u32>) -> Rect {
        let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let Some(render_state) = render_state else {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "The 3D view needs the wgpu renderer", egui::FontId::proportional(13.0), ui.visuals().weak_text_color());
            return rect;
        };
        let mesh = scene.mesh;
        let diagonal = length(sub(mesh.bounds[1], mesh.bounds[0])).max(1e-3);
        if self.orbit.is_none() || self.drawn.as_ref().is_some_and(|d| d.mesh_id != scene.mesh_id) {
            // orbit around what the center of the image shows, or a quarter of the scene ahead
            let camera = &mesh.camera;
            let center = mesh.intersect(camera.position, scale(camera.z, -1.0), 0..mesh.triangles());
            let distance = center.map_or(diagonal * 0.25, |t| t * length(camera.z)).clamp(diagonal * 1e-3, diagonal);
            let home = Orbit::arches(camera, distance);
            self.orbit = Some(home);
            self.home = Some(home);
        }
        let orbit = self.orbit.as_mut().unwrap();

        // controls
        let pan = response.dragged_by(egui::PointerButton::Secondary) || (response.dragged_by(egui::PointerButton::Primary) && ui.input(|i| i.modifiers.shift));
        let delta = response.drag_delta();
        if pan {
            let (r, u) = orbit.basis();
            let per_point = 2.0 * orbit.distance * (orbit.fov_y * 0.5).tan() / rect.height().max(1.0);
            orbit.pivot = add(orbit.pivot, add(scale(r, -delta.x * per_point), scale(u, delta.y * per_point)));
        } else if response.dragged_by(egui::PointerButton::Primary) {
            orbit.yaw -= delta.x * 0.006;
            orbit.pitch = (orbit.pitch - delta.y * 0.006).clamp(-1.55, 1.55);
        }
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                orbit.distance = (orbit.distance * (-scroll * 0.002).exp()).clamp(diagonal * 1e-4, diagonal * 4.0);
            }
        }
        if response.double_clicked()
            && let Some(home) = self.home
        {
            *orbit = home;
        }
        let orbit = *orbit;

        let ppp = ui.ctx().pixels_per_point();
        let size_px = [(rect.width() * ppp).round().max(1.0) as u32, (rect.height() * ppp).round().max(1.0) as u32];
        let clear = ui.visuals().extreme_bg_color;
        let gpu = self.gpu.get_or_insert_with(|| Gpu::new(&render_state.device));
        if gpu.mesh.as_ref().is_none_or(|m| m.id != scene.mesh_id) {
            gpu.upload_mesh(&render_state.device, mesh, scene.mesh_id);
        }
        let drawn = Drawn { mesh_id: scene.mesh_id, colors_key: scene.colors_key, lines: scene.lines, orbit, size: size_px, clear };
        if self.drawn.as_ref() != Some(&drawn) {
            if self.drawn.as_ref().is_none_or(|d| d.colors_key != drawn.colors_key || d.mesh_id != drawn.mesh_id) {
                gpu.upload_colors(&render_state.queue, &colors());
            }
            gpu.resize(render_state, size_px);
            let near = (orbit.distance * 1e-3).max(diagonal * 1e-6);
            gpu.render(render_state, orbit.view_proj(size_px[0] as f32 / size_px[1] as f32, near), orbit.eye(), orbit.distance, &drawn.lines, LINE_WIDTH * ppp, clear);
            self.drawn = Some(drawn);
        }
        if let Some(texture) = gpu.target.as_ref().map(|t| t.id) {
            ui.painter().image(texture, rect, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
        }
        response.on_hover_text_at_pointer("Drag to orbit · right-drag or shift-drag to pan · scroll to zoom · double-click to return to Arches' camera");
        rect
    }

    /// Where Arches' camera is and what it sees, at a size that suits the scene.
    pub fn frustum(mesh: &Mesh, color: Color32) -> Vec<Line> {
        let c = &mesh.camera;
        let diagonal = length(sub(mesh.bounds[1], mesh.bounds[0]));
        let depth = diagonal * 0.07 / length(c.z).max(1e-6);
        let corner = |u: f32, v: f32| add(c.position, scale(add(add(scale(c.x, u), scale(c.y, v)), scale(c.z, -1.0)), depth));
        let corners = [corner(-0.5, -0.5), corner(0.5, -0.5), corner(0.5, 0.5), corner(-0.5, 0.5)];
        let mut lines: Vec<Line> = corners.iter().map(|&to| Line { from: c.position, to, color }).collect();
        lines.extend((0..4).map(|i| Line { from: corners[i], to: corners[(i + 1) % 4], color }));
        // a tick on the top edge, to tell which way is up
        let top = scale(add(corners[2], corners[3]), 0.5);
        lines.push(Line { from: top, to: add(top, scale(c.y, depth * 0.15)), color });
        lines
    }
}

// ---------------------------------------------------------------------------------------------------

const SHADER: &str = r#"
struct Uniforms {
    view_proj: mat4x4<f32>,
    // w: the distance the camera orbits at; wires farther than about that fade into the background
    eye: vec4<f32>,
    // target width and height in pixels, line width in pixels
    screen: vec4<f32>,
    background: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var<storage, read> colors: array<u32>;

struct TriOut {
    @builtin(position) position: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) @interpolate(flat) color: vec4<f32>,
    @location(2) bary: vec3<f32>,
};

@vertex
fn vs_tri(@builtin(vertex_index) index: u32, @location(0) position: vec3<f32>) -> TriOut {
    var out: TriOut;
    out.position = u.view_proj * vec4<f32>(position, 1.0);
    out.world = position;
    out.color = unpack4x8unorm(colors[index / 3u]);
    let corner = index % 3u;
    out.bary = vec3<f32>(f32(corner == 0u), f32(corner == 1u), f32(corner == 2u));
    return out;
}

// A triangle's color alpha says how it's drawn: 1 filled and shaded, 0 as a wireframe in its color.
// Wire coverage goes to alpha, which the pipeline turns into MSAA coverage, so edges are smooth without
// sorting.
@fragment
fn fs_tri(in: TriOut) -> @location(0) vec4<f32> {
    // derivatives first, while every fragment of the quad still runs
    let normal = normalize(cross(dpdx(in.world), dpdy(in.world)));
    let width = fwidth(in.bary);
    if in.color.a < 0.5 {
        let inside = smoothstep(vec3<f32>(0.0), width * 1.2, in.bary);
        let coverage = 1.0 - min(min(inside.x, inside.y), inside.z);
        if coverage < 0.02 {
            discard;
        }
        let fade = clamp(1.25 * u.eye.w / max(distance(u.eye.xyz, in.world), 1e-6), 0.0, 1.0);
        return vec4<f32>(mix(u.background.rgb, in.color.rgb, fade), coverage);
    }
    // flat shading lit from the eye, both faces
    let to_eye = normalize(u.eye.xyz - in.world);
    let light = 0.45 + 0.55 * abs(dot(normal, to_eye));
    return vec4<f32>(in.color.rgb * light, 1.0);
}

struct LineOut {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
};

// Lines are quads a few pixels wide: each vertex knows its end of the segment, the other end, and which
// side of the line it sits on.
@vertex
fn vs_line(@location(0) position: vec3<f32>, @location(1) other: vec3<f32>, @location(2) color: vec4<f32>, @location(3) side: f32) -> LineOut {
    var a = u.view_proj * vec4<f32>(position, 1.0);
    let b = u.view_proj * vec4<f32>(other, 1.0);
    // pull an end behind the eye (or at it, as a ray from Arches' camera is) to just in front
    let near_w = 1e-4 * max(abs(b.w), 1e-3);
    if a.w < near_w {
        if b.w <= near_w {
            var out: LineOut;
            out.position = vec4<f32>(2.0, 2.0, 2.0, 1.0);
            out.color = vec4<f32>(0.0);
            return out;
        }
        a = mix(a, b, (near_w - a.w) / (b.w - a.w));
    }
    let half_screen = u.screen.xy * 0.5;
    let pa = a.xy / a.w * half_screen;
    let pb = b.xy / b.w * half_screen;
    var dir = pb - pa;
    if length(dir) < 1e-6 {
        dir = vec2<f32>(1.0, 0.0);
    }
    dir = normalize(dir);
    let offset = vec2<f32>(-dir.y, dir.x) * side * u.screen.z * 0.5 / half_screen;
    var out: LineOut;
    out.position = vec4<f32>(a.xy + offset * a.w, a.z, a.w);
    out.color = color;
    return out;
}

@fragment
fn fs_line(in: LineOut) -> @location(0) vec4<f32> {
    return in.color;
}

@fragment
fn fs_line_hidden(in: LineOut) -> @location(0) vec4<f32> {
    return vec4<f32>(in.color.rgb, in.color.a * 0.45);
}
"#;

struct Gpu {
    tri_pipeline: wgpu::RenderPipeline,
    line_pipeline: wgpu::RenderPipeline,
    hidden_line_pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    mesh: Option<GpuMesh>,
    target: Option<Target>,
}

struct GpuMesh {
    id: usize,
    vertices: wgpu::Buffer,
    vertex_count: u32,
    colors: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

struct Target {
    size: [u32; 2],
    msaa: wgpu::TextureView,
    depth: wgpu::TextureView,
    resolve: wgpu::TextureView,
    id: egui::TextureId,
}

fn bytes<T: ToLeBytes, const N: usize>(items: &[[T; N]]) -> Vec<u8> {
    items.iter().flatten().flat_map(|v| v.to_le()).collect()
}

trait ToLeBytes {
    fn to_le(&self) -> [u8; 4];
}
impl ToLeBytes for f32 {
    fn to_le(&self) -> [u8; 4] {
        self.to_le_bytes()
    }
}
impl ToLeBytes for u32 {
    fn to_le(&self) -> [u8; 4] {
        self.to_le_bytes()
    }
}

impl Gpu {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("viewport"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("viewport"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("viewport"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });

        let tri_attributes = [wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 }];
        let line_attributes = [
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 24, shader_location: 2 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32, offset: 40, shader_location: 3 },
        ];
        // triangles have no blending: wireframe coverage goes through alpha-to-coverage instead
        let pipeline = |label: &str, vs: &str, fs: &str, attributes: &[wgpu::VertexAttribute], stride: u64, depth_write: bool, compare: wgpu::CompareFunction, blend: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout { array_stride: stride, step_mode: wgpu::VertexStepMode::Vertex, attributes })],
                },
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(depth_write),
                    depth_compare: Some(compare),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: MSAA, alpha_to_coverage_enabled: blend.is_none(), ..Default::default() },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: COLOR_FORMAT, blend, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let alpha = Some(wgpu::BlendState::ALPHA_BLENDING);
        Self {
            // reversed depth: nearer is greater
            tri_pipeline: pipeline("viewport triangles", "vs_tri", "fs_tri", &tri_attributes, 12, true, wgpu::CompareFunction::Greater, None),
            hidden_line_pipeline: pipeline("viewport hidden lines", "vs_line", "fs_line_hidden", &line_attributes, 44, false, wgpu::CompareFunction::Always, alpha),
            line_pipeline: pipeline("viewport lines", "vs_line", "fs_line", &line_attributes, 44, false, wgpu::CompareFunction::GreaterEqual, alpha),
            uniforms: device.create_buffer(&wgpu::BufferDescriptor { label: Some("viewport uniforms"), size: 112, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false }),
            layout,
            mesh: None,
            target: None,
        }
    }

    fn upload_mesh(&mut self, device: &wgpu::Device, mesh: &Mesh, id: usize) {
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("viewport vertices"), contents: &bytes(&mesh.vertices), usage: wgpu::BufferUsages::VERTEX });
        let colors = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("viewport colors"),
            size: (mesh.triangles().max(1) * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("viewport"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: colors.as_entire_binding() },
            ],
        });
        self.mesh = Some(GpuMesh { id, vertices, vertex_count: mesh.vertices.len() as u32, colors, bind_group });
    }

    fn upload_colors(&self, queue: &wgpu::Queue, colors: &[u32]) {
        if let Some(mesh) = &self.mesh
            && colors.len() * 4 <= mesh.colors.size() as usize
        {
            let data: Vec<u8> = colors.iter().flat_map(|c| c.to_le_bytes()).collect();
            queue.write_buffer(&mesh.colors, 0, &data);
        }
    }

    fn resize(&mut self, render_state: &egui_wgpu::RenderState, size: [u32; 2]) {
        if self.target.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let device = &render_state.device;
        let texture = |label: &str, format: wgpu::TextureFormat, samples: u32, usage: wgpu::TextureUsages| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let attachment = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let msaa = texture("viewport msaa", COLOR_FORMAT, MSAA, attachment);
        let depth = texture("viewport depth", DEPTH_FORMAT, MSAA, attachment);
        let resolve = texture("viewport image", COLOR_FORMAT, 1, attachment | wgpu::TextureUsages::TEXTURE_BINDING);
        let mut renderer = render_state.renderer.write();
        let id = match &self.target {
            Some(old) => {
                renderer.update_egui_texture_from_wgpu_texture(device, &resolve, wgpu::FilterMode::Linear, old.id);
                old.id
            }
            None => renderer.register_native_texture(device, &resolve, wgpu::FilterMode::Linear),
        };
        self.target = Some(Target { size, msaa, depth, resolve, id });
    }

    /// Wires fade into `clear` beyond about `focus` from the eye.
    #[allow(clippy::too_many_arguments)]
    fn render(&self, render_state: &egui_wgpu::RenderState, view_proj: [f32; 16], eye: Vec3, focus: f32, lines: &[Line], line_width: f32, clear: Color32) {
        let (Some(target), Some(mesh)) = (&self.target, &self.mesh) else {
            return;
        };
        let device = &render_state.device;
        let mut uniforms: Vec<u8> = view_proj.iter().flat_map(|v| v.to_le_bytes()).collect();
        uniforms.extend([eye[0], eye[1], eye[2], focus].iter().flat_map(|v| v.to_le_bytes()));
        uniforms.extend([target.size[0] as f32, target.size[1] as f32, line_width, 0.0].iter().flat_map(|v| v.to_le_bytes()));
        let background = clear.to_srgba_unmultiplied().map(|v| v as f32 / 255.0);
        uniforms.extend(background.iter().flat_map(|v| v.to_le_bytes()));
        render_state.queue.write_buffer(&self.uniforms, 0, &uniforms);

        let line_data: Vec<[f32; 11]> = lines
            .iter()
            .flat_map(|l| {
                // sRGB values in 0..=1, as the target holds them
                let c = l.color.to_srgba_unmultiplied().map(|v| v as f32 / 255.0);
                let vertex = |p: Vec3, q: Vec3, side: f32| [p[0], p[1], p[2], q[0], q[1], q[2], c[0], c[1], c[2], c[3], side];
                // seen from the other end the direction flips, and with it the side
                let (a_left, a_right) = (vertex(l.from, l.to, 1.0), vertex(l.from, l.to, -1.0));
                let (b_left, b_right) = (vertex(l.to, l.from, -1.0), vertex(l.to, l.from, 1.0));
                [a_left, a_right, b_left, a_right, b_right, b_left]
            })
            .collect();
        let line_buffer = (!line_data.is_empty()).then(|| device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("viewport lines"), contents: &bytes(&line_data), usage: wgpu::BufferUsages::VERTEX }));

        let bg = clear.to_srgba_unmultiplied().map(|v| v as f64 / 255.0);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("viewport") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("viewport"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.msaa,
                    depth_slice: None,
                    resolve_target: Some(&target.resolve),
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: bg[0], g: bg[1], b: bg[2], a: 1.0 }), store: wgpu::StoreOp::Discard },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &mesh.bind_group, &[]);
            pass.set_pipeline(&self.tri_pipeline);
            pass.set_vertex_buffer(0, mesh.vertices.slice(..));
            pass.draw(0..mesh.vertex_count, 0..1);
            if let Some(buffer) = &line_buffer {
                let count = line_data.len() as u32;
                pass.set_vertex_buffer(0, buffer.slice(..));
                pass.set_pipeline(&self.hidden_line_pipeline);
                pass.draw(0..count, 0..1);
                pass.set_pipeline(&self.line_pipeline);
                pass.draw(0..count, 0..1);
            }
        }
        render_state.queue.submit([encoder.finish()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera() -> ArchesCamera {
        // looking down -z from z = 5, 90° vertical field of view, square image
        ArchesCamera { position: [0.0, 0.0, 5.0], x: [2.0, 0.0, 0.0], y: [0.0, 2.0, 0.0], z: [0.0, 0.0, 1.0] }
    }

    fn project(m: &[f32; 16], p: Vec3) -> [f32; 3] {
        let c: [f32; 4] = std::array::from_fn(|row| m[row] * p[0] + m[4 + row] * p[1] + m[8 + row] * p[2] + m[12 + row]);
        [c[0] / c[3], c[1] / c[3], c[2] / c[3]]
    }

    #[test]
    fn home_orbit_matches_arches_camera() {
        let orbit = Orbit::arches(&camera(), 5.0);
        assert!((orbit.fov_y - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
        let eye = orbit.eye();
        assert!(length(sub(eye, [0.0, 0.0, 5.0])) < 1e-5, "{eye:?}");
        assert!(length(sub(orbit.pivot, [0.0; 3])) < 1e-5);

        let m = orbit.view_proj(1.0, 0.1);
        // the pivot is at the center; a point at the top edge of the field of view lands at y = 1
        let center = project(&m, [0.0, 0.0, 0.0]);
        assert!(center[0].abs() < 1e-5 && center[1].abs() < 1e-5);
        let top = project(&m, [0.0, 5.0, 0.0]);
        assert!((top[1] - 1.0).abs() < 1e-4, "{top:?}");
        let right = project(&m, [5.0, 0.0, 0.0]);
        assert!((right[0] - 1.0).abs() < 1e-4, "{right:?}");
        // reversed depth: the near plane at 1, farther is smaller
        assert!((project(&m, [0.0, 0.0, 4.9])[2] - 1.0).abs() < 1e-4);
        assert!(project(&m, [0.0, 0.0, -100.0])[2] < center[2]);
    }

    #[test]
    fn framing_fits_the_box_and_keeps_the_direction() {
        let mut orbit = Orbit::arches(&camera(), 5.0);
        orbit.yaw = 0.3;
        let before = orbit.forward();
        orbit.frame([1.0, 1.0, 1.0], [3.0, 1.0, 1.0], 1.0);
        assert_eq!(orbit.pivot, [2.0, 1.0, 1.0]);
        assert!(length(sub(orbit.forward(), before)) < 1e-6);
        // radius 1 seen through a 90° field of view: the sphere's edge sits inside the top of the image
        let m = orbit.view_proj(1.0, 0.01);
        let (_, up) = orbit.basis();
        let top = project(&m, add(orbit.pivot, up));
        assert!(top[1] > 0.5 && top[1] < 1.0, "{top:?}");

        // in a view half as wide as tall, the sphere fits across instead
        orbit.frame([1.0, 1.0, 1.0], [3.0, 1.0, 1.0], 0.5);
        let m = orbit.view_proj(0.5, 0.01);
        let (right, _) = orbit.basis();
        let side = project(&m, add(orbit.pivot, right));
        assert!(side[0] > 0.5 && side[0] < 1.0, "{side:?}");
    }

    #[test]
    fn orbiting_keeps_the_pivot_centered() {
        let mut orbit = Orbit::arches(&camera(), 5.0);
        orbit.yaw = 0.7;
        orbit.pitch = -0.4;
        let center = project(&orbit.view_proj(1.5, 0.1), orbit.pivot);
        assert!(center[0].abs() < 1e-4 && center[1].abs() < 1e-4, "{center:?}");
        assert!((length(sub(orbit.eye(), orbit.pivot)) - 5.0).abs() < 1e-4);
    }
}
