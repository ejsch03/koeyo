#version 310 es
precision highp float;
precision highp int;
precision highp sampler2D;

// Cuts a hole with round corners: what's there is multiplied by the alpha that's drawn.

uniform vec2 size;
uniform float radius;

in vec2 corner;
out vec4 color;

void main() {
    vec2 from_middle = abs(corner - 0.5) * size;
    vec2 beyond = max(from_middle - (size / 2.0 - radius), 0.0);
    color = vec4(0.0, 0.0, 0.0, clamp(length(beyond) - radius + 0.5, 0.0, 1.0));
}
