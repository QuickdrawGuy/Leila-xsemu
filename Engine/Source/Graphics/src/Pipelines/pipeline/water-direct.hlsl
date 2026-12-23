cbuffer Arguments : register(b0) { uint4 args[3]; }
cbuffer Dimensions : register(b128,space1) { float4 dims[4096]; }
Buffer<uint> tiles : register(t65,space1);
Texture2D<uint> materials : register(t67,space1);
Buffer<uint> starts1 : register(t66,space1);
Buffer<uint> starts2 : register(t64,space1);
RWBuffer<uint> counts1 : register(u70,space1);
RWBuffer<uint> counts2 : register(u68,space1);
RWBuffer<uint> positions1 : register(u69,space1);
RWBuffer<uint> positions2 : register(u71,space1);
[numthreads(8,4,1)]
void main(uint3 group:SV_GroupID,uint3 lane:SV_GroupThreadID) {
    uint2 size = uint2(dims[args[2].w].xy);
    uint scale = size.x < dims[args[2].w+1].x ? 1u : 2u;
    uint idx = group.x + args[2].z;
    uint tile = idx / (2u * scale * scale);
    uint part = idx % (2u * scale * scale);
    uint packed = tiles[tile];
    uint2 p = uint2(packed & 65535u, packed>>16)
            + uint2((part%scale)*8u,(part/scale)*4u) + lane.xy;
    if (any(p>=size)) return;
    uint m = materials.Load(int3(p,0));
    if(m==65535u) return;
    bool second = (m & 32768u) != 0u;
    uint bin = second ? m & 16383u : m;
    if(bin>=8194u) return;
    uint before;
    uint coord = (p.y << 16) | p.x;
    if(second) {
        InterlockedAdd(counts2[bin],1u,before);
        positions2[starts2[bin]+before] = coord;
    } else {
        InterlockedAdd(counts1[bin],1u,before);
        positions1[starts1[bin]+before] = coord;
    }
}
