// Stub RayQuery for compiling RT replacement shaders into `no-rt/` variants
// on hosts without inline ray queries (DXR Tier 1.1, e.g. GTX 16-series).
// Every ray returns COMMITTED_NOTHING (miss) and Proceed() returns false,
// allowing DXC -O3 to dead-code-eliminate the entire BVH traversal, alpha-test
// candidate loop, hit shading, and RaytracingAccelerationStructure bindings
// while preserving all miss/clear output writes identically to the translator.
#pragma once
#ifdef LARP_NO_INLINE_RT
template<uint Flags>
struct LarpNoRtRayQuery
{
    void TraceRayInline(ByteAddressBuffer as, uint flags, uint mask, RayDesc ray) {}
    bool Proceed() { return false; }
    void Abort() {}
    void CommitNonOpaqueTriangleHit() {}
    uint CommittedStatus() { return 0u; }
    uint CandidateType() { return 0u; }
    float CommittedRayT() { return 0.0f; }
    float CandidateTriangleRayT() { return 0.0f; }
    float2 CommittedTriangleBarycentrics() { return float2(0.0f, 0.0f); }
    float2 CandidateTriangleBarycentrics() { return float2(0.0f, 0.0f); }
    bool CommittedTriangleFrontFace() { return false; }
    bool CandidateTriangleFrontFace() { return false; }
    uint CommittedInstanceID() { return 0u; }
    uint CandidateInstanceID() { return 0u; }
    uint CommittedInstanceIndex() { return 0u; }
    uint CandidateInstanceIndex() { return 0u; }
    uint CommittedInstanceContributionToHitGroupIndex() { return 0u; }
    uint CandidateInstanceContributionToHitGroupIndex() { return 0u; }
    uint CommittedGeometryIndex() { return 0u; }
    uint CandidateGeometryIndex() { return 0u; }
    uint CommittedPrimitiveIndex() { return 0u; }
    uint CandidatePrimitiveIndex() { return 0u; }
    float3 CommittedObjectRayOrigin() { return float3(0.0f, 0.0f, 0.0f); }
    float3 CommittedObjectRayDirection() { return float3(0.0f, 0.0f, 0.0f); }
    float3 CandidateObjectRayOrigin() { return float3(0.0f, 0.0f, 0.0f); }
    float3 CandidateObjectRayDirection() { return float3(0.0f, 0.0f, 0.0f); }
    float3x4 CommittedObjectToWorld3x4() { return (float3x4)0; }
    float3x4 CommittedWorldToObject3x4() { return (float3x4)0; }
    float3x4 CandidateObjectToWorld3x4() { return (float3x4)0; }
    float3x4 CandidateWorldToObject3x4() { return (float3x4)0; }
    float RayTMin() { return 0.0f; }
    uint RayFlags() { return Flags; }
    float3 WorldRayOrigin() { return float3(0.0f, 0.0f, 0.0f); }
    float3 WorldRayDirection() { return float3(0.0f, 0.0f, 0.0f); }
};
#define RayQuery LarpNoRtRayQuery
#endif
