//! OpenGL (glow) renderer for the 3D viewport, drawn inside an egui paint callback.

use crate::mesh::Mesh;
use eframe::glow::{self, HasContext};
use glam::{Mat3, Mat4, Vec3};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub struct DrawItem {
    pub mesh: Arc<Mesh>,
    pub model: Mat4,
    pub color: [f32; 4],
    pub vcolor: bool,
    pub hole: bool,
    pub highlight: f32,
}

impl DrawItem {
    fn transparent(&self) -> bool {
        self.hole || self.color[3] < 0.999
    }
}

pub struct FrameData {
    pub vp: Mat4,
    pub eye: Vec3,
    pub items: Vec<DrawItem>,
    pub grid_half: f32,
    /// Workplane frame the grid is drawn in (identity = the ground).
    pub grid_model: Mat4,
    pub grid_custom: bool,
}

struct GpuMesh {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    count: i32,
}

pub struct Renderer {
    mesh_prog: glow::Program,
    grid_prog: glow::Program,
    grid_vao: glow::VertexArray,
    _grid_vbo: glow::Buffer,
    meshes: HashMap<u64, GpuMesh>,
}

const MESH_VS: &str = r#"#version 330 core
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec3 a_normal;
layout(location = 2) in vec3 a_color;
uniform mat4 u_mvp;
uniform mat4 u_model;
uniform mat3 u_normal_mat;
out vec3 v_normal;
out vec3 v_color;
out vec3 v_world;
void main() {
    v_world = (u_model * vec4(a_pos, 1.0)).xyz;
    v_normal = u_normal_mat * a_normal;
    v_color = a_color;
    gl_Position = u_mvp * vec4(a_pos, 1.0);
}
"#;

const MESH_FS: &str = r#"#version 330 core
in vec3 v_normal;
in vec3 v_color;
in vec3 v_world;
uniform vec4 u_color;
uniform int u_use_vcolor;
uniform int u_hole;
uniform vec3 u_eye;
uniform float u_highlight;
out vec4 frag;
void main() {
    vec3 V = normalize(u_eye - v_world);
    vec3 n = normalize(v_normal);
    if (dot(n, V) < 0.0) n = -n;
    vec3 L = normalize(vec3(0.35, -0.45, 0.82));
    float diff = max(dot(n, L), 0.0);
    float headlight = max(dot(n, V), 0.0);
    float light = 0.28 + 0.50 * diff + 0.32 * headlight;
    vec3 H = normalize(L + V);
    float spec = pow(max(dot(n, H), 0.0), 40.0) * 0.18;
    vec3 base = (u_use_vcolor == 1) ? v_color : u_color.rgb;
    vec3 c = base * light + vec3(spec);
    float a = u_color.a;
    if (u_hole == 1) {
        float st = step(0.5, fract((gl_FragCoord.x + gl_FragCoord.y) / 14.0));
        c = mix(vec3(0.55), vec3(0.78), st) * (0.6 + 0.4 * light);
        a = 0.42;
    }
    c = mix(c, vec3(0.30, 0.62, 1.0), u_highlight);
    frag = vec4(c, a);
}
"#;

const GRID_VS: &str = r#"#version 330 core
layout(location = 0) in vec2 a_pos;
uniform mat4 u_vp;
uniform mat4 u_model;
uniform float u_half;
out vec2 v_xy;
void main() {
    v_xy = a_pos * u_half;
    gl_Position = u_vp * u_model * vec4(v_xy, -0.02, 1.0);
}
"#;

const GRID_FS: &str = r#"#version 330 core
in vec2 v_xy;
uniform float u_half;
uniform float u_custom;
out vec4 frag;
float grid(vec2 c, float s, float w) {
    vec2 q = c / s;
    vec2 fw = fwidth(q);
    vec2 g = abs(fract(q - 0.5) - 0.5) / fw;
    float l = 1.0 - min(min(g.x, g.y) / w, 1.0);
    // fade out when lines would be denser than a few pixels
    float fade = 1.0 - smoothstep(0.15, 0.45, max(fw.x, fw.y));
    return l * fade;
}
void main() {
    vec3 c = mix(vec3(0.80, 0.87, 0.96), vec3(0.99, 0.88, 0.74), u_custom);
    c = mix(c, vec3(0.64, 0.74, 0.88), grid(v_xy, 1.0, 1.0) * 0.8);
    c = mix(c, vec3(0.42, 0.55, 0.76), grid(v_xy, 10.0, 1.4));
    float edge = max(abs(v_xy.x), abs(v_xy.y));
    if (edge > u_half - 2.0 * fwidth(edge)) c = vec3(0.30, 0.45, 0.70);
    frag = vec4(c, 0.86);
}
"#;

unsafe fn compile(gl: &glow::Context, vs: &str, fs: &str) -> glow::Program {
    let program = gl.create_program().expect("create program");
    let mut shaders = Vec::new();
    for (ty, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
        let s = gl.create_shader(ty).expect("create shader");
        gl.shader_source(s, src);
        gl.compile_shader(s);
        if !gl.get_shader_compile_status(s) {
            panic!("shader compile error: {}", gl.get_shader_info_log(s));
        }
        gl.attach_shader(program, s);
        shaders.push(s);
    }
    gl.link_program(program);
    if !gl.get_program_link_status(program) {
        panic!("program link error: {}", gl.get_program_info_log(program));
    }
    for s in shaders {
        gl.detach_shader(program, s);
        gl.delete_shader(s);
    }
    program
}

fn as_bytes(data: &[f32]) -> &[u8] {
    // SAFETY: f32 has no padding and any byte pattern is a valid u8.
    unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, std::mem::size_of_val(data)) }
}

impl Renderer {
    pub fn new(gl: &glow::Context) -> Self {
        unsafe {
            let mesh_prog = compile(gl, MESH_VS, MESH_FS);
            let grid_prog = compile(gl, GRID_VS, GRID_FS);
            let quad: [f32; 12] = [-1., -1., 1., -1., 1., 1., -1., -1., 1., 1., -1., 1.];
            let grid_vao = gl.create_vertex_array().unwrap();
            gl.bind_vertex_array(Some(grid_vao));
            let grid_vbo = gl.create_buffer().unwrap();
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(grid_vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&quad), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            Self { mesh_prog, grid_prog, grid_vao, _grid_vbo: grid_vbo, meshes: HashMap::new() }
        }
    }

    unsafe fn upload(gl: &glow::Context, mesh: &Mesh) -> GpuMesh {
        let mut data: Vec<f32> = Vec::with_capacity(mesh.tris.len() * 27);
        for t in &mesh.tris {
            for v in &t.v {
                data.extend_from_slice(&[
                    v.pos.x, v.pos.y, v.pos.z, v.normal.x, v.normal.y, v.normal.z, t.color[0],
                    t.color[1], t.color[2],
                ]);
            }
        }
        let vao = gl.create_vertex_array().unwrap();
        gl.bind_vertex_array(Some(vao));
        let vbo = gl.create_buffer().unwrap();
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&data), glow::STATIC_DRAW);
        for (loc, off) in [(0u32, 0i32), (1, 12), (2, 24)] {
            gl.enable_vertex_attrib_array(loc);
            gl.vertex_attrib_pointer_f32(loc, 3, glow::FLOAT, false, 36, off);
        }
        gl.bind_vertex_array(None);
        gl.bind_buffer(glow::ARRAY_BUFFER, None);
        GpuMesh { vao, vbo, count: (mesh.tris.len() * 3) as i32 }
    }

    pub fn paint(&mut self, gl: &glow::Context, f: &FrameData) {
        unsafe {
            // keep the GPU cache in sync with what is drawn this frame
            let used: HashSet<u64> = f.items.iter().map(|i| i.mesh.id).collect();
            for it in &f.items {
                if !self.meshes.contains_key(&it.mesh.id) {
                    let g = Self::upload(gl, &it.mesh);
                    self.meshes.insert(it.mesh.id, g);
                }
            }
            let stale: Vec<u64> = self.meshes.keys().filter(|k| !used.contains(k)).copied().collect();
            for k in stale {
                if let Some(g) = self.meshes.remove(&k) {
                    gl.delete_vertex_array(g.vao);
                    gl.delete_buffer(g.vbo);
                }
            }

            gl.clear_color(0.93, 0.95, 0.98, 1.0);
            gl.depth_mask(true);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LEQUAL);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::BLEND);

            // opaque solids
            gl.use_program(Some(self.mesh_prog));
            let loc = |n: &str| gl.get_uniform_location(self.mesh_prog, n);
            gl.uniform_3_f32(loc("u_eye").as_ref(), f.eye.x, f.eye.y, f.eye.z);
            for it in f.items.iter().filter(|i| !i.transparent()) {
                self.draw_item(gl, f, it);
            }

            // workplane
            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            gl.depth_mask(false);
            gl.use_program(Some(self.grid_prog));
            let gl_loc = |n: &str| gl.get_uniform_location(self.grid_prog, n);
            gl.uniform_matrix_4_f32_slice(gl_loc("u_vp").as_ref(), false, &f.vp.to_cols_array());
            gl.uniform_1_f32(gl_loc("u_half").as_ref(), f.grid_half);
            gl.uniform_matrix_4_f32_slice(gl_loc("u_model").as_ref(), false, &f.grid_model.to_cols_array());
            gl.uniform_1_f32(gl_loc("u_custom").as_ref(), if f.grid_custom { 1.0 } else { 0.0 });
            gl.bind_vertex_array(Some(self.grid_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 6);

            // holes and ghosts
            gl.use_program(Some(self.mesh_prog));
            for it in f.items.iter().filter(|i| i.transparent()) {
                self.draw_item(gl, f, it);
            }

            gl.depth_mask(true);
            gl.disable(glow::DEPTH_TEST);
            gl.bind_vertex_array(None);
            gl.use_program(None);
        }
    }

    unsafe fn draw_item(&self, gl: &glow::Context, f: &FrameData, it: &DrawItem) {
        let Some(g) = self.meshes.get(&it.mesh.id) else { return };
        if g.count == 0 {
            return;
        }
        let p = self.mesh_prog;
        let loc = |n: &str| gl.get_uniform_location(p, n);
        let nm = Mat3::from_mat4(it.model).inverse().transpose();
        gl.uniform_matrix_4_f32_slice(loc("u_mvp").as_ref(), false, &(f.vp * it.model).to_cols_array());
        gl.uniform_matrix_4_f32_slice(loc("u_model").as_ref(), false, &it.model.to_cols_array());
        gl.uniform_matrix_3_f32_slice(loc("u_normal_mat").as_ref(), false, &nm.to_cols_array());
        let c = it.color;
        gl.uniform_4_f32(loc("u_color").as_ref(), c[0], c[1], c[2], c[3]);
        gl.uniform_1_i32(loc("u_use_vcolor").as_ref(), it.vcolor as i32);
        gl.uniform_1_i32(loc("u_hole").as_ref(), it.hole as i32);
        gl.uniform_1_f32(loc("u_highlight").as_ref(), it.highlight);
        gl.bind_vertex_array(Some(g.vao));
        gl.draw_arrays(glow::TRIANGLES, 0, g.count);
    }
}
