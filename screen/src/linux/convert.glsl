#version 310 es
// Makes of a picture what encoders take: its brightness (Y), or its colors in half the size (U
// and V). As BT.601 has them, from 16 to 235 and 240.

precision highp float;
precision highp int;

uniform highp sampler2D picture;
uniform ivec2 seen;  // how much of it there is; what's beyond is black...
uniform ivec2 size;  // ...as far as this, and from there on, it's as at the edge
uniform bool colors;
uniform highp sampler2D pointer;
uniform ivec4 pointer_at; // where it is, and its size: nowhere if that's nothing

out vec4 value;

// With the pointer over it. (Its colors are as much less as it's see-through.)
vec3 with_pointer(ivec2 spot, vec3 color) {
    ivec2 inside = spot - pointer_at.xy;
    if (any(lessThan(inside, ivec2(0))) || any(greaterThanEqual(inside, pointer_at.zw))) {
        return color;
    }
    vec4 over = texelFetch(pointer, inside, 0);
    return over.rgb + color * (1.0 - over.a);
}

vec3 at(ivec2 spot) {
    spot = min(spot, size - 1);
    if (any(greaterThanEqual(spot, seen))) {
        return vec3(0.0);
    }
    return with_pointer(spot, texelFetch(picture, spot, 0).rgb);
}

void main() {
    ivec2 pixel = ivec2(gl_FragCoord.xy);
    if (!colors) {
        vec3 rgb = clamp(at(pixel), 0.0, 1.0);
        float y = dot(rgb, vec3(0.299, 0.587, 0.114));
        value = vec4((16.0 + 219.0 * y) / 255.0, 0.0, 0.0, 1.0);
        return;
    }
    // The left one of two pixels counts three times as much, as with NVENC: viewers take it to be
    // that way (see ../surface/video.hlsl).
    ivec2 spot = pixel * 2;
    vec3 left = at(spot) + at(spot + ivec2(0, 1));
    vec3 right = at(spot + ivec2(1, 0)) + at(spot + 1);
    vec3 rgb = clamp(left * 0.375 + right * 0.125, 0.0, 1.0);
    float u = dot(rgb, vec3(-0.299, -0.587, 0.886)) / 1.772;
    float v = dot(rgb, vec3(0.701, -0.587, -0.114)) / 1.402;
    value = vec4((128.0 + 224.0 * vec2(u, v)) / 255.0, 0.0, 1.0);
}
