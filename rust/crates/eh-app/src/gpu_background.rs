//! Живой фон на видеокарте: тот же кадр, что рисует `background` (туманности, частицы,
//! связи, следы), но фигурами OpenGL под интерфейсом Slint — в момент BeforeRendering,
//! после очистки кадра и до отрисовки элементов.
//!
//! Зачем: процессорный путь каждый кадр рисовал растр размером с окно (5 МБ при
//! 1416×899) и отдавал его окну новой картинкой, а рендерер заново создавал из неё
//! текстуру. Замер на странице настроек при 60 кадрах/с: растр ~18% ядра, передача
//! картинки ~20% ядра и ~8% GPU — больше, чем сама перерисовка интерфейса (~19%).
//! Здесь на кадр передаётся только ~2 тыс. вершин (~60 КБ).
//!
//! Шейдеры — GLSL `#version 100`, как у самого femtovg: компилируются в том же контексте.
//! Нет OpenGL (программный рендерер), шейдер не собрался или GL сообщил об ошибке —
//! остаётся процессорный путь, картинка та же.

use std::ffi::{c_void, CStr};

use glow::HasContext;

use crate::background::{Frame, GLOW_ALPHA, GLOW_RADIUS, LINK_WIDTH};

const SHAPES_VS: &str = r#"#version 100
attribute vec2 a_pos;
attribute vec2 a_local;
attribute vec4 a_params;
uniform vec2 u_view;
varying vec2 v_local;
varying vec4 v_params;
void main() {
    v_local = a_local;
    v_params = a_params;
    gl_Position = vec4(2.0 * a_pos.x / u_view.x - 1.0, 1.0 - 2.0 * a_pos.y / u_view.y, 0.0, 1.0);
}
"#;

// params: x — вид (0 круг, 1 отрезок, 2 след лапы), y — радиус, толщина или размер следа
// (px), z — длина отрезка (px) или сила ореола следа, w — непрозрачность. Покрытие пикселя считается
// аналитически: края сглажены так же мягко, как у tiny-skia, а суммарная яркость равна
// площади фигуры. След — объединение эллипсов `eh_cover::PAW_PARTS` (приближённое
// расстояние до края эллипса), локальные координаты уже в системе следа.
fn shapes_fs() -> String {
    let mut paw = String::new();
    for (cx, cy, rx, ry, deg) in eh_cover::PAW_PARTS {
        let a = deg.to_radians();
        paw += &format!("    d = min(d, ell(p - vec2({cx:.4}, {cy:.4}), vec2({rx:.4}, {ry:.4}), {a:.5}));\n");
    }
    format!(
        r#"#version 100
precision highp float;
varying vec2 v_local;
varying vec4 v_params;
uniform float u_fade;
float ell(vec2 q, vec2 r, float a) {{
    float c = cos(a);
    float s = sin(a);
    q = vec2(c * q.x + s * q.y, c * q.y - s * q.x);
    float k0 = length(q / r);
    float k1 = length(q / (r * r));
    return k1 > 0.0 ? k0 * (k0 - 1.0) / k1 : -min(r.x, r.y);
}}
void main() {{
    float alpha;
    if (v_params.x < 0.5) {{
        alpha = clamp(v_params.y - length(v_local) + 0.5, 0.0, 1.0) * v_params.w;
    }} else if (v_params.x < 1.5) {{
        float w = v_params.y;
        float a = abs(v_local.y);
        float cov = w < 1.0 ? w * clamp(1.0 - a, 0.0, 1.0) : clamp(w * 0.5 + 0.5 - a, 0.0, 1.0);
        cov *= clamp(min(v_local.x, v_params.z - v_local.x) + 0.5, 0.0, 1.0);
        alpha = cov * v_params.w;
    }} else {{
        vec2 p = v_local / v_params.y;
        float d = 1.0;
{paw}        float o = clamp(0.5 - d * v_params.y, 0.0, 1.0) * v_params.w;
        // ореол под лапкой — как радиальный градиент процессорного пути
        float g = length(p) / {glow_r:.4};
        float halo = g < 0.45 ? mix(1.0, 0.35, g / 0.45) : mix(0.35, 0.0, clamp((g - 0.45) / 0.55, 0.0, 1.0));
        halo *= v_params.z * {glow_a:.4} * v_params.w;
        alpha = o + halo * (1.0 - o);
    }}
    alpha *= u_fade;
    gl_FragColor = vec4(alpha, alpha, alpha, alpha);
}}
"#,
        glow_r = GLOW_RADIUS,
        glow_a = GLOW_ALPHA,
    )
}

const NEBULA_VS: &str = r#"#version 100
attribute vec2 a_pos;
uniform vec2 u_view;
varying vec2 v_pos;
void main() {
    v_pos = a_pos;
    gl_Position = vec4(2.0 * a_pos.x / u_view.x - 1.0, 1.0 - 2.0 * a_pos.y / u_view.y, 0.0, 1.0);
}
"#;

// Три эллипса с радиальным градиентом (стопы 0 → a, 0.42 → 0.45a, 1 → 0), друг на друга
// «поверх», как у tiny-skia. Лёгкий шум в полшага яркости убирает ступеньки на тёмном
// градиенте с непрозрачностью в несколько процентов.
const NEBULA_FS: &str = r#"#version 100
precision highp float;
varying vec2 v_pos;
uniform vec4 u_shape[3];
uniform vec4 u_tone[3];
uniform float u_fade;
void main() {
    vec4 acc = vec4(0.0);
    for (int i = 0; i < 3; i++) {
        vec2 d = (v_pos - u_shape[i].xy) / u_shape[i].zw;
        float t = length(d);
        float a = u_tone[i].y;
        float k = t < 0.42 ? mix(a, a * 0.45, t / 0.42) : mix(a * 0.45, 0.0, clamp((t - 0.42) / 0.58, 0.0, 1.0));
        vec4 c = vec4(vec3(u_tone[i].x * k), k);
        acc = c + acc * (1.0 - c.a);
    }
    float noise = fract(sin(dot(v_pos, vec2(12.9898, 78.233))) * 43758.5453) - 0.5;
    acc = clamp(acc + vec4(vec3(noise / 255.0), 0.0) * step(0.001, acc.a), 0.0, 1.0);
    gl_FragColor = acc * u_fade;
}
"#;

const FLOATS_PER_VERTEX: usize = 8;

pub struct GpuBackground {
    gl: glow::Context,
    shapes: glow::Program,
    nebula: glow::Program,
    buffer: glow::Buffer,
    vao: Option<glow::VertexArray>,
    shapes_view: Option<glow::UniformLocation>,
    shapes_fade: Option<glow::UniformLocation>,
    nebula_view: Option<glow::UniformLocation>,
    nebula_fade: Option<glow::UniformLocation>,
    nebula_shape: Option<glow::UniformLocation>,
    nebula_tone: Option<glow::UniformLocation>,
    vertices: Vec<f32>,
    checked: bool,
}

/// Прямоугольник фона в пикселях кадра (x, y, ширина, высота).
#[derive(Clone, Copy, Debug)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl GpuBackground {
    /// Контекст OpenGL окна Slint (вызывать из уведомления об отрисовке).
    pub fn new(get_proc_address: &dyn Fn(&CStr) -> *const c_void) -> Result<GpuBackground, String> {
        // SAFETY: загрузчик функций текущего контекста OpenGL окна; вызов на его потоке
        let gl = unsafe { glow::Context::from_loader_function_cstr(|name| get_proc_address(name)) };
        unsafe {
            let shapes = program(&gl, SHAPES_VS, &shapes_fs(), &["a_pos", "a_local", "a_params"])?;
            let nebula = match program(&gl, NEBULA_VS, NEBULA_FS, &["a_pos"]) {
                Ok(p) => p,
                Err(e) => {
                    gl.delete_program(shapes);
                    return Err(e);
                }
            };
            let buffer = gl.create_buffer().map_err(|e| format!("buffer: {e}"))?;
            let vao = gl.create_vertex_array().ok();
            Ok(GpuBackground {
                shapes_view: gl.get_uniform_location(shapes, "u_view"),
                shapes_fade: gl.get_uniform_location(shapes, "u_fade"),
                nebula_view: gl.get_uniform_location(nebula, "u_view"),
                nebula_fade: gl.get_uniform_location(nebula, "u_fade"),
                nebula_shape: gl.get_uniform_location(nebula, "u_shape"),
                nebula_tone: gl.get_uniform_location(nebula, "u_tone"),
                gl,
                shapes,
                nebula,
                buffer,
                vao,
                vertices: Vec::with_capacity(4096),
                checked: false,
            })
        }
    }

    /// Рисует кадр в текущий кадровый буфер. `view` — размер кадра в пикселях, `area` —
    /// где лежит фон, `fade` — общая непрозрачность (проявление при запуске).
    /// Ошибка OpenGL после первого кадра — Err: дальше рисует процессор.
    pub fn draw(&mut self, frame: &Frame, view: (u32, u32), area: Area, fade: f32) -> Result<(), String> {
        if frame.size.0 <= 0.0 || frame.size.1 <= 0.0 || view.0 == 0 || view.1 == 0 {
            return Ok(());
        }
        let (sx, sy) = (area.w / frame.size.0, area.h / frame.size.1);
        let s = (sx + sy) / 2.0;
        let gl = &self.gl;
        // SAFETY: контекст окна текущий (уведомление BeforeRendering); состояние, которое
        // femtovg не выставляет сам в начале своей отрисовки, возвращается ниже
        unsafe {
            gl.viewport(0, 0, view.0 as i32, view.1 as i32);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::STENCIL_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.color_mask(true, true, true, true);
            if self.vao.is_some() {
                gl.bind_vertex_array(self.vao);
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));

            // Туманности: прямоугольник фона
            let quad = [area.x, area.y, area.x + area.w, area.y, area.x, area.y + area.h, area.x + area.w, area.y + area.h];
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&quad), glow::STREAM_DRAW);
            gl.use_program(Some(self.nebula));
            gl.uniform_2_f32(self.nebula_view.as_ref(), view.0 as f32, view.1 as f32);
            gl.uniform_1_f32(self.nebula_fade.as_ref(), fade);
            let mut shape = [0f32; 12];
            let mut tone = [0f32; 12];
            for (i, n) in frame.nebulas.iter().take(3).enumerate() {
                shape[i * 4..i * 4 + 4].copy_from_slice(&[area.x + n.cx * sx, area.y + n.cy * sy, (n.rx * sx).max(1.0), (n.ry * sy).max(1.0)]);
                tone[i * 4..i * 4 + 2].copy_from_slice(&[n.gray, n.alpha]);
            }
            for i in frame.nebulas.len().min(3)..3 {
                shape[i * 4 + 2] = 1.0;
                shape[i * 4 + 3] = 1.0;
            }
            gl.uniform_4_f32_slice(self.nebula_shape.as_ref(), &shape);
            gl.uniform_4_f32_slice(self.nebula_tone.as_ref(), &tone);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

            // Частицы, связи, следы
            self.vertices.clear();
            let map = |x: f32, y: f32| (area.x + x * sx, area.y + y * sy);
            for d in &frame.dots {
                let (x, y) = map(d.x, d.y);
                let r = d.r * s;
                push_dot(&mut self.vertices, x, y, r, d.opacity * dot_energy(r));
            }
            for l in &frame.links {
                let (a, b) = (map(l.x1, l.y1), map(l.x2, l.y2));
                push_segment(&mut self.vertices, a, b, LINK_WIDTH * s, l.opacity);
            }
            for p in &frame.paws {
                let (x, y) = map(p.x, p.y);
                push_paw(&mut self.vertices, x, y, p.size * s, p.angle, p.opacity, p.glow);
            }
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&self.vertices), glow::STREAM_DRAW);
            gl.use_program(Some(self.shapes));
            gl.uniform_2_f32(self.shapes_view.as_ref(), view.0 as f32, view.1 as f32);
            gl.uniform_1_f32(self.shapes_fade.as_ref(), fade);
            let stride = (FLOATS_PER_VERTEX * 4) as i32;
            gl.enable_vertex_attrib_array(1);
            gl.enable_vertex_attrib_array(2);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 8);
            gl.vertex_attrib_pointer_f32(2, 4, glow::FLOAT, false, stride, 16);
            gl.draw_arrays(glow::TRIANGLES, 0, (self.vertices.len() / FLOATS_PER_VERTEX) as i32);

            // Своё состояние не оставляем: femtovg ждёт свои массивы атрибутов и VAO
            gl.disable_vertex_attrib_array(0);
            gl.disable_vertex_attrib_array(1);
            gl.disable_vertex_attrib_array(2);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            if self.vao.is_some() {
                gl.bind_vertex_array(None);
            }
            gl.use_program(None);
            if !self.checked {
                self.checked = true;
                let error = gl.get_error();
                if error != glow::NO_ERROR {
                    return Err(format!("OpenGL error 0x{error:X}"));
                }
            }
        }
        Ok(())
    }
}

impl Drop for GpuBackground {
    fn drop(&mut self) {
        // SAFETY: объекты этого контекста; при уже разрушенном контексте вызовы безвредны
        unsafe {
            self.gl.delete_program(self.shapes);
            self.gl.delete_program(self.nebula);
            self.gl.delete_buffer(self.buffer);
            if let Some(vao) = self.vao {
                self.gl.delete_vertex_array(vao);
            }
        }
    }
}

/// Сглаживание по расстоянию до края даёт маленькому кругу больше «света», чем его
/// площадь (у точки радиусом 0.5 px — на треть). Поправка возвращает яркость к площади,
/// как у сглаживания tiny-skia.
fn dot_energy(r: f32) -> f32 {
    if r <= 0.0 {
        return 0.0;
    }
    let big = r + 0.5;
    let f = |d: f32| big * d * d / 2.0 - d * d * d / 3.0;
    let pi = std::f32::consts::PI;
    let energy = if big <= 1.0 { pi * big * big * big / 3.0 } else { pi * (big - 1.0) * (big - 1.0) + 2.0 * pi * (f(big) - f(big - 1.0)) };
    (pi * r * r / energy).min(1.0)
}

fn push_vertex(v: &mut Vec<f32>, pos: (f32, f32), local: (f32, f32), params: [f32; 4]) {
    v.extend_from_slice(&[pos.0, pos.1, local.0, local.1, params[0], params[1], params[2], params[3]]);
}

fn push_dot(v: &mut Vec<f32>, x: f32, y: f32, r: f32, alpha: f32) {
    if alpha <= 0.0 || r <= 0.0 {
        return;
    }
    let e = r + 1.0;
    let params = [0.0, r, 0.0, alpha];
    let corner = |dx: f32, dy: f32| ((x + dx, y + dy), (dx, dy));
    let quad = [corner(-e, -e), corner(e, -e), corner(-e, e), corner(e, -e), corner(e, e), corner(-e, e)];
    for (pos, local) in quad {
        push_vertex(v, pos, local, params);
    }
}

fn push_segment(v: &mut Vec<f32>, a: (f32, f32), b: (f32, f32), width: f32, alpha: f32) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt();
    if alpha <= 0.0 || len <= 0.0 || width <= 0.0 {
        return;
    }
    let (ux, uy) = (dx / len, dy / len);
    let (nx, ny) = (-uy, ux);
    let half = width.max(1.0) / 2.0 + 1.0;
    let params = [1.0, width, len, alpha];
    let corner = |along: f32, across: f32| ((a.0 + ux * along + nx * across, a.1 + uy * along + ny * across), (along, across));
    let quad = [corner(-1.0, -half), corner(len + 1.0, -half), corner(-1.0, half), corner(len + 1.0, -half), corner(len + 1.0, half), corner(-1.0, half)];
    for (pos, local) in quad {
        push_vertex(v, pos, local, params);
    }
}

/// След: квадрат вокруг центра, повёрнутый по курсу; локальные координаты — в px в
/// системе следа (пальцы вверх).
fn push_paw(v: &mut Vec<f32>, x: f32, y: f32, size: f32, angle: f32, alpha: f32, glow: f32) {
    if alpha <= 0.0 || size <= 0.0 {
        return;
    }
    // с ореолом квадрат шире: градиент доходит до GLOW_RADIUS
    let e = size * if glow > 0.0 { GLOW_RADIUS } else { 0.85 } + 1.0;
    let (sin, cos) = angle.sin_cos();
    let params = [2.0, size, glow, alpha];
    let corner = |lx: f32, ly: f32| ((x + lx * cos - ly * sin, y + lx * sin + ly * cos), (lx, ly));
    let quad = [corner(-e, -e), corner(e, -e), corner(-e, e), corner(e, -e), corner(e, e), corner(-e, e)];
    for (pos, local) in quad {
        push_vertex(v, pos, local, params);
    }
}

fn as_bytes(v: &[f32]) -> &[u8] {
    // SAFETY: f32 без выравнивания внутри — представление в байтах того же объёма памяти
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

/// Сборка программы; номера атрибутов — по порядку `attributes`.
unsafe fn program(gl: &glow::Context, vs: &str, fs: &str, attributes: &[&str]) -> Result<glow::Program, String> {
    let program = gl.create_program().map_err(|e| format!("program: {e}"))?;
    let mut shaders = Vec::new();
    for (kind, source) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
        let shader = gl.create_shader(kind).map_err(|e| format!("shader: {e}"))?;
        gl.shader_source(shader, source);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            for s in shaders {
                gl.delete_shader(s);
            }
            gl.delete_program(program);
            return Err(format!("shader compile: {}", log.trim()));
        }
        gl.attach_shader(program, shader);
        shaders.push(shader);
    }
    for (i, name) in attributes.iter().enumerate() {
        gl.bind_attrib_location(program, i as u32, name);
    }
    gl.link_program(program);
    let linked = gl.get_program_link_status(program);
    let log = if linked { String::new() } else { gl.get_program_info_log(program) };
    for s in shaders {
        gl.detach_shader(program, s);
        gl.delete_shader(s);
    }
    if !linked {
        gl.delete_program(program);
        return Err(format!("program link: {}", log.trim()));
    }
    Ok(program)
}
