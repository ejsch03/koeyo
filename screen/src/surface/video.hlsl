// Shows a decoded picture: scaled so that text stays sharp, as RGB. (As remdes does.)

Texture2D<float> luma : register(t0);
Texture2D<float2> chroma : register(t1);
SamplerState smooth : register(s0);

cbuffer Show : register(b0) {
    float4 red;     // what Y, U, V and 1 add to each
    float4 green;
    float4 blue;
    float2 size;    // the picture's, in texels
    float2 room;    // the texture's, which may be larger
    float2 reach;   // how many times as far as usual the filter reaches
    int taps;       // how many texels it takes in along an axis; none: each pixel is one
    float shift;    // how far U and V are from the middle of their texels
};

struct Corner {
    float4 position : SV_Position;
    float2 at : AT;
};

// One triangle that covers everything. (It must be clockwise.)
Corner cover(uint id : SV_VertexID) {
    float2 corner = float2(id >> 1, id & 1) * 2.0;
    Corner result;
    result.position = float4(corner * 2.0 - 1.0, 0.0, 1.0);
    result.at = float2(corner.x, 1.0 - corner.y);
    return result;
}

// Catmull-Rom, at two texels next to each other.
float2 weights(float center, float texel, float reach) {
    float2 t = abs(float2(center - texel, center - texel - 1.0)) / reach;
    float2 near = (1.5 * t - 2.5) * t * t + 1.0;
    float2 far = ((2.5 - 0.5 * t) * t - 4.0) * t + 2.0;
    return t < 1.0 ? near : t < 2.0 ? far : 0.0;
}

// A weighted sum of the texels around. (What GPUs do by themselves would blur text.) Shrinking
// takes in more of them, so that no detail is skipped.
float scaled(float2 at, int taps) {
    float2 center = at * size - 0.5;
    float2 first = floor(center) + 1.0 - float(taps / 2);
    float sum = 0.0;
    float2 total = 0.0;
    [loop] for (int i = 0; i < taps; i += 2) {
        float2 across = weights(center.x, first.x + float(i), reach.x);
        total.x += across.x + across.y;
        total.y = 0.0;
        [loop] for (int j = 0; j < taps; j += 2) {
            float2 corner = first + float2(i, j);
            float2 down = weights(center.y, corner.y, reach.y);
            total.y += down.x + down.y;
            // Four at once, counterclockwise from the bottom left.
            float2 inside = clamp(corner, 0.0, size - 2.0);
            float4 quad = luma.Gather(smooth, (inside + 1.0) / room);
            sum += dot(quad, across.xyyx * down.yyxx);
        }
    }
    return sum / (total.x * total.y);
}

float4 show(Corner corner) : SV_Target {
    float y = taps == 0
        ? luma.Load(int3(min(corner.at * size, size - 1.0), 0))
        : taps == 4 ? scaled(corner.at, 4) : scaled(corner.at, taps);
    // U and V are half as large.
    float2 spot = clamp(corner.at * size / 2.0 + float2(shift, 0.0), 0.5, size / 2.0 - 0.5);
    float2 uv = chroma.SampleLevel(smooth, spot / (room / 2.0), 0.0);
    float4 yuv = float4(y, uv, 1.0);
    return float4(saturate(float3(dot(red, yuv), dot(green, yuv), dot(blue, yuv))), 1.0);
}
