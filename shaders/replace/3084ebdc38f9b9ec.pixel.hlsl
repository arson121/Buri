// 3084ebdc38f9b9ec, pixel: PS_CascadeShadows_texture (alpha-tested sun shadow cascade pass).
//
// Interface (matches unpromoted translation 1:1):
// - b0, space0: UserData (20 dwords): ud[4].y = udZero, ud[2].x = tabA, ud[2].y = tabB, ud[3].z = matOff
// - t252, space1: descriptor table slot lists
// - t253, space1: per-slot raw buffer view byte shifts
// - SamplerDescriptorHeap[67]
// - ISG1: SV_Position (reg 0), TEXCOORD0 (reg 1, xy), COLOR0 (reg 2, xyzw, .w used)
// - OSG1: none (depth-only shadow map)
//
// Optimizations vs translated DXIL (261 IR lines -> ~75 clean IR lines):
// - Replaces software live-quad WQM ballot + branch + duplicate discard with native SM6.6 discard.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[5];
};

ByteAddressBuffer t_tables : register(t252, space1);
ByteAddressBuffer t_shifts : register(t253, space1);

static const uint SHIFT_MAX_SLOT = 2097151u;
static const uint RAW_MAX_OFFSET = 2147483584u;

uint table_word_raw(uint table_base, uint tbl_off)
{
    return t_tables.Load(((table_base >> 5u) << 2u) + tbl_off);
}

ByteAddressBuffer open_raw_at(uint table_base, uint tbl_off, out uint base_off)
{
    uint w = table_word_raw(table_base, tbl_off);
    bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : t_shifts.Load(min(w, SHIFT_MAX_SLOT) << 2u);
    uint slot = min(hi ? HEAP_VIEW_SLOT : w, NULL_SLOT);
    return ResourceDescriptorHeap[slot];
}

uint raw_off(uint base_off, uint off)
{
    uint max_add = RAW_MAX_OFFSET - base_off;
    return base_off + min(off, max_add);
}

struct PSInput
{
    noperspective float4 pos   : SV_Position; // reg 0
    linear float2        uv    : TEXCOORD0;   // reg 1: xy
    linear float4        color : COLOR0;      // reg 2: xyzw (.w used)
};

void main(PSInput inp)
{
    const uint  udZero = ud[4].y;
    const uint4 ud2    = ud[2u + udZero];
    const uint4 ud3    = ud[3u + udZero];
    const uint  tabA   = ud2.x;
    const uint  tabB   = ud2.y;
    const uint  matOff = ud3.z;

    uint matBase;
    ByteAddressBuffer matBuf = open_raw_at(tabA, 232u, matBase);
    uint texSlot = matBuf.Load(raw_off(matBase, matOff));

    uint bufBBase;
    ByteAddressBuffer bufB = open_raw_at(tabB, 4u, bufBBase);
    float alphaScale = asfloat(bufB.Load(bufBBase));

    Texture2D<float4> albedoTex = ResourceDescriptorHeap[min(texSlot & 0x07ffffffu, TITLE_LIMIT)];
    SamplerState s67 = SamplerDescriptorHeap[67];
    float alpha = albedoTex.Sample(s67, inp.uv).w;

    uint cbABase;
    ByteAddressBuffer cbA = open_raw_at(tabA, 128u, cbABase);
    float alphaRef = asfloat(cbA.Load(cbABase + 16u));

    if (alphaRef > (inp.color.w * alphaScale * 2.0f * alpha))
    {
        discard;
    }
}
