#include "D3D12MemAlloc.h"

static const GUID PIECE = { 0x5c2e8e1b, 0x93f4, 0x4b0c, { 0xa6, 0xd1, 0x3e, 0x7f, 0x0b, 0x2a, 0x9c, 0x44 } };

struct Heaps {
    D3D12MA::Allocator* allocator;
    D3D12MA::Pool* pools[5];
    UINT64 block;
    BOOL split;
    bool tight_alignment;
};

static const UINT64 MEDIUM_MOST = 1ULL << 20;
static const UINT64 LARGE_MOST  = 4ULL << 20;
static const UINT64 XLARGE_MOST = 16ULL << 20;

static const D3D12_RESOURCE_FLAGS TIGHT_ALIGNMENT_FLAG = static_cast<D3D12_RESOURCE_FLAGS>(0x400);
static const D3D12_FEATURE FEATURE_TIGHT_ALIGNMENT = static_cast<D3D12_FEATURE>(54);
struct TightAlignmentFeature {
    UINT32 SupportTier;
};

static bool probe_tight_alignment(ID3D12Device* device, BOOL asked) {
    if (!asked) return false;
    TightAlignmentFeature feat = {};
    const HRESULT hr = device->CheckFeatureSupport(FEATURE_TIGHT_ALIGNMENT, &feat, sizeof(feat));
    return SUCCEEDED(hr) && feat.SupportTier >= 1;
}

static D3D12_HEAP_FLAGS holds(int target) {
    return target ? D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES : D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
}

extern "C" HRESULT leila_d3d12ma_create(ID3D12Device* device, IDXGIAdapter* adapter, UINT64 block, BOOL split,
                                          BOOL want_tight, Heaps** heaps) {
    *heaps = nullptr;
    D3D12MA::ALLOCATOR_DESC desc = {};
    desc.pDevice = device;
    desc.pAdapter = adapter;
    desc.Flags = D3D12MA::ALLOCATOR_FLAG_DEFAULT_POOLS_NOT_ZEROED;
    Heaps made = {};
    made.block = block;
    made.split = split ? TRUE : FALSE;
    made.tight_alignment = probe_tight_alignment(device, want_tight);
    const UINT64 tiny_block = split && block >= (16ULL << 20) ? (block / 4) : block;
    const UINT64 med_block  = split && block >= (16ULL << 20) ? (block / 2) : block;
    const UINT64 block_sizes[5] = { med_block, block, tiny_block, med_block, block };
    HRESULT hr = D3D12MA::CreateAllocator(&desc, &made.allocator);
    for (int i = 0; SUCCEEDED(hr) && i < (split ? 5 : 3); ++i) {
        D3D12MA::POOL_DESC pool = {};
        if (made.split) pool.Flags = D3D12MA_RECOMMENDED_POOL_FLAGS;
        pool.HeapProperties.Type = D3D12_HEAP_TYPE_DEFAULT;
        pool.HeapFlags = holds(i == 1) | D3D12MA_RECOMMENDED_HEAP_FLAGS;
        pool.BlockSize = block_sizes[i];
        hr = made.allocator->CreatePool(&pool, &made.pools[i]);
    }
    if (FAILED(hr)) {
        for (D3D12MA::Pool* pool : made.pools)
            if (pool) pool->Release();
        if (made.allocator) made.allocator->Release();
        return hr;
    }
    *heaps = new Heaps(made);
    return S_OK;
}

static const UINT64 SMALL_MOST = 128 << 10;

static D3D12_RESOURCE_ALLOCATION_INFO allocation_info(ID3D12Device* device, const D3D12_RESOURCE_DESC* desc) {
#if defined(_MSC_VER) || !defined(_WIN32)
    return device->GetResourceAllocationInfo(0, 1, desc);
#else
    D3D12_RESOURCE_ALLOCATION_INFO info;
    return *device->GetResourceAllocationInfo(&info, 0, 1, desc);
#endif
}

static bool on_4k(ID3D12Device* device, D3D12_RESOURCE_DESC* desc, D3D12_RESOURCE_ALLOCATION_INFO* whole) {
    if (whole->SizeInBytes > SMALL_MOST || desc->Alignment != 0 || desc->SampleDesc.Count != 1 ||
        desc->Layout != D3D12_TEXTURE_LAYOUT_UNKNOWN || desc->Dimension == D3D12_RESOURCE_DIMENSION_BUFFER ||
        (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)))
        return false;
    desc->Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
    const D3D12_RESOURCE_ALLOCATION_INFO on = allocation_info(device, desc);
    if (on.SizeInBytes != UINT64_MAX && on.Alignment == D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT &&
        on.SizeInBytes < whole->SizeInBytes) {
        *whole = on;
        return true;
    }
    desc->Alignment = 0;
    return false;
}

static bool on_tight(ID3D12Device* device, const D3D12_RESOURCE_DESC* asked, UINT64 block,
                     D3D12_RESOURCE_DESC* desc, D3D12_RESOURCE_ALLOCATION_INFO* best) {
    if (asked->Alignment != 0 || asked->SampleDesc.Count != 1 ||
        asked->Dimension == D3D12_RESOURCE_DIMENSION_BUFFER ||
        (asked->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET |
                         D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL |
                         D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER)) != 0 ||
        asked->Layout == D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE ||
        asked->Layout == D3D12_TEXTURE_LAYOUT_64KB_STANDARD_SWIZZLE)
        return false;
    D3D12_RESOURCE_DESC cand = *asked;
    cand.Alignment = 0;
    cand.Flags = static_cast<D3D12_RESOURCE_FLAGS>(cand.Flags | TIGHT_ALIGNMENT_FLAG);
    const D3D12_RESOURCE_ALLOCATION_INFO tight = allocation_info(device, &cand);
    if (tight.SizeInBytes != UINT64_MAX && tight.SizeInBytes > 0 && tight.SizeInBytes <= block &&
        (tight.SizeInBytes % 4) == 0 && tight.Alignment > 0 &&
        (tight.Alignment & (tight.Alignment - 1)) == 0 && tight.SizeInBytes < best->SizeInBytes) {
        *desc = cand;
        *best = tight;
        return true;
    }
    return false;
}

static HRESULT place(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                     const D3D12_RESOURCE_ALLOCATION_INFO* info, bool on_small, D3D12_RESOURCE_STATES state, BOOL grow,
                     ID3D12Resource** texture, UINT32* how) {
    *texture = nullptr;
    *how = 0;
    const int target = (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) != 0;
    D3D12MA::Allocation* piece = nullptr;
    HRESULT hr;
    const UINT64 committed_over =
        target || !heaps->split ? heaps->block : (heaps->block < XLARGE_MOST ? heaps->block : XLARGE_MOST);
    if (grow < 0 && info->SizeInBytes > committed_over) return E_OUTOFMEMORY;
    if (info->SizeInBytes > committed_over) {
        hr = E_OUTOFMEMORY;
        if (!grow && info->SizeInBytes <= heaps->block && !target) {
            D3D12MA::ALLOCATION_DESC in = {};
            in.CustomPool = heaps->pools[4];
            in.Flags = D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY | D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE;
            hr = heaps->allocator->AllocateMemory(&in, info, &piece);
        }
        if (FAILED(hr)) {
            D3D12MA::ALLOCATION_DESC own = {};
            own.HeapType = D3D12_HEAP_TYPE_DEFAULT;
            own.ExtraHeapFlags = holds(target);
            own.Flags = D3D12MA::ALLOCATION_FLAG_COMMITTED;
            hr = heaps->allocator->AllocateMemory(&own, info, &piece);
            *how = grow ? 2 : 3;
        }
    } else {
        int pool_idx;
        if (!heaps->split) {
            pool_idx = on_small ? 2 : target;
        } else if (target) {
            pool_idx = 1;
        } else if (on_small) {
            pool_idx = 2;
        } else if (info->SizeInBytes <= MEDIUM_MOST) {
            pool_idx = 0;
        } else if (info->SizeInBytes <= LARGE_MOST) {
            pool_idx = 3;
        } else {
            pool_idx = 4;
        }
        D3D12MA::ALLOCATION_DESC in = {};
        const D3D12MA::ALLOCATION_FLAGS strategy =
            heaps->split ? D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY : D3D12MA::ALLOCATION_FLAG_NONE;
        in.CustomPool = heaps->pools[pool_idx];
        in.Flags = strategy | (grow > 0 ? D3D12MA::ALLOCATION_FLAG_NONE : D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE);
        hr = heaps->allocator->AllocateMemory(&in, info, &piece);
        if (FAILED(hr) && !grow) {
            in.Flags = strategy;
            hr = heaps->allocator->AllocateMemory(&in, info, &piece);
            *how = 1;
        }
    }
    if (FAILED(hr)) return hr;
    hr = device->CreatePlacedResource(piece->GetHeap(), piece->GetOffset(), desc, state, nullptr, IID_PPV_ARGS(texture));
    if (SUCCEEDED(hr)) hr = (*texture)->SetPrivateDataInterface(PIECE, piece);
    piece->Release();
    if (FAILED(hr) && *texture) {
        (*texture)->Release();
        *texture = nullptr;
    }
    return hr;
}

extern "C" HRESULT leila_d3d12ma_texture(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* asked,
                                           D3D12_RESOURCE_STATES state, BOOL grow, ID3D12Resource** texture,
                                           UINT64* bytes, UINT32* how, UINT64* saved) {
    *texture = nullptr;
    *how = 0;
    *saved = 0;
    D3D12_RESOURCE_DESC desc = *asked;
    const D3D12_RESOURCE_ALLOCATION_INFO whole = allocation_info(device, &desc);
    if (whole.SizeInBytes == UINT64_MAX) return E_INVALIDARG;
    D3D12_RESOURCE_ALLOCATION_INFO info = whole;
    bool smaller = on_4k(device, &desc, &info);
    if (heaps->tight_alignment && on_tight(device, asked, heaps->block, &desc, &info)) {
        smaller = true;
    }
    if (smaller) {
        const bool use_small_pool = info.Alignment < 65536 && info.SizeInBytes <= (1ULL << 20);
        *bytes = info.SizeInBytes;
        if (SUCCEEDED(place(heaps, device, &desc, &info, use_small_pool, state, grow, texture, how))) {
            *how += 4;
            *saved = whole.SizeInBytes - info.SizeInBytes;
            return S_OK;
        }
        desc = *asked;
    }
    *bytes = whole.SizeInBytes;
    return place(heaps, device, &desc, &whole, false, state, grow, texture, how);
}

extern "C" BOOL leila_d3d12ma_tight_alignment(Heaps* heaps) {
    return (heaps && heaps->tight_alignment) ? 1 : 0;
}

extern "C" void leila_d3d12ma_bytes(Heaps* heaps, UINT64* all, UINT64* taken) {
    D3D12MA::Budget own = {};
    heaps->allocator->GetBudget(&own, nullptr);
    *all = own.Stats.BlockBytes;
    *taken = own.Stats.AllocationBytes;
}

extern "C" void leila_d3d12ma_blocks(Heaps* heaps, UINT64* count, UINT64* bytes, UINT64* spare) {
    *count = 0;
    *bytes = 0;
    *spare = 0;
    for (D3D12MA::Pool* pool : heaps->pools) {
        if (!pool) continue;
        D3D12MA::Statistics s = {};
        pool->GetStatistics(&s);
        *count += s.BlockCount;
        *bytes += s.BlockBytes;
        *spare += pool->GetEmptyBlockCount();
    }
}

extern "C" void leila_d3d12ma_pool_stats(Heaps* heaps, UINT32 index, UINT64* count, UINT64* bytes, UINT64* pieces) {
    *count = 0;
    *bytes = 0;
    *pieces = 0;
    if (index >= sizeof(heaps->pools) / sizeof(heaps->pools[0]) || !heaps->pools[index]) return;
    D3D12MA::Statistics s = {};
    heaps->pools[index]->GetStatistics(&s);
    *count = s.BlockCount;
    *bytes = s.BlockBytes;
    *pieces = s.AllocationCount;
}

extern "C" ID3D12Heap* leila_d3d12ma_heap_of(ID3D12Resource* texture) {
    IUnknown* held = nullptr;
    UINT size = sizeof(held);
    if (FAILED(texture->GetPrivateData(PIECE, &size, &held)) || !held) return nullptr;
    ID3D12Heap* heap = static_cast<D3D12MA::Allocation*>(held)->GetHeap();
    held->Release();
    return heap;
}

extern "C" ID3D12Heap* leila_d3d12ma_emptiest(Heaps* heaps, UINT64 floor, UINT64* used, UINT64* size, UINT64* elsewhere) {
    ID3D12Heap* best = nullptr;
    UINT64 most = 0;
    for (int i = 0; i < 5; ++i) {
        ID3D12Heap* heap = nullptr;
        UINT64 u = 0, s = 0, e = 0;
        if (i == 1 || !heaps->pools[i] || !heaps->pools[i]->FindEmptiestBlock(&heap, &u, &s, &e)) continue;
        if (u > s / 4 * 3 || e < u + floor) continue;
        if (!best || s - u > most) {
            best = heap;
            most = s - u;
            *used = u;
            *size = s;
            *elsewhere = e;
        }
    }
    return best;
}

extern "C" BOOL leila_d3d12ma_drain(Heaps* heaps, ID3D12Heap* heap) {
    bool found = false;
    for (D3D12MA::Pool* pool : heaps->pools) found |= pool && pool->SetDraining(heap, heap != nullptr);
    return found;
}

extern "C" UINT64 leila_d3d12ma_used(Heaps* heaps, ID3D12Heap* heap) {
    UINT64 used = 0;
    for (D3D12MA::Pool* pool : heaps->pools)
        if (pool) used += pool->GetBlockUsed(heap);
    return used;
}

extern "C" void leila_d3d12ma_destroy(Heaps* heaps) {
    if (!heaps) return;
    for (D3D12MA::Pool* pool : heaps->pools)
        if (pool) pool->Release();
    if (heaps->allocator) heaps->allocator->Release();
    delete heaps;
}

extern "C" void leila_d3d12ma_spares(Heaps* heaps, UINT64 count) {
    for (D3D12MA::Pool* pool : heaps->pools) pool->SetSpareBlocks(static_cast<size_t>(count));
}

extern "C" void leila_d3d12ma_release_aged(Heaps* heaps, UINT64 min_age_ms) {
    for (D3D12MA::Pool* pool : heaps->pools) pool->ReleaseAgedSpares(min_age_ms);
}
