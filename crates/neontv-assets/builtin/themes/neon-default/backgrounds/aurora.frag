// NeonTV "aurora": a receding neon floor grid under slow aurora bands.
// Original art for the neon-default theme. Use it with
//   theme.background.kind = "shader"
//   theme.background.shader = "backgrounds/aurora.frag"
//
// Inputs (declared by NeonTV): v_coords (0-1, top-left origin),
// u_resolution, u_time, u_speed, u_pointer, u_accent, u_background, u_text.

float band(vec2 p, float offset, float t) {
    float y = 0.32 + 0.06 * sin(p.x * 3.1 + t * 0.7 + offset) + 0.03 * sin(p.x * 7.3 - t * 1.1 + offset * 2.0);
    return exp(-pow((p.y - y) * 14.0, 2.0));
}

void main() {
    vec2 uv = v_coords;
    float aspect = u_resolution.x / max(u_resolution.y, 1.0);
    float t = u_time * u_speed;
    vec3 base = u_background.rgb;
    vec3 accent = u_accent.rgb;
    vec3 cyan = vec3(0.0, 0.9, 1.0);

    // Sky: a dark gradient with two aurora bands.
    vec3 col = mix(base * 1.6, base * 0.6, uv.y);
    vec2 p = vec2(uv.x * aspect, uv.y);
    col += accent * 0.35 * band(p, 0.0, t);
    col += cyan * 0.22 * band(p + vec2(0.4, 0.05), 2.1, t * 0.8);

    // Floor: perspective grid below the horizon, scrolling towards the viewer.
    float horizon = 0.58;
    if (uv.y > horizon) {
        float d = (uv.y - horizon) / (1.0 - horizon);
        float z = 1.0 / max(d, 0.001);
        float px = 1.0 / max(u_resolution.y, 1.0);
        // Distance to the nearest line, in grid units, and a line half-width
        // of about 1.5 pixels at that depth.
        float gx = 0.5 - abs(fract((uv.x - 0.5) * aspect * z * 0.9) - 0.5);
        float gz = 0.5 - abs(fract(z * 0.6 - t * 0.35) - 0.5);
        float wx = 2.2 * px * z * 0.9;
        float wz = 1.5 * px * z * z * 0.6 / (1.0 - horizon);
        float line = max(1.0 - smoothstep(0.0, wx, gx), 1.0 - smoothstep(0.0, wz, gz));
        // Fade out where lines crowd together near the horizon.
        float fade = smoothstep(0.0, 0.3, d) * (1.0 - smoothstep(0.15, 0.5, max(wx, wz)));
        col += mix(accent, cyan, 0.35) * line * fade * 0.6;
    }

    // A soft glow where the horizon meets the grid, and around the pointer.
    col += accent * 0.25 * exp(-abs(uv.y - horizon) * 30.0);
    vec2 ptr = u_pointer / max(u_resolution, vec2(1.0));
    col += cyan * 0.08 * exp(-length((uv - ptr) * vec2(aspect, 1.0)) * 6.0);

    gl_FragColor = vec4(col, 1.0);
}
