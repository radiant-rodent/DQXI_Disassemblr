//! OpenGL renderer for the model viewport.
//!
//! Everything happens on the GPU: a real depth buffer (no painter's algorithm),
//! per-pixel two-sided lighting, MSAA from the eframe window, and a scale-aware
//! ground grid. Drawing a 20k triangle environment is a single draw call.

use std::path::Path;
use std::sync::Arc;

use eframe::glow::{self, HasContext};

use crate::math::Vec3;
use crate::render::camera::Camera;
use crate::render::mesh::{Blend, Mesh, Wrap, STRIDE};

const MESH_VS: &str = r#"#version 330 core
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec3 a_normal;
layout(location = 2) in vec2 a_uv;
layout(location = 3) in vec2 a_mask_uv;
layout(location = 4) in float a_alpha;
layout(location = 5) in vec3 a_rgb;
uniform mat4 u_mvp;
uniform mat4 u_model;
uniform mat4 u_view;
out vec3 v_normal;
out vec3 v_view_normal;
out vec3 v_world;
out vec2 v_uv;
out vec2 v_mask_uv;
out float v_alpha;
out vec3 v_rgb;
void main() {
    vec4 world = u_model * vec4(a_pos, 1.0);
    v_world = world.xyz;
    v_normal = mat3(u_model) * a_normal;
    v_view_normal = mat3(u_view) * v_normal;
    v_uv = a_uv;
    v_mask_uv = a_mask_uv;
    v_alpha = a_alpha;
    v_rgb = a_rgb;
    gl_Position = u_mvp * vec4(a_pos, 1.0);
}"#;

const MESH_FS: &str = r#"#version 330 core
in vec3 v_normal;
in vec3 v_view_normal;
in vec3 v_world;
in vec2 v_uv;
in vec2 v_mask_uv;
in float v_alpha;
in vec3 v_rgb;
uniform vec3 u_color;
uniform vec3 u_eye;
uniform float u_flat;
uniform float u_highlight;
uniform float u_use_texture;
uniform float u_alpha_cutoff;
uniform float u_unlit;
uniform float u_color_scale;    // > 0: baked vertex lighting, colour = tex * rgb * scale
uniform float u_frag_on;        // 1: the game's per-pixel scene light (stage 0 = clamp(light * rgb * s0))
uniform vec3 u_light_amb;
uniform vec3 u_light_dif;
uniform vec4 u_light_vec;       // xyz = direction (w 0) or point position (w 1), model space
uniform float u_light_s0;
uniform mat4 u_model;
uniform sampler2D u_texture;
uniform sampler2D u_mask;
uniform float u_mask_channel;   // 0 none, 1 red, 2 1-red, 3 alpha, 4 1-alpha
uniform sampler2D u_env_map;
uniform float u_env_mode;       // 0 none, 1 metal*a, 2 metal*(1-a), 3 gloss*a, 4 gloss*(1-a)
out vec4 frag;
void main() {
    vec3 base = u_color;
    float alpha = 1.0;
    float tex_alpha = 1.0;
    if (u_use_texture > 0.5) {
        vec4 tex = texture(u_texture, v_uv);
        tex_alpha = tex.a;
        alpha = tex.a;
        if (u_mask_channel > 0.5) {
            // the game's alpha combiner reads this channel of a second texture
            vec4 m = texture(u_mask, v_mask_uv);
            float c = u_mask_channel < 2.5 ? m.r : m.a;
            alpha = (u_mask_channel == 2.0 || u_mask_channel == 4.0) ? 1.0 - c : c;
        }
        alpha *= v_alpha;                         // per-vertex fade (1 when not exported)
        // negative cutoff: the game's draw has no alpha test and no blending, so clear texels still draw (monster faces)
        if (u_alpha_cutoff >= 0.0 && alpha <= max(u_alpha_cutoff, 0.02)) discard;
        if (u_alpha_cutoff < 0.0) alpha = 1.0;
        base *= tex.rgb;
    }
    if (u_unlit > 0.5) {                          // additive / multiply: no shading
        // the game's vertex colour still tints them (sky glow spheres: vertex rgb * constant colour)
        if (u_color_scale > 0.0) base = clamp(base * v_rgb * u_color_scale, 0.0, 1.0);
        frag = vec4(base, alpha);
        return;
    }
    vec3 n = normalize(v_normal);
    vec3 v = normalize(u_eye - v_world);
    if (dot(n, v) < 0.0) { n = -n; }              // two sided
    vec3 key = normalize(vec3(0.45, 0.78, 0.55));
    vec3 fill = normalize(vec3(-0.55, -0.25, -0.7));
    float d1 = max(dot(n, key), 0.0);
    float d2 = max(dot(n, fill), 0.0);
    float rim = pow(1.0 - max(dot(n, v), 0.0), 2.5);
    vec3 lit;
    if (u_color_scale > 0.0) {                    // the game's own baked lighting
        vec3 rgb = v_rgb;
        if (u_frag_on > 0.5) {
            // PICA fragment lighting: ambient + diffuse * max(N.L, 0), then the combiner's stage 0 clamps
            vec3 l = u_light_vec.w > 0.5
                ? normalize((u_model * vec4(u_light_vec.xyz, 1.0)).xyz - v_world)
                : normalize(-(mat3(u_model) * u_light_vec.xyz));
            vec3 nn = normalize(v_normal);
            vec3 light = clamp(u_light_amb + u_light_dif * max(dot(nn, l), 0.0), 0.0, 1.0);
            rgb = clamp(light * v_rgb * u_light_s0, 0.0, 1.0);
        }
        lit = clamp(base * rgb * u_color_scale, 0.0, 1.0);
    } else {
        lit = base * (0.30 + 0.70 * d1 + 0.22 * d2)
            + vec3(0.20) * pow(max(dot(n, normalize(key + v)), 0.0), 48.0)
            + base * rim * 0.10;
    }
    if (u_env_mode > 0.5) {
        vec3 vn = normalize(v_view_normal);
        vec2 env_uv = vec2(vn.x * 0.5 + 0.5, 0.5 - vn.y * 0.5);
        vec3 env = texture(u_env_map, env_uv).rgb;
        if (u_env_mode < 2.5) {
            // PICA200 metallic TEV: dark charcoal albedo + bright CameraSphereEnvMap reflection + chrome rim sheen
            float mask = (u_env_mode > 1.5) ? (1.0 - tex_alpha) : tex_alpha;
            vec3 chrome = env * 1.85 + vec3(0.24, 0.26, 0.30) * (0.35 + 0.65 * rim + 0.45 * d1);
            lit = clamp(lit + mask * chrome, 0.0, 1.0);
        } else if (u_env_mode < 4.5) {
            // Glossy non-metal (e.g. Slime): subtle spherical reflection highlight over diffuse color
            float mask = (u_env_mode > 3.5) ? (1.0 - tex_alpha) : tex_alpha;
            lit = clamp(lit + mask * env * 0.75, 0.0, 1.0);
        } else {
            // Multiplicative env-map reflection (e.g. gold/metal plates modulating albedo by CameraSphereEnvMap)
            float mul_mask = (u_env_mode > 5.5) ? tex_alpha : 1.0;
            vec3 spec_glint = vec3(0.22) * pow(max(dot(n, normalize(key + v)), 0.0), 32.0) * env;
            vec3 env_lit = base * (0.35 + env * 2.1) + base * env * (0.45 * d1 + 0.55 * rim) + spec_glint;
            lit = clamp(mix(lit, env_lit, mul_mask), 0.0, 1.0);
        }
    }
    if (u_color_scale <= 0.0) {
        lit = mix(lit, base, u_flat);
    }
    lit = mix(lit, vec3(0.95, 0.72, 0.25), u_highlight * 0.45);
    frag = vec4(lit, alpha);
}"#;

const LINE_VS: &str = r#"#version 330 core
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec3 a_color;
uniform mat4 u_mvp;
out vec3 v_color;
void main() {
    v_color = a_color;
    gl_Position = u_mvp * vec4(a_pos, 1.0);
}"#;

const LINE_FS: &str = r#"#version 330 core
in vec3 v_color;
uniform float u_alpha;
out vec4 frag;
void main() { frag = vec4(v_color, u_alpha); }"#;

const BG_VS: &str = r#"#version 330 core
layout(location = 0) in vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }"#;

const BG_FS: &str = r#"#version 330 core
uniform vec3 u_color;
out vec4 frag;
void main() { frag = vec4(u_color, 1.0); }"#;

#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    pub wireframe: bool,
    pub show_grid: bool,
    pub show_axes: bool,
    pub flat: bool,
    pub highlight: bool,
    /// draw parts the game hides by default (alternate hand poses)
    pub show_hidden: bool,
    pub background: [f32; 3],
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            wireframe: false,
            show_grid: true,
            show_axes: true,
            flat: false,
            highlight: false,
            show_hidden: false,
            background: [0.078, 0.086, 0.106],
        }
    }
}

struct Buffers {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    vertex_count: i32,
}

struct GpuGroup {
    node: String,
    texture: Option<glow::Texture>,
    color: [f32; 3],
    blend: Blend,
    alpha_cutoff: f32,
    hidden: bool,
    mask: Option<glow::Texture>,
    mask_channel: f32,
    env: Option<glow::Texture>,
    env_mode: f32,
    color_scale: f32,
    frag_light: Option<super::mesh::FragLight>,
    priority: i32,
    index_start: i32,
    index_count: i32,
}

impl Buffers {
    unsafe fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
            gl.delete_buffer(self.ebo);
        }
    }
}

pub struct GlRenderer {
    gl: Arc<glow::Context>,
    mesh_prog: glow::Program,
    mesh_mvp: glow::UniformLocation,
    mesh_model: glow::UniformLocation,
    mesh_view: glow::UniformLocation,
    mesh_color: glow::UniformLocation,
    mesh_eye: glow::UniformLocation,
    mesh_flat: glow::UniformLocation,
    mesh_highlight: glow::UniformLocation,
    mesh_use_texture: glow::UniformLocation,
    mesh_texture: glow::UniformLocation,
    mesh_alpha_cutoff: glow::UniformLocation,
    mesh_mask: glow::UniformLocation,
    mesh_mask_channel: glow::UniformLocation,
    mesh_env_map: glow::UniformLocation,
    mesh_env_mode: glow::UniformLocation,
    mesh_color_scale: glow::UniformLocation,
    mesh_frag_on: glow::UniformLocation,
    mesh_light_amb: glow::UniformLocation,
    mesh_light_dif: glow::UniformLocation,
    mesh_light_vec: glow::UniformLocation,
    mesh_light_s0: glow::UniformLocation,
    mesh_unlit: glow::UniformLocation,
    line_prog: glow::Program,
    line_mvp: glow::UniformLocation,
    line_alpha: glow::UniformLocation,
    bg_prog: glow::Program,
    bg_color: glow::UniformLocation,
    bg_vao: glow::VertexArray,
    mesh: Option<Buffers>,
    groups: Vec<GpuGroup>,
    vis_overrides: std::collections::HashMap<String, bool>,
    lines: Option<Buffers>,
    axes: Option<Buffers>,
    mesh_color_value: [f32; 3],
    /// extra models drawn at positions (level actors): key -> buffers + groups
    models: std::collections::HashMap<String, (Buffers, Vec<GpuGroup>)>,
    /// this frame's draws: (model key, model matrix)
    instances: Vec<(String, [f32; 16])>,
    pub uploaded_id: u64,
    /// draws with no alpha test and no blending keep their clear texels (set by the Models panel only)
    pub keep_clear_texels: bool,
    /// serial of the last animated vertex set written over the uploaded mesh
    pub pose_serial: u64,
    pub mesh_label: String,
    pub error: Option<String>,
    pub last_drawn: usize,
    pub last_paints: u64,
    pub version: String,
}

impl GlRenderer {
    pub fn new(gl: Arc<glow::Context>) -> Result<Self, String> {
        unsafe {
            let mesh_prog = build_program(&gl, MESH_VS, MESH_FS)?;
            let line_prog = build_program(&gl, LINE_VS, LINE_FS)?;
            let bg_prog = build_program(&gl, BG_VS, BG_FS)?;

            // single oversized triangle covers any viewport during the bg pass
            let bg_vao = gl.create_vertex_array().map_err(|e| e.to_string())?;
            let bg_vbo = gl.create_buffer().map_err(|e| e.to_string())?;
            gl.bind_vertex_array(Some(bg_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(bg_vbo));
            let verts: [f32; 6] = [-1.0, -1.0, 3.0, -1.0, -1.0, 3.0];
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&verts), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
            gl.bind_vertex_array(None);

            Ok(Self {
                mesh_mvp: uniform(&gl, mesh_prog, "u_mvp")?,
                mesh_model: uniform(&gl, mesh_prog, "u_model")?,
                mesh_view: uniform(&gl, mesh_prog, "u_view")?,
                mesh_color: uniform(&gl, mesh_prog, "u_color")?,
                mesh_eye: uniform(&gl, mesh_prog, "u_eye")?,
                mesh_flat: uniform(&gl, mesh_prog, "u_flat")?,
                mesh_highlight: uniform(&gl, mesh_prog, "u_highlight")?,
                mesh_use_texture: uniform(&gl, mesh_prog, "u_use_texture")?,
                mesh_texture: uniform(&gl, mesh_prog, "u_texture")?,
                mesh_alpha_cutoff: uniform(&gl, mesh_prog, "u_alpha_cutoff")?,
                mesh_mask: uniform(&gl, mesh_prog, "u_mask")?,
                mesh_mask_channel: uniform(&gl, mesh_prog, "u_mask_channel")?,
                mesh_env_map: uniform(&gl, mesh_prog, "u_env_map")?,
                mesh_env_mode: uniform(&gl, mesh_prog, "u_env_mode")?,
                mesh_color_scale: uniform(&gl, mesh_prog, "u_color_scale")?,
                mesh_frag_on: uniform(&gl, mesh_prog, "u_frag_on")?,
                mesh_light_amb: uniform(&gl, mesh_prog, "u_light_amb")?,
                mesh_light_dif: uniform(&gl, mesh_prog, "u_light_dif")?,
                mesh_light_vec: uniform(&gl, mesh_prog, "u_light_vec")?,
                mesh_light_s0: uniform(&gl, mesh_prog, "u_light_s0")?,
                mesh_unlit: uniform(&gl, mesh_prog, "u_unlit")?,
                line_mvp: uniform(&gl, line_prog, "u_mvp")?,
                line_alpha: uniform(&gl, line_prog, "u_alpha")?,
                bg_color: uniform(&gl, bg_prog, "u_color")?,
                mesh_prog,
                line_prog,
                bg_prog,
                bg_vao,
                mesh: None,
                groups: Vec::new(),
                vis_overrides: Default::default(),
                lines: None,
                axes: None,
                mesh_color_value: [0.8, 0.79, 0.76],
                models: Default::default(),
                instances: Vec::new(),
                uploaded_id: 0,
                keep_clear_texels: false,
                pose_serial: 0,
                mesh_label: String::new(),
                error: None,
                last_drawn: 0,
                last_paints: 0,
                version: gl.get_parameter_string(glow::VERSION),
                gl,
            })
        }
    }

    pub fn has_mesh(&self) -> bool {
        self.mesh.is_some()
    }

    pub fn has_model(&self, key: &str) -> bool {
        self.models.contains_key(key)
    }

    fn build_gpu_group(&self, group: &crate::render::mesh::MeshGroup, keep_clear_texels: bool, hide_default_mat: bool) -> GpuGroup {
        let texture = group
            .texture_path
            .as_deref()
            .and_then(|path| self.load_texture(path, group.wrap).ok());
        // Opaque actor meshes with no alpha test or mask keep clear texels (e.g. colored Tockle eyes, monster faces).
        let no_test = keep_clear_texels && group.blend == Blend::Opaque && group.alpha_cutoff == 0.0 && group.mask_path.is_none();
        let env = group
            .env_path
            .as_deref()
            .and_then(|path| self.load_texture(path, [Wrap::Clamp; 2]).ok());
        let env_mode = if env.is_some() { group.env_mode.code() } else { 0.0 };
        GpuGroup {
            node: group.node.clone(),
            texture,
            color: group.color,
            blend: group.blend,
            alpha_cutoff: if no_test { -1.0 } else { group.alpha_cutoff },
            // untextured leftovers (ground-shadow decals the exporter could not texture) draw as white squares;
            // untextured draws coloured by their vertices (sky glow spheres behind cloud layers, x004_001a) are real
            hidden: group.hidden
                || (hide_default_mat && texture.is_none() && group.material == "default_mat" && group.color_scale <= 0.0),
            mask: group.mask_path.as_deref().and_then(|path| self.load_texture(path, [Wrap::Repeat; 2]).ok()),
            mask_channel: group.mask_channel.code(),
            env,
            env_mode,
            color_scale: group.color_scale,
            frag_light: group.frag_light,
            priority: group.priority,
            index_start: group.index_start as i32,
            index_count: group.index_count as i32,
        }
    }

    fn fallback_group(mesh: &Mesh) -> GpuGroup {
        GpuGroup {
            node: String::new(),
            texture: None,
            color: mesh.color,
            blend: Blend::Opaque,
            alpha_cutoff: 0.0,
            hidden: false,
            mask: None,
            mask_channel: 0.0,
            env: None,
            env_mode: 0.0,
            color_scale: 0.0,
            frag_light: None,
            priority: 0,
            index_start: 0,
            index_count: mesh.indices.len() as i32,
        }
    }

    pub fn set_vis_overrides(&mut self, vis: Option<&std::collections::HashMap<String, bool>>) {
        self.vis_overrides.clear();
        if let Some(map) = vis {
            self.vis_overrides.extend(map.iter().map(|(k, &v)| (k.clone(), v)));
        }
    }

    /// Uploads a model that is drawn at several positions (see `set_instances`).
    pub fn upload_model(&mut self, key: &str, mesh: &Mesh) -> Result<(), String> {
        let buffers = self.upload_mesh(&mesh.vertices, &mesh.indices)?;
        let mut groups: Vec<GpuGroup> = mesh
            .groups
            .iter()
            .map(|g| self.build_gpu_group(g, true, true))
            .collect();
        if groups.is_empty() {
            groups.push(Self::fallback_group(mesh));
        }
        self.models.insert(key.to_string(), (buffers, groups));
        Ok(())
    }

    pub fn set_instances(&mut self, instances: Vec<(String, [f32; 16])>) {
        self.instances = instances;
    }

    /// Upload a mesh and rebuild the matching ground grid / axes.
    pub fn upload(&mut self, id: u64, mesh: &Mesh) -> Result<(), String> {
        unsafe {
            if let Some(old) = self.mesh.take() {
                old.destroy(&self.gl);
            }
            if let Some(old) = self.lines.take() {
                old.destroy(&self.gl);
            }
            if let Some(old) = self.axes.take() {
                old.destroy(&self.gl);
            }
            for group in self.groups.drain(..) {
                for tex in [group.texture, group.mask, group.env].into_iter().flatten() {
                    self.gl.delete_texture(tex);
                }
            }
            self.mesh = Some(self.upload_mesh(&mesh.vertices, &mesh.indices)?);
            let keep_clear = self.keep_clear_texels;
            self.groups = mesh
                .groups
                .iter()
                .map(|g| self.build_gpu_group(g, keep_clear, !keep_clear))
                .collect();
            if self.groups.is_empty() {
                self.groups.push(Self::fallback_group(mesh));
            }
            let (grid, axes) = self.grid_geometry(&mesh.bounds);
            self.lines = Some(self.upload_vertices(&grid, &[])?);
            self.axes = Some(self.upload_vertices(&axes, &[])?);
        }
        self.vis_overrides.clear();
        self.mesh_label = mesh.name.clone();
        self.mesh_color_value = mesh.color;
        self.uploaded_id = id;
        self.pose_serial = 0;
        Ok(())
    }

    /// Overwrites the uploaded mesh's vertices (same layout and count) with an
    /// animated pose, without touching textures or indices.
    pub fn update_vertices(&mut self, serial: u64, data: &[f32]) {
        let Some(buffers) = self.mesh.as_ref() else { return };
        if data.len() / STRIDE != buffers.vertex_count as usize {
            return;
        }
        unsafe {
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffers.vbo));
            self.gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, as_bytes(data));
            self.gl.bind_buffer(glow::ARRAY_BUFFER, None);
        }
        self.pose_serial = serial;
    }

    fn upload_mesh(&self, data: &[f32], indices: &[u32]) -> Result<Buffers, String> {
        unsafe {
            let vao = self.gl.create_vertex_array().map_err(|e| e.to_string())?;
            let vbo = self.gl.create_buffer().map_err(|e| e.to_string())?;
            let ebo = self.gl.create_buffer().map_err(|e| e.to_string())?;
            self.gl.bind_vertex_array(Some(vao));
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            self.gl
                .buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(data), glow::STATIC_DRAW);
            self.gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
            self.gl
                .buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, as_bytes(indices), glow::STATIC_DRAW);
            let stride = (STRIDE * 4) as i32;
            for (location, size, offset) in [(0, 3, 0), (1, 3, 12), (2, 2, 24), (3, 2, 32), (4, 1, 40), (5, 3, 44)] {
                self.gl.enable_vertex_attrib_array(location);
                self.gl
                    .vertex_attrib_pointer_f32(location, size, glow::FLOAT, false, stride, offset);
            }
            self.gl.bind_vertex_array(None);
            Ok(Buffers {
                vao,
                vbo,
                ebo,
                vertex_count: (data.len() / STRIDE) as i32,
            })
        }
    }

    fn load_texture(&self, path: &Path, wrap: [Wrap; 2]) -> Result<glow::Texture, String> {
        let gl_wrap = |w: Wrap| match w {
            Wrap::Repeat => glow::REPEAT,
            Wrap::Mirror => glow::MIRRORED_REPEAT,
            Wrap::Clamp => glow::CLAMP_TO_EDGE,
        } as i32;
        let image = image::open(path)
            .map_err(|e| format!("{path:?}: {e}"))?
            .to_rgba8();
        let (width, height) = image.dimensions();
        unsafe {
            let texture = self.gl.create_texture().map_err(|e| e.to_string())?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::NEAREST as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::NEAREST as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                gl_wrap(wrap[0]),
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                gl_wrap(wrap[1]),
            );
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(image.as_raw())),
            );
            self.gl.bind_texture(glow::TEXTURE_2D, None);
            Ok(texture)
        }
    }

    fn upload_vertices(&self, data: &[f32], indices: &[u32]) -> Result<Buffers, String> {
        unsafe {
            let vao = self.gl.create_vertex_array().map_err(|e| e.to_string())?;
            let vbo = self.gl.create_buffer().map_err(|e| e.to_string())?;
            let ebo = self.gl.create_buffer().map_err(|e| e.to_string())?;
            self.gl.bind_vertex_array(Some(vao));
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            self.gl
                .buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(data), glow::STATIC_DRAW);
            self.gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
            self.gl
                .buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, as_bytes(indices), glow::STATIC_DRAW);
            self.gl.enable_vertex_attrib_array(0);
            self.gl
                .vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 24, 0);
            self.gl.enable_vertex_attrib_array(1);
            self.gl
                .vertex_attrib_pointer_f32(1, 3, glow::FLOAT, false, 24, 12);
            self.gl.bind_vertex_array(None);
            Ok(Buffers {
                vao,
                vbo,
                ebo,
                vertex_count: (data.len() / 6) as i32,
            })
        }
    }

    /// A grid sized to the model, plus coloured origin axes.
    fn grid_geometry(&self, bounds: &crate::render::mesh::Bounds) -> (Vec<f32>, Vec<f32>) {
        let radius = bounds.radius().max(1e-3);
        let step = 10f32.powf((radius.max(0.5) / 4.0).log10().floor());
        let extent = (radius * 1.6 / step).ceil() * step;
        let divisions = (extent / step).round().clamp(1.0, 60.0) as i32;
        let base_y = bounds.min.y.min(0.0) - step * 0.001;
        let mut grid: Vec<f32> = Vec::new();
        let mut push = |a: Vec3, b: Vec3, c: [f32; 3]| {
            grid.extend_from_slice(&[a.x, a.y, a.z, c[0], c[1], c[2]]);
            grid.extend_from_slice(&[b.x, b.y, b.z, c[0], c[1], c[2]]);
        };
        let color = [0.42f32, 0.46, 0.54];
        let axis_color = [0.85f32, 0.88, 0.95];
        for i in -divisions..=divisions {
            let t = i as f32 * step;
            let c = if i == 0 { axis_color } else { color };
            push(Vec3::new(t, base_y, -extent), Vec3::new(t, base_y, extent), c);
            push(Vec3::new(-extent, base_y, t), Vec3::new(extent, base_y, t), c);
        }
        let mut axes: Vec<f32> = Vec::new();
        let mut push_axis = |a: Vec3, b: Vec3, c: [f32; 3]| {
            axes.extend_from_slice(&[a.x, a.y, a.z, c[0], c[1], c[2]]);
            axes.extend_from_slice(&[b.x, b.y, b.z, c[0], c[1], c[2]]);
        };
        let o = Vec3::new(0.0, base_y, 0.0);
        let l = radius * 0.85;
        push_axis(o, Vec3::new(l, base_y, 0.0), [0.91, 0.35, 0.32]);
        push_axis(o, Vec3::new(0.0, base_y + l, 0.0), [0.37, 0.83, 0.60]);
        push_axis(o, Vec3::new(0.0, base_y, l), [0.45, 0.65, 0.98]);
        (grid, axes)
    }

    /// Draw every group of one model (opaque first, then see-through) with the uniforms already set.
    /// Returns the index count drawn.
    fn draw_groups(
        &self,
        gl: &glow::Context,
        buffers: &Buffers,
        groups: &[GpuGroup],
        opts: &RenderOptions,
        vis: Option<&std::collections::HashMap<String, bool>>,
    ) -> i32 {
        unsafe {
                    gl.bind_vertex_array(Some(buffers.vao));
                    gl.uniform_1_i32(Some(&self.mesh_texture), 0);
                    gl.uniform_1_i32(Some(&self.mesh_mask), 1);
                    gl.uniform_1_i32(Some(&self.mesh_env_map), 2);
                    let mut drawn = 0i32;
                    // the game's order: opaque first, then see-through draws without depth writes
                    let passes = [Blend::Opaque, Blend::Alpha, Blend::Multiply, Blend::Additive];
                    // inside a pass the game's mesh priority decides the order (stable: file order otherwise)
                    let mut ordered: Vec<(Blend, &GpuGroup)> = Vec::with_capacity(groups.len());
                    for pass in passes {
                        let start = ordered.len();
                        ordered.extend(groups.iter().filter(|g| g.blend == pass).map(|g| (pass, g)));
                        if pass != Blend::Opaque {
                            ordered[start..].sort_by_key(|(_, g)| g.priority);
                        }
                    }
                    for (pass, group) in ordered
                    {
                        let hidden = vis
                            .filter(|_| !group.node.is_empty())
                            .and_then(|map| map.get(&group.node).map(|&v| !v))
                            .unwrap_or(group.hidden);
                        if group.index_count <= 0 || (hidden && !opts.show_hidden) {
                            continue;
                        }
                        match pass {
                            Blend::Opaque => {
                                gl.disable(glow::BLEND);
                                gl.depth_mask(true);
                            }
                            Blend::Alpha => {
                                gl.enable(glow::BLEND);
                                gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
                                gl.depth_mask(false);
                            }
                            Blend::Additive => {
                                gl.enable(glow::BLEND);
                                gl.blend_func(glow::SRC_ALPHA, glow::ONE);
                                gl.depth_mask(false);
                            }
                            Blend::Multiply => {
                                gl.enable(glow::BLEND);
                                gl.blend_func(glow::DST_COLOR, glow::ZERO);
                                gl.depth_mask(false);
                            }
                        }
                        let unlit = matches!(pass, Blend::Additive | Blend::Multiply) && !opts.wireframe;
                        gl.uniform_1_f32(Some(&self.mesh_unlit), if unlit { 1.0 } else { 0.0 });
                        gl.uniform_1_f32(Some(&self.mesh_alpha_cutoff), group.alpha_cutoff);
                        // flat shading / wireframe inspect geometry, so they keep the viewer's own light
                        let baked = if opts.flat || opts.wireframe { 0.0 } else { group.color_scale };
                        gl.uniform_1_f32(Some(&self.mesh_color_scale), baked);
                        match group.frag_light.filter(|_| baked > 0.0) {
                            Some(fl) => {
                                gl.uniform_1_f32(Some(&self.mesh_frag_on), 1.0);
                                gl.uniform_3_f32(Some(&self.mesh_light_amb), fl.ambient[0], fl.ambient[1], fl.ambient[2]);
                                gl.uniform_3_f32(Some(&self.mesh_light_dif), fl.diffuse[0], fl.diffuse[1], fl.diffuse[2]);
                                gl.uniform_4_f32(
                                    Some(&self.mesh_light_vec),
                                    fl.vec[0],
                                    fl.vec[1],
                                    fl.vec[2],
                                    if fl.point { 1.0 } else { 0.0 },
                                );
                                gl.uniform_1_f32(Some(&self.mesh_light_s0), fl.stage0_scale);
                            }
                            None => gl.uniform_1_f32(Some(&self.mesh_frag_on), 0.0),
                        }
                        match group.mask {
                            Some(mask) => {
                                gl.active_texture(glow::TEXTURE1);
                                gl.bind_texture(glow::TEXTURE_2D, Some(mask));
                                gl.uniform_1_f32(Some(&self.mesh_mask_channel), group.mask_channel);
                            }
                            None => gl.uniform_1_f32(Some(&self.mesh_mask_channel), 0.0),
                        }
                        match group.env {
                            Some(env) if !opts.wireframe => {
                                gl.active_texture(glow::TEXTURE2);
                                gl.bind_texture(glow::TEXTURE_2D, Some(env));
                                gl.uniform_1_f32(Some(&self.mesh_env_mode), group.env_mode);
                            }
                            _ => gl.uniform_1_f32(Some(&self.mesh_env_mode), 0.0),
                        }
                        gl.uniform_3_f32(
                            Some(&self.mesh_color),
                            group.color[0],
                            group.color[1],
                            group.color[2],
                        );
                        gl.active_texture(glow::TEXTURE0);
                        match group.texture {
                            Some(tex) => {
                                gl.uniform_1_f32(Some(&self.mesh_use_texture), 1.0);
                                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                            }
                            None => {
                                gl.uniform_1_f32(Some(&self.mesh_use_texture), 0.0);
                                gl.bind_texture(glow::TEXTURE_2D, None);
                            }
                        }
                        gl.draw_elements(
                            glow::TRIANGLES,
                            group.index_count,
                            glow::UNSIGNED_INT,
                            group.index_start * 4,
                        );
                        drawn += group.index_count;
                    }

            drawn
        }
    }

    /// Draw one frame into the current framebuffer viewport.
    ///
    /// `viewport` is `[x, y_from_bottom, width, height]` in physical pixels.
    pub fn paint(
        &mut self,
        viewport: [i32; 4],
        camera: &Camera,
        opts: &RenderOptions,
    ) {
        let gl = self.gl.clone();
        self.last_paints += 1;
        let aspect = viewport[2] as f32 / viewport[3].max(1) as f32;
        let view = camera.view_matrix();
        let mvp = camera.proj_matrix(aspect).mul(view);
        let eye = camera.eye();
        unsafe {
            gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
            gl.clear(glow::DEPTH_BUFFER_BIT);
            gl.disable(glow::CULL_FACE);
            gl.depth_mask(true);
            gl.depth_func(glow::LEQUAL);

            // background
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.bg_prog));
            gl.uniform_3_f32(Some(&self.bg_color), opts.background[0], opts.background[1], opts.background[2]);
            gl.bind_vertex_array(Some(self.bg_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            // grid + axes
            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            gl.enable(glow::DEPTH_TEST);
            gl.use_program(Some(self.line_prog));
            gl.uniform_matrix_4_f32_slice(Some(&self.line_mvp), false, &mvp.0);
            if opts.show_grid {
                if let Some(b) = &self.lines {
                    gl.uniform_1_f32(Some(&self.line_alpha), 0.5);
                    gl.bind_vertex_array(Some(b.vao));
                    gl.draw_arrays(glow::LINES, 0, b.vertex_count);
                }
            }
            if opts.show_axes {
                if let Some(b) = &self.axes {
                    gl.uniform_1_f32(Some(&self.line_alpha), 0.95);
                    gl.bind_vertex_array(Some(b.vao));
                    gl.line_width(2.0);
                    gl.draw_arrays(glow::LINES, 0, b.vertex_count);
                    gl.line_width(1.0);
                }
            }

            // mesh
            if let Some(b) = &self.mesh {
                gl.disable(glow::BLEND);
                gl.use_program(Some(self.mesh_prog));
                gl.uniform_matrix_4_f32_slice(Some(&self.mesh_mvp), false, &mvp.0);
                let model = crate::math::Mat4::identity();
                gl.uniform_matrix_4_f32_slice(Some(&self.mesh_model), false, &model.0);
                gl.uniform_matrix_4_f32_slice(Some(&self.mesh_view), false, &view.0);
                gl.uniform_3_f32(Some(&self.mesh_eye), eye.x, eye.y, eye.z);
                let color = self.mesh_color_value;
                gl.uniform_3_f32(Some(&self.mesh_color), color[0], color[1], color[2]);
                gl.uniform_1_f32(Some(&self.mesh_flat), if opts.flat { 1.0 } else { 0.0 });
                gl.uniform_1_f32(
                    Some(&self.mesh_highlight),
                    if opts.highlight { 1.0 } else { 0.0 },
                );
                gl.polygon_mode(
                    glow::FRONT_AND_BACK,
                    if opts.wireframe { glow::LINE } else { glow::FILL },
                );
                let drawn = self.draw_groups(&gl, b, &self.groups, opts, Some(&self.vis_overrides));
                self.last_drawn = (drawn / 3).max(0) as usize;
                gl.depth_mask(true);
                // actors and other placed models: same program, a model matrix per instance
                for (key, matrix) in &self.instances {
                    let Some((buffers, groups)) = self.models.get(key) else { continue };
                    let model = crate::math::Mat4(*matrix);
                    let placed = mvp.mul(model);
                    gl.uniform_matrix_4_f32_slice(Some(&self.mesh_mvp), false, &placed.0);
                    gl.uniform_matrix_4_f32_slice(Some(&self.mesh_model), false, &model.0);
                    self.draw_groups(&gl, buffers, groups, opts, None);
                    gl.depth_mask(true);
                }
                gl.uniform_matrix_4_f32_slice(Some(&self.mesh_mvp), false, &mvp.0);
                gl.disable(glow::BLEND);
                gl.bind_texture(glow::TEXTURE_2D, None);
                gl.polygon_mode(glow::FRONT_AND_BACK, glow::FILL);
            }

            // leave egui a clean slate
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
        }
    }
}

fn as_bytes<T>(data: &[T]) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(data.as_ptr() as *const u8, std::mem::size_of_val(data))
    }
}

unsafe fn build_program(gl: &glow::Context, vs: &str, fs: &str) -> Result<glow::Program, String> {
    unsafe {
        let program = gl.create_program().map_err(|e| e.to_string())?;
        let mut shaders = Vec::new();
        for (kind, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
            let shader = gl.create_shader(kind).map_err(|e| e.to_string())?;
            gl.shader_source(shader, src);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(format!("shader compile error: {}", gl.get_shader_info_log(shader)));
            }
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(format!("link error: {}", gl.get_program_info_log(program)));
        }
        for shader in shaders {
            gl.detach_shader(program, shader);
            gl.delete_shader(shader);
        }
        Ok(program)
    }
}

unsafe fn uniform(
    gl: &glow::Context,
    program: glow::Program,
    name: &str,
) -> Result<glow::UniformLocation, String> {
    unsafe {
        gl.get_uniform_location(program, name)
            .ok_or_else(|| format!("missing uniform {name}"))
    }
}
