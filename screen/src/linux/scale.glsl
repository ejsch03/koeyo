#version 310 es
// Scales a picture along one axis: each pixel is a weighted sum of the texels around it
// (Catmull-Rom). The smaller the picture gets, the more of them, so no detail is skipped.
// (As ../scale.hlsl does.)

precision highp float;
precision highp int;

uniform highp sampler2D picture;
uniform int axis;    // 0: across, 1: down
uniform float scale; // texels per pixel, 1 or more
uniform int taps;    // how many texels are taken in
uniform int last;    // the picture's last texel along the axis

out vec4 color;

float weight(float from) {
    float t = abs(from);
    if (t < 1.0) {
        return (1.5 * t - 2.5) * t * t + 1.0;
    }
    if (t < 2.0) {
        return ((2.5 - 0.5 * t) * t - 4.0) * t + 2.0;
    }
    return 0.0;
}

void main() {
    ivec2 pixel = ivec2(gl_FragCoord.xy);
    int along = axis == 0 ? pixel.x : pixel.y;
    float center = (float(along) + 0.5) * scale - 0.5;
    int first = int(floor(center)) + 1 - taps / 2;
    vec4 sum = vec4(0.0);
    for (int i = 0; i < taps; i++) {
        int texel = clamp(first + i, 0, last);
        ivec2 spot = axis == 0 ? ivec2(texel, pixel.y) : ivec2(pixel.x, texel);
        float w = weight((center - float(first + i)) / scale);
        sum += w * vec4(texelFetch(picture, spot, 0).rgb, 1.0);
    }
    color = vec4(sum.rgb / sum.w, 1.0);
}
