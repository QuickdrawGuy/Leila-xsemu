cbuffer Constants : register(b0)
{
    uint2 size;
    uint2 full;
    float4 proj;
    float2 projw;
    uint flags;
    uint frame;
    float4 right;
    float4 up;
    float4 back;
    float4 moved;
    float4 prev0;
    float4 prev1;
    float4 prev2;
    float4 prev_proj;
    float2 mv_scale;
    uint2 pad;
};

Texture2D<float2> hit_in : register(t0);
Texture2D<float4> radiance_in : register(t1);
Texture2D<float4> normals_in : register(t2);
Texture2D<float> depth_in : register(t3);
Texture2D<uint> mask_in : register(t4);
Texture2D<float4> vectors_in : register(t5);
Texture2D<float4> colour_was : register(t6);
Texture2D<uint2> guide_was : register(t7);
Texture2D<float4> colour_in : register(t8);
Texture2D<uint2> guide_in : register(t9);

RWTexture2D<float4> colour_out : register(u0);
RWTexture2D<uint2> guide_out : register(u1);
RWTexture2D<float4> radiance_out : register(u2);

static const float MOST = 64512.0;
static const float FAR = 10000.0;
static const uint NO_RAY = 0x20000000u;
static const float KEEP = 15.0;

bool finite(float v) { return (asuint(v) & 0x7f800000u) != 0x7f800000u; }
bool finite3(float3 v) { return finite(v.x) && finite(v.y) && finite(v.z); }
float3 sane(float3 c) { return finite3(c) ? clamp(c, 0.0, MOST) : float3(0.0, 0.0, 0.0); }
float light(float3 c) { return dot(c, float3(0.2126, 0.7152, 0.0722)); }

float linear_depth(float d) { return (proj.w - d * projw.y) / (d * projw.x - proj.z); }

float3 oct24(uint p)
{
    float2 e = float2((float)(p & 0xfff), (float)((p >> 12) & 0xfff)) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    float l = dot(n, n);
    return l > 1e-12 ? n * rsqrt(l) : float3(0.0, 0.0, 1.0);
}

uint surface_at(uint2 at)
{
    float4 g = normals_in[at];
    uint4 b = (uint4)round(saturate((flags & 4u) != 0u ? float4(g.rgb, g.a) : float4(g.gba, 1.0 - g.r)) * 255.0);
    return b.x | (b.y << 8) | (b.z << 16) | (b.w << 24);
}

float alpha_of(uint s)
{
    float r = (float)(s >> 24) / 255.0;
    return max(r * r, 0.03);
}

float cone_of(uint s)
{
    float r = (float)(s >> 24) / 255.0;
    return (flags & 4u) != 0u ? r * r : max(r * r, 0.03);
}

float3 to_point(float2 uv, float z)
{
    float w = z * projw.x + projw.y;
    float3 v = float3((uv.x * 2.0 - 1.0) * w / proj.x, (1.0 - uv.y * 2.0) * w / proj.y, z);
    return v.x * right.xyz + v.y * up.xyz + v.z * back.xyz;
}

float3 point_was(float2 uv, float z)
{
    float w = z * prev_proj.z + prev_proj.w;
    float3 v = float3((uv.x * 2.0 - 1.0) * w / prev_proj.x, (1.0 - uv.y * 2.0) * w / prev_proj.y, z);
    return float3(dot(v, prev0.xyz), dot(v, prev1.xyz), dot(v, prev2.xyz)) - moved.xyz;
}

float3 seen_was(float3 p)
{
    p += moved.xyz;
    float3 v = p.x * prev0.xyz + p.y * prev1.xyz + p.z * prev2.xyz;
    float w = v.z * prev_proj.z + prev_proj.w;
    if (w <= 1e-4) {
        return float3(-1.0, -1.0, 0.0);
    }
    return float3(v.x * prev_proj.x / w * 0.5 + 0.5, 0.5 - v.y * prev_proj.y / w * 0.5, v.z);
}

uint2 full_at(uint2 id, uint mask)
{
    uint step = full.x > size.x ? 2u : 1u;
    uint2 inside = mask == 0xffffffffu || step == 1u ? uint2(0u, 0u) : uint2((mask >> 24) & 1u, (mask >> 25) & 1u);
    return min(id * step + inside, full - 1u);
}

#if PASS == 0
float4 history(float2 uv, float z, float3 n, float alpha)
{
    if (any(uv <= 0.0) || any(uv >= 1.0)) {
        return float4(0.0, 0.0, 0.0, -1.0);
    }
    float2 at = uv * float2(size) - 0.5;
    int2 base = (int2)floor(at);
    float2 f = at - float2(base);
    float4 sum = float4(0.0, 0.0, 0.0, 0.0);
    float weight = 0.0;
    [unroll]
    for (int k = 0; k < 4; k++) {
        int2 o = int2(k & 1, k >> 1);
        int2 p = base + o;
        if (any(p < 0) || any(p >= int2(size))) {
            continue;
        }
        uint2 g = guide_was[p];
        float zw = asfloat(g.x);
        float4 c = colour_was[p];
        float w = (o.x != 0 ? f.x : 1.0 - f.x) * (o.y != 0 ? f.y : 1.0 - f.y);
        bool same = zw < 0.0 && abs(zw - z) < 0.1 * abs(z) && dot(oct24(g.y), n) > 0.8 && abs(alpha_of(g.y) - alpha) < 0.1;
        float count = fmod(c.a, 32.0);
        if (same && count >= 1.0) {
            sum += float4(c.rgb, count) * w;
            weight += w;
        }
    }
    return weight > 0.05 ? sum / weight : float4(0.0, 0.0, 0.0, -1.0);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= size)) {
        return;
    }
    uint mask = mask_in[id.xy];
    if (mask == 0xffffffffu) {
        colour_out[id.xy] = float4(0.0, 0.0, 0.0, 0.0);
        guide_out[id.xy] = uint2(0u, 0u);
        return;
    }
    bool ray = (mask & NO_RAY) == 0u;
    uint2 at = full_at(id.xy, mask);
    float2 uv = (float2(at) + 0.5) / float2(full);
    float z = linear_depth(depth_in[at]);
    z = finite(z) ? clamp(z, -MOST, 0.0) : -MOST;
    uint surface = surface_at(at);
    float3 n = oct24(surface);
    float alpha = alpha_of(surface);

    float3 near[9];
    float sum = 0.0, count = 0.0, nearness = 0.0;
    uint k;
    [unroll]
    for (k = 0; k < 9; k++) {
        int2 p = clamp(int2(id.xy) + int2(int(k % 3) - 1, int(k / 3) - 1), 0, int2(size) - 1);
        near[k] = float3(-1.0, -1.0, -1.0);
        if ((mask_in[p] & NO_RAY) == 0u) {
            near[k] = sane(radiance_in[p].rgb);
            float d = hit_in[p].x;
            nearness += finite(d) && d > 0.0 ? 1.0 / clamp(d, 0.05, FAR) : 1.0 / FAR;
            sum += light(near[k]);
            count += 1.0;
        }
    }
    float3 own = ray ? near[4] : float3(0.0, 0.0, 0.0);
    float level = max(2.0 * sum / max(count, 1.0), 1e-5);
    float3 m1 = float3(0.0, 0.0, 0.0), m2 = float3(0.0, 0.0, 0.0);
    [unroll]
    for (k = 0; k < 9; k++) {
        if (near[k].x >= 0.0) {
            float3 c = near[k] / (level + light(near[k]));
            m1 += c;
            m2 += c * c;
        }
    }
    m1 /= max(count, 1.0);
    m2 /= max(count, 1.0);
    float3 spread = sqrt(max(m2 - m1 * m1, 0.0));

    float3 p = to_point(uv, z);
    float away = length(p);
    float3 eye = p / max(away, 1e-6);
    float inverse_hit = count > 0.0 ? nearness / count : 1.0 / FAR;
    float bend = 0.0, sides = 0.0;
    [unroll]
    for (k = 0; k < 2; k++) {
        int2 o = k == 0 ? int2(3, 0) : int2(0, 3);
        uint2 a = (uint2)clamp(int2(at) - o, 0, int2(full) - 1);
        uint2 b = (uint2)clamp(int2(at) + o, 0, int2(full) - 1);
        float za = linear_depth(depth_in[a]), zb = linear_depth(depth_in[b]);
        if (abs(za - z) < 0.03 * abs(z) && abs(zb - z) < 0.03 * abs(z)) {
            float3 dp = to_point((float2(b) + 0.5) / float2(full), zb) - to_point((float2(a) + 0.5) / float2(full), za);
            bend += dot(oct24(surface_at(b)) - oct24(surface_at(a)), dp) / max(dot(dp, dp), 1e-8);
            sides += 1.0;
        }
    }
    bend = sides > 0.0 ? bend / sides : 0.0;
    float seen = 1.0 / max(inverse_hit + 2.0 * bend, 1.0 / FAR);

    float4 kept = float4(0.0, 0.0, 0.0, -1.0);
    if ((flags & 1u) != 0u) {
        float3 alone = seen_was(p);
        float2 at_was = alone.xy;
        float zw = alone.z;
        float3 pw = p, nw = n;
        if ((flags & 2u) != 0u) {
            float2 mv = vectors_in[at].xy * mv_scale;
            if (finite(mv.x) && finite(mv.y)) {
                at_was = uv + mv;
            }
        }
        if (any(abs(at_was - alone.xy) * float2(size) > 0.75) && all(at_was > 0.0) && all(at_was < 1.0)) {
            uint2 g = guide_was[min((uint2)(at_was * float2(size)), size - 1u)];
            float there = asfloat(g.x);
            if (there < 0.0) {
                zw = there;
                nw = oct24(g.y);
                pw = point_was(at_was, zw);
            }
        }
        float2 inside = (float2(id.xy) + 0.5) / float2(size) - uv;
        float4 on_surface = history(at_was + inside, zw, nw, alpha);
        float3 h = p + reflect(eye, n) / inverse_hit;
        float3 image = h - 2.0 * dot(h - pw, nw) * nw;
        image = pw + (image - pw) * min(seen * inverse_hit, 4.0);
        float4 in_mirror = history(seen_was(image).xy + inside, zw, nw, alpha);
        kept = on_surface;
        if (in_mirror.a > 0.0) {
            float3 a = in_mirror.rgb / (level + light(in_mirror.rgb));
            float3 b = on_surface.rgb / (level + light(on_surface.rgb));
            if (on_surface.a <= 0.0 || alpha < 0.3 && dot(abs(a - m1), 1.0) <= dot(abs(b - m1), 1.0) * 1.25) {
                kept = in_mirror;
            }
        }
    }

    float cone = cone_of(surface);
    if (ray && cone <= 0.001) {
        kept.a = -1.0;
    }
    float3 result = own;
    float frames = ray ? 1.0 : 0.0;
    if (kept.a > 0.0) {
        float3 h = kept.rgb / (level + light(kept.rgb));
        frames = min(kept.a, KEEP);
        if (count >= 4.0) {
            float3 room = spread * (cone < 0.1 ? 2.0 : 1.25) + 0.02;
            float3 held = clamp(h, m1 - room, m1 + room);
            float off = max(max(abs(h.r - held.r) / room.r, abs(h.g - held.g) / room.g), abs(h.b - held.b) / room.b);
            frames = max(frames * saturate(1.0 - off * 0.5), 1.0);
            h = held;
        }
        if (ray) {
            frames += 1.0;
            h = lerp(h, own / (level + light(own)), 1.0 / frames);
        }
        h = max(h, 0.0);
        result = h * level / max(1.0 - light(h), 1e-3);
    } else if (!ray) {
        result = m1 * level / max(1.0 - light(m1), 1e-3);
    }
    float pixels = cone * seen / (seen + away) * float(size.y) * abs(proj.y) * 0.5;
    colour_out[id.xy] = float4(sane(result), min(floor(frames), 31.0) + 32.0 * floor(clamp(pixels * 2.0, 0.0, 62.0)));
    guide_out[id.xy] = uint2(asuint(min(z, -1e-6)), surface);
}
#else
static const float2 AROUND[8] = {
    float2(0.2500, 0.0000), float2(-0.3193, 0.2925), float2(0.0489, -0.5569), float2(0.4024, 0.5250),
    float2(-0.7387, -0.1306), float2(0.6991, -0.4450), float2(-0.2338, 0.8707), float2(-0.4458, -0.8592)
};

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= size) || (mask_in[id.xy] & NO_RAY) != 0u) {
        return;
    }
    float4 c = colour_in[id.xy];
    uint2 g = guide_in[id.xy];
    float frames = fmod(c.a, 32.0);
    float reach = floor(c.a / 32.0) * 0.5;
    float z = asfloat(g.x);
    float3 n = oct24(g.y);
    float alpha = alpha_of(g.y);
    if (cone_of(g.y) <= 0.001) {
        return;
    }
    float2 uv = (float2(id.xy) + 0.5) / float2(size);
    float3 p = to_point(uv, z);

    reach = clamp(reach * lerp(1.0, 0.5, saturate(frames / 8.0)), 0.0, 14.0);
    float wide = saturate(reach * 0.7);
    uint seed = (id.x * 1664525u + id.y * 1013904223u + frame * 69069u);
    seed = (seed ^ (seed >> 15)) * 2246822519u;
    float turn = float((seed >> 8) & 0xffffu) * (6.2831853 / 65536.0);
    float s, q;
    sincos(turn, s, q);

    float3 near[9];
    float weights[9];
    near[0] = c.rgb;
    weights[0] = max(frames, 1.0);
    float level = light(c.rgb) * weights[0], total = weights[0];
    uint k;
    [unroll]
    for (k = 0; k < 8; k++) {
        float2 o = float2(AROUND[k].x * q - AROUND[k].y * s, AROUND[k].x * s + AROUND[k].y * q) * reach;
        int2 t = int2(id.xy) + (int2)round(o + 0.35 * sign(o));
        near[k + 1] = float3(0.0, 0.0, 0.0);
        weights[k + 1] = 0.0;
        if (any(t < 0) || any(t >= int2(size))) {
            continue;
        }
        float4 ct = colour_in[t];
        uint2 gt = guide_in[t];
        float zt = asfloat(gt.x);
        float ft = fmod(ct.a, 32.0);
        if (zt >= 0.0 || ft < 1.0) {
            continue;
        }
        float3 pt = to_point((float2(t) + 0.5) / float2(size), zt);
        float apart = abs(dot(pt - p, n)) / (0.02 * abs(z) + 1e-4);
        float turned = max(1.0 - dot(oct24(gt.y), n), 0.0) / (alpha * alpha);
        float w = exp(-apart - turned) * saturate(1.0 - abs(alpha_of(gt.y) - alpha) * 10.0) * ft * wide;
        near[k + 1] = ct.rgb;
        weights[k + 1] = w;
        level += light(ct.rgb) * w;
        total += w;
    }
    level = max(2.0 * level / total, 1e-5);
    float3 sum = float3(0.0, 0.0, 0.0);
    [unroll]
    for (k = 0; k < 9; k++) {
        sum += near[k] / (level + light(near[k])) * weights[k];
    }
    sum /= total;
    float3 result = sum * level / max(1.0 - light(sum), 1e-3);
    if (finite3(result)) {
        radiance_out[id.xy] = float4(clamp(result, 0.0, MOST), 1.0);
    }
}
#endif
