cbuffer Constants : register(b0)
{
    uint2 size;
    uint2 full;
    float4 proj;
    float2 projw;
    uint flags;
    uint pad;
    float4 right;
    float4 up;
    float4 back;
    float4 position;
    float4 prev0;
    float4 prev1;
    float4 prev2;
    float4 prev3;
    float4 prev_proj;
    float2 mv_scale;
    uint2 pad2;
};

Texture2D<float2> hit_in : register(t0);
Texture2D<float4> radiance_in : register(t1);
Texture2D<float4> gbuffer1 : register(t2);
Texture2D<float4> gbuffer2 : register(t3);
Texture2D<float> depth_in : register(t4);
Texture2D<float4> denoised : register(t5);
Texture2D<float4> signal_in : register(t6);
Texture2D<float4> vectors_in : register(t7);

RWTexture2D<float4> signal_out : register(u0);
RWTexture2D<float> depth_out : register(u1);
RWTexture2D<float4> motion_out : register(u2);
RWTexture2D<float4> normals_out : register(u3);
RWTexture2D<float4> specular_out : register(u4);
RWTexture2D<float4> radiance_out : register(u5);

static const float MOST = 64512.0;

bool finite(float v) { return (asuint(v) & 0x7f800000u) != 0x7f800000u; }
float finite_or(float v, float other) { return finite(v) ? v : other; }

float3 sane(float3 c)
{
    return float3(clamp(finite_or(c.r, 0.0), 0.0, MOST), clamp(finite_or(c.g, 0.0), 0.0, MOST), clamp(finite_or(c.b, 0.0), 0.0, MOST));
}

float linear_depth(float d)
{
    return (proj.w - d * projw.y) / (d * projw.x - proj.z);
}

float3 oct24(float3 gba)
{
    uint3 b = (uint3)round(saturate(gba) * 255.0);
    uint p = b.x | (b.y << 8) | (b.z << 16);
    float2 e = float2((float)(p & 0xfff), (float)((p >> 12) & 0xfff)) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    float l = dot(n, n);
    return l > 1e-12 ? n * rsqrt(l) : float3(0.0, 0.0, 1.0);
}

float2 oct_encode(float3 n)
{
    n /= abs(n.x) + abs(n.y) + abs(n.z);
    float2 k = float2(n.x >= 0.0 ? 1.0 : -1.0, n.y >= 0.0 ? 1.0 : -1.0);
    float2 e = n.z < 0.0 ? (1.0 - abs(n.yx)) * k : n.xy;
    return e * 0.5 + 0.5;
}

float3 env_brdf(float3 f0, float alpha, float nov)
{
    nov = saturate(abs(nov));
    float4 x = float4(1.0, nov, nov * nov, nov * nov * nov);
    float4 y = float4(1.0, alpha, alpha * alpha, alpha * alpha * alpha);
    float2x2 m1 = float2x2(0.99044, -1.28514, 1.29678, -0.755907);
    float3x3 m2 = float3x3(1.0, 2.92338, 59.4188, 20.3225, -27.0302, 222.592, 121.563, 626.13, 316.627);
    float2x2 m3 = float2x2(0.0365463, 3.32707, 9.0632, -9.04756);
    float3x3 m4 = float3x3(1.0, 3.59685, -1.36772, 9.04401, -16.3174, 9.22949, 5.56589, 19.7886, -20.2123);
    float bias = dot(mul(m1, x.xy), y.xy) * rcp(dot(mul(m2, x.xyw), y.xyw));
    float scale = dot(mul(m3, x.xy), y.xy) * rcp(dot(mul(m4, x.xzw), y.xyw));
    bias *= saturate(f0.g * 50.0);
    return f0 * max(0.0, scale) + max(0.0, bias);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= size.x || id.y >= size.y) {
        return;
    }
#if PASS == 0
    float2 uv = (float2(id.xy) + 0.5) / float2(size);
    uint2 at = min(uint2(uv * float2(full)), full - 1);

    float distance = finite_or(hit_in[id.xy].x, 0.0);
    signal_out[id.xy] = float4(sane(radiance_in[id.xy].rgb), distance < 0.0 ? 10000.0 : min(distance, 10000.0));

    float z = linear_depth(depth_in[at]);
    z = clamp(finite_or(z, -MOST), -MOST, MOST);
    depth_out[id.xy] = z;

    float2 ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    float w = z * projw.x + projw.y;
    float3 v = float3(ndc.x * w / proj.x, ndc.y * w / proj.y, z);
    float3 world = v.x * right.xyz + v.y * up.xyz + v.z * back.xyz + position.xyz;

    float4 motion = float4(0.0, 0.0, 0.0, 0.0);
    if ((flags & 1u) != 0u) {
        float3 pv = world.x * prev0.xyz + world.y * prev1.xyz + world.z * prev2.xyz + prev3.xyz;
        float pw = pv.z * prev_proj.z + prev_proj.w;
        if (abs(pw) > 1e-6) {
            float2 pndc = float2(pv.x * prev_proj.x / pw, pv.y * prev_proj.y / pw);
            float2 puv = float2(pndc.x * 0.5 + 0.5, 0.5 - pndc.y * 0.5);
            motion = float4(puv - uv, pv.z - z, 0.0);
            motion = float4(finite_or(motion.x, 0.0), finite_or(motion.y, 0.0), clamp(finite_or(motion.z, 0.0), -MOST, MOST), 0.0);
        }
    }
    if ((flags & 2u) != 0u) {
        float2 mv = vectors_in[at].xy * mv_scale;
        motion.xy = float2(clamp(finite_or(mv.x, 0.0), -1.0, 1.0), clamp(finite_or(mv.y, 0.0), -1.0, 1.0));
    }
    motion_out[id.xy] = motion;

    float4 g1 = gbuffer1[at];
    float3 n = oct24(g1.gba);
    float roughness = saturate(1.0 - g1.r);
    normals_out[id.xy] = float4(oct_encode(n), roughness, 0.0);

    float3 s = saturate(gbuffer2[at].rgb);
    float3 x2 = s * s;
    float3 f0 = x2 * (2.0 - x2);
    float3 to_eye = position.xyz - world;
    float l = dot(to_eye, to_eye);
    float nov = l > 1e-12 ? dot(n, to_eye * rsqrt(l)) : 1.0;
    specular_out[id.xy] = float4(sqrt(saturate(env_brdf(f0, roughness * roughness, nov))), 1.0);
#else
    float3 d = denoised[id.xy].rgb;
    bool good = finite(d.r) && finite(d.g) && finite(d.b);
    radiance_out[id.xy] = float4(good ? sane(d) : signal_in[id.xy].rgb, 1.0);
#endif
}
