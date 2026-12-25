#version 310 es
precision highp float;
precision highp int;
precision highp sampler2D;

// Shows a decoded picture: scaled so that text stays sharp, as RGB. (As ../../surface/video.hlsl
// does.)

uniform sampler2D luma;
uniform sampler2D chroma;

uniform vec4 rgb[3];    // what Y, U, V and 1 add to red, green and blue
uniform vec2 size;      // the picture's, in texels
uniform vec2 room;      // the texture's, which may be larger
uniform vec2 reach;     // how many times as far as usual the filter reaches
uniform int taps;       // how many texels it takes in along an axis; none: each pixel is one
uniform float shift;    // how far U and V are from the middle of their texels
uniform bool upright;   // the picture's top is where OpenGL has it, not where others do

in vec2 corner;
out vec4 color;

// Catmull-Rom, at two texels next to each other.
vec2 weights(float center, float texel, float reach) {
    vec2 t = abs(vec2(center - texel, center - texel - 1.0)) / reach;
    vec2 near = (1.5 * t - 2.5) * t * t + 1.0;
    vec2 far = ((2.5 - 0.5 * t) * t - 4.0) * t + 2.0;
    return mix(mix(far, near, lessThan(t, vec2(1.0))), vec2(0.0), greaterThanEqual(t, vec2(2.0)));
}

// A weighted sum of the texels around. (What GPUs do by themselves would blur text.) Shrinking
// takes in more of them, so that no detail is skipped.
float scaled(vec2 at) {
    vec2 center = at * size - 0.5;
    vec2 first = floor(center) + 1.0 - float(taps / 2);
    float sum = 0.0;
    vec2 total = vec2(0.0);
    for (int i = 0; i < taps; i += 2) {
        vec2 across = weights(center.x, first.x + float(i), reach.x);
        total.x += across.x + across.y;
        total.y = 0.0;
        for (int j = 0; j < taps; j += 2) {
            vec2 texel = first + vec2(i, j);
            vec2 down = weights(center.y, texel.y, reach.y);
            total.y += down.x + down.y;
            // Four at once, counterclockwise from the lower left.
            vec2 inside = clamp(texel, vec2(0.0), size - 2.0);
            vec4 quad = textureGather(luma, (inside + 1.0) / room);
            sum += dot(quad, across.xyyx * down.yyxx);
        }
    }
    return sum / (total.x * total.y);
}

void main() {
    vec2 at = upright ? corner : vec2(corner.x, 1.0 - corner.y);
    float y = taps == 0
        ? texelFetch(luma, ivec2(min(at * size, size - 1.0)), 0).r
        : scaled(at);
    // U and V are half as large.
    vec2 spot = clamp(at * size / 2.0 + vec2(shift, 0.0), vec2(0.5), size / 2.0 - 0.5);
    vec4 yuv = vec4(y, texture(chroma, spot / (room / 2.0)).rg, 1.0);
    vec3 shown = vec3(dot(rgb[0], yuv), dot(rgb[1], yuv), dot(rgb[2], yuv));
    color = vec4(clamp(shown, 0.0, 1.0), 1.0);
}
