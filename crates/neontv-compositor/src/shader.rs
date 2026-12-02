//! GLSL shader backgrounds (`theme.background.kind = "shader"`, or a theme
//! pack whose `[background] kind = "shader"`), on the GLES renderer.
//!
//! A shader is a GLSL ES 1.00 fragment shader with an ordinary `main()`
//! that sets `gl_FragColor`. NeonTV declares the inputs for it:
//!
//! | name | type | meaning |
//! |------|------|---------|
//! | `v_coords` | `vec2` | position in the background, 0–1, top-left origin |
//! | `u_resolution` | `vec2` | background size in pixels |
//! | `u_time` | `float` | seconds since the compositor started (0 when `theme.background.animate` is off) |
//! | `u_speed` | `float` | `theme.background.speed` |
//! | `u_pointer` | `vec2` | pointer position in pixels, top-left origin |
//! | `u_accent`, `u_background`, `u_text` | `vec4` | palette colours, RGBA 0–1 |
//!
//! The source is compiled when it changes on disk (checked once a second),
//! when the theme changes and on a new GPU context. Where it cannot run
//! (pixman, or a compile error, which is logged) the background image
//! (`theme.background.image`, or the pack's `[background] image`) shows
//! instead.

use crate::render::{self, OnScreen, Palette};
use crate::state::Neon;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::utils::{Relocate, RelocateRenderElement};
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::gles::{
    GlesPixelProgram, GlesRenderer, GlesTexture, Uniform, UniformName, UniformType,
};
use smithay::backend::renderer::{Color32F, ContextId, Renderer};
use smithay::output::Output;
use smithay::utils::Rectangle;
use std::path::PathBuf;
use std::time::SystemTime;

smithay::backend::renderer::element::render_elements! {
    /// The shell on GLES: the scene, plus a shader background under it.
    pub GlesShell<=GlesRenderer>;
    Shell=OnScreen<GlesRenderer>,
    Shader=RelocateRenderElement<PixelShaderElement>,
}

/// Uniform names, in declaration order.
const UNIFORMS: [(&str, UniformType, &str); 7] = [
    ("u_time", UniformType::_1f, "float"),
    ("u_resolution", UniformType::_2f, "vec2"),
    ("u_pointer", UniformType::_2f, "vec2"),
    ("u_speed", UniformType::_1f, "float"),
    ("u_accent", UniformType::_4f, "vec4"),
    ("u_background", UniformType::_4f, "vec4"),
    ("u_text", UniformType::_4f, "vec4"),
];

/// The source key a program was built from.
type Key = (PathBuf, Option<SystemTime>, ContextId<GlesTexture>, u64);

/// The compiled shader background.
#[derive(Default)]
pub struct ShaderBg {
    key: Option<Key>,
    program: Option<GlesPixelProgram>,
    element: Option<PixelShaderElement>,
    /// The last compile error, if the current source failed.
    pub error: Option<String>,
    /// The shader file in use, if any.
    pub path: Option<PathBuf>,
    checked_ms: f64,
}

impl std::fmt::Debug for ShaderBg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShaderBg")
            .field("path", &self.path)
            .field("active", &self.program.is_some())
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl ShaderBg {
    pub fn active(&self) -> bool {
        self.program.is_some()
    }

    /// `compositor.state.shader`: the shader the background asks for
    /// (`wanted`), whether it runs, and the last compile error.
    pub fn to_json(&self, wanted: Option<PathBuf>) -> serde_json::Value {
        serde_json::json!({"path": wanted, "active": self.active(), "error": self.error})
    }
}

/// Is `line` a declaration of one of NeonTV's inputs (which the wrapper
/// declares already)?
fn redeclares(line: &str) -> bool {
    let words: Vec<&str> = line.split(|c: char| c.is_whitespace() || c == ';').filter(|w| !w.is_empty()).collect();
    let names = |w: &str| UNIFORMS.iter().any(|(n, _, _)| *n == w) || ["v_coords", "alpha", "size"].contains(&w);
    match words.as_slice() {
        [q, ty, name] | [q, _, ty, name] if (*q == "uniform" || *q == "varying") && !ty.is_empty() => names(name),
        _ => false,
    }
}

/// Wrap a NeonTV shader for smithay's pixel-shader program: declare the
/// inputs, rename the author's `main`, and finish with an opaque colour.
pub fn wrap(src: &str) -> String {
    let mut out = String::from(
        "#ifdef GL_FRAGMENT_PRECISION_HIGH\nprecision highp float;\n#else\nprecision mediump float;\n#endif\n\
         uniform float alpha;\nuniform vec2 size;\n#if defined(DEBUG_FLAGS)\nuniform float tint;\n#endif\n\
         varying vec2 v_coords;\n",
    );
    for (name, _, ty) in UNIFORMS {
        out.push_str(&format!("uniform {ty} {name};\n"));
    }
    out.push_str("#define main neontv_shader_main\n#line 1\n");
    for line in src.lines() {
        let t = line.trim_start();
        // `#version` must come first, which the wrapper does; inputs are declared above.
        if t.starts_with("#version") || redeclares(t) {
            out.push_str("// (provided by NeonTV)\n");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str(
        "#undef main\nvoid main() {\n    neontv_shader_main();\n    gl_FragColor = vec4(gl_FragColor.rgb, 1.0) * alpha;\n\
         #if defined(DEBUG_FLAGS)\n    if (tint == 1.0) gl_FragColor = vec4(0.0, 0.2, 0.0, 0.2) + gl_FragColor * 0.8;\n#endif\n}\n",
    );
    out
}

/// (Re)compile when the shader, its file, the theme or the GPU context
/// changed. Returns whether a program is ready.
fn prepare(neon: &mut Neon, renderer: &mut GlesRenderer) -> bool {
    let now = neon.now();
    let path = neon.assets.shader_path();
    let ctx = renderer.context_id();
    let generation = neon.assets.generation();
    let sh = &mut neon.shader;
    let Some(path) = path else {
        if sh.key.is_some() || sh.path.is_some() {
            *sh = ShaderBg::default();
        }
        return false;
    };
    // Stat the file at most once a second.
    let same_source = sh.key.as_ref().is_some_and(|(p, _, c, g)| *p == path && *c == ctx && *g == generation);
    if same_source && now - sh.checked_ms < 1000.0 {
        return sh.program.is_some();
    }
    sh.checked_ms = now;
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let key = (path.clone(), mtime, ctx, generation);
    if sh.key.as_ref() == Some(&key) {
        return sh.program.is_some();
    }
    sh.key = Some(key);
    sh.path = Some(path.clone());
    sh.element = None;
    sh.program = None;
    let result = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display())).and_then(|src| {
        let names: Vec<UniformName<'static>> = UNIFORMS.iter().map(|(n, t, _)| UniformName::new(*n, *t)).collect();
        renderer
            .compile_custom_pixel_shader(wrap(&src), &names)
            .map_err(|e| format!("{}: {e} (the GLSL errors are in the compositor log)", path.display()))
    });
    match result {
        Ok(p) => {
            tracing::info!("shader background {}", path.display());
            sh.error = None;
            sh.program = Some(p);
            true
        }
        Err(e) => {
            tracing::warn!("shader background failed, showing the image instead: {e}");
            sh.error = Some(e);
            false
        }
    }
}

/// The shell for a GLES output: the scene, with the shader background
/// beneath it when one is configured and compiles.
pub fn shell(
    neon: &mut Neon,
    renderer: &mut GlesRenderer,
    output: &Output,
    cursor: bool,
) -> (Vec<GlesShell>, Color32F) {
    let active = prepare(neon, renderer);
    neon.visual.shader_bg = active;
    let (elements, clear) = render::scene_for(neon, renderer, output, cursor);
    let mut out: Vec<GlesShell> = elements.into_iter().map(GlesShell::Shell).collect();
    let Some(rect) = neon.visual.bg_rect.filter(|_| active) else { return (out, clear) };
    let Some(program) = neon.shader.program.clone() else { return (out, clear) };

    let scale = output.current_scale().fractional_scale();
    let (animate, speed) = neon.assets.background_motion();
    let pal = Palette::new(&neon.assets);
    let area = Rectangle::new(
        (rect.x.round() as i32, rect.y.round() as i32).into(),
        (rect.w.round() as i32, rect.h.round() as i32).into(),
    );
    let pointer = neon.pointer_location;
    let time = if animate { (neon.now() / 1000.0) as f32 } else { 0.0 };
    let uniforms = vec![
        Uniform::new("u_time", time),
        Uniform::new("u_resolution", [(rect.w * scale) as f32, (rect.h * scale) as f32]),
        Uniform::new("u_pointer", [((pointer.x - rect.x) * scale) as f32, ((pointer.y - rect.y) * scale) as f32]),
        Uniform::new("u_speed", speed as f32),
        Uniform::new("u_accent", pal.accent.to_f32()),
        Uniform::new("u_background", pal.background.to_f32()),
        Uniform::new("u_text", pal.text.to_f32()),
    ];
    let offset = render::view_offset(neon, output);
    let element = neon.shader.element.get_or_insert_with(|| {
        PixelShaderElement::new(program, area, Some(vec![area]), 1.0, uniforms.clone(), Kind::Unspecified)
    });
    element.resize(area, Some(vec![area]));
    element.update_uniforms(uniforms);
    out.push(GlesShell::Shader(RelocateRenderElement::from_element(element.clone(), offset, Relocate::Relative)));
    (out, clear)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping() {
        let src = "#version 100\nprecision mediump float;\nuniform float u_time;\nuniform  highp vec2 u_resolution ;\nuniform float mine;\nvarying vec2 v_coords;\nvoid main() {\n  gl_FragColor = vec4(v_coords, sin(u_time), 1.0);\n}\n";
        let w = wrap(src);
        assert!(!w.contains("#version"), "smithay adds #version itself");
        assert_eq!(w.matches("uniform float u_time;").count(), 1);
        assert_eq!(w.matches("u_resolution").count(), 1, "redeclaration dropped");
        assert!(w.contains("uniform float mine;"), "the author's own uniforms stay");
        assert_eq!(w.matches("varying vec2 v_coords;").count(), 1);
        assert!(w.contains("#define main neontv_shader_main"));
        assert!(w.trim_end().ends_with('}'));
        // Line numbers in compile errors match the author's file.
        let body = w.split("#line 1\n").nth(1).unwrap();
        assert_eq!(body.lines().nth(7).unwrap().trim(), "gl_FragColor = vec4(v_coords, sin(u_time), 1.0);");
        assert!(redeclares("uniform vec4 u_accent;"));
        assert!(!redeclares("uniform vec4 accent;"));
        assert!(!redeclares("float u_time = 1.0;"));
    }
}
