// Shared No-RT Lighting helpers for 2dc364df5d3278b8.compute.hlsl and 940c2635dc1312f4.compute.hlsl.
// Keeps opaque and SSS/character tile passes bit-identical on non-SSS pixels (zero 16x16 tile seams)
// and completely inert on hardware-RT builds (only included under NO_RT_LIGHTING).
#ifndef NO_RT_LIGHTING_HLSLI
#define NO_RT_LIGHTING_HLSLI

static const float3 NO_RT_LUMA_W = float3(0.2126f, 0.7152f, 0.0722f);

float3 no_rt_sanitize_rgb(float3 c)
{
    bool3 bad = isnan(c) | isinf(c) | (c < 0.0f);
    return select(bad, 0.0f, min(c, 65000.0f));
}

// Jimenez analytical Multi-Bounce Ambient Occlusion: preserves deep grounded contact crevices
// while restoring natural warm/colored inter-reflection in mid-cavities.
float3 no_rt_multibounce_ao(float ao, float3 albedo)
{
    float  a = saturate(ao);
    float3 r = clamp(albedo, 0.0f, 0.85f);
    return a / max(1.0f - r * (1.0f - a), 0.12f);
}

// Exposure-normalized interior GI shading:
// Uses envSkyLuma * expCurY (stops darker than outdoor sky) so:
// - Dark windowless daytime clubs (~6-9 stops darker) stay moody so direct neon/spotlights pop
//   instead of getting amplified into flat gray fog by 100x camera auto-exposure.
// - Bright daytime windowed apartments (~2-4 stops) keep airy, natural bounce & window fill.
// - Nighttime interiors stay softly readable (monotonic low-end slope) instead of crushing black.
// - Doorway crossings are 100% pan-invariant (driven smoothly by the game's own auto-exposure).
float3 no_rt_shade_interior_diffuse(
    float3 diffIrr,
    float3 dcWorld,
    float3 N,
    float3 bentUnit,
    float  aoRaw,
    float  overheadVis,
    float  envSkyLuma,
    float  expCurY,
    float3 sssAlbedo,
    bool   useSssAlbedo,
    out float outDeepClubT,
    out float outCMax)
{
    // Preserve soft ceiling readability (N.z < 0) via L0 isotropic floor-bounce floor.
    float3 baseIrr = max(diffIrr, dcWorld * 0.28f);

    // Strip leaked blue outdoor-sky chroma from no-RT indoor ScreenProbes so unlit interior
    // walls/stairwells never glow cold cyan-blue; preserve warm architectural room bounce.
    float  baseLuma    = dot(baseIrr, NO_RT_LUMA_W);
    float3 warmNeutral = baseLuma * float3(1.08f, 0.96f, 0.82f);
    baseIrr            = lerp(baseIrr, warmNeutral, 0.85f);

    float  nightT       = 1.0f - smoothstep(0.008f, 0.09f, envSkyLuma);
    float  stopsDarker  = log2(max(envSkyLuma * max(expCurY, 1e-4f), 1.0f));
    float  deepClubT    = smoothstep(3.4f, 6.0f, stopsDarker) * (1.0f - nightT);
    // When standing outdoors in bright sun (low exposure -> stopsDarker <= 1.4) looking into
    // an open doorway or storefront, lift indoor bounce smoothly so doorways show shaded
    // interior depth instead of a pitch-black void; once indoors (stopsDarker >= 3.0), drop
    // the fake uniform floor very low so windowless unlit rooms stay genuinely dark while
    // Real Indoor SSGI supplies true directional light from windows, doors, and lamps.
    float  outdoorViewT = (1.0f - smoothstep(1.4f, 3.0f, stopsDarker)) * (1.0f - nightT);
    float  indoorDay    = lerp(0.00010f, 0.000025f, deepClubT);
    float  dayScale     = lerp(indoorDay, 0.036f, outdoorViewT);
    float  inScale      = lerp(dayScale, 0.0010f, nightT);

    // Strong overhead-to-underside bounce falloff (lit desk/shoulders vs deep undersides).
    float  upBounce    = lerp(0.28f, 1.15f, saturate(0.5f + 0.5f * N.z));

    // Deep grounded Jimenez Multi-Bounce AO (0.14 floor + 1.35 shaping -> rich grounded crevices
    // under desks, chairs, couches, and wall corners).
    float  aoShaped    = pow(max(saturate(aoRaw), 1e-4f), 1.35f);
    float  aoIn        = lerp(0.14f, 1.00f, aoShaped);
    float3 mbRho       = useSssAlbedo ? clamp(sssAlbedo, 0.18f, 0.82f) : float3(0.42f, 0.36f, 0.31f);
    float3 aoRgb       = no_rt_multibounce_ao(aoIn, mbRho);

    // Subtle window/doorway directional fill on vertical walls with open horizontal bent-normal.
    float  horizOpen   = (1.0f - abs(bentUnit.z)) * saturate(aoRaw);
    float  winFill     = smoothstep(0.45f, 0.92f, horizOpen) * (1.0f - abs(N.z)) * lerp(0.35f, 1.0f, overheadVis);
    float3 warmTint    = float3(1.04f, 0.96f, 0.87f);
    float3 coolTint    = float3(0.95f, 0.99f, 1.04f);
    float3 inTint      = lerp(warmTint, coolTint, winFill * 0.25f * (1.0f - deepClubT * 0.70f));
    float  winLift     = 1.0f + winFill * 0.28f * (1.0f - deepClubT);

    float3 lit = baseIrr * (inScale * upBounce * winLift) * (aoRgb * inTint);

    // Soft display-space ceiling far below auto-exposure's max EV clamp so rooms with zero
    // light sources stay genuinely dark (direct lights + Real Indoor SSGI are untouched).
    float  cMax     = lerp(lerp(0.00055f, 0.00014f, deepClubT), 0.14f, outdoorViewT);
    float  dispLuma = dot(max(lit * expCurY, 0.0f), NO_RT_LUMA_W);
    if (dispLuma > 1e-5f)
    {
        lit *= (cMax / (cMax + dispLuma));
    }

    outDeepClubT = deepClubT;
    outCMax      = cMax;
    return lit;
}

// Keep distant indoor ambientTint under the same display-space ceiling so far hallways don't glow.
float3 no_rt_clamp_interior_ambient(float3 ambientTint, float distFade, float expCurY, float cMax)
{
    float3 amb = ambientTint * distFade;
    float  ambDispL = dot(max(amb * expCurY, 0.0f), NO_RT_LUMA_W);
    float  ambCap   = cMax * 0.25f;
    float  ambScale = (ambDispL > 1e-5f) ? (ambCap / (ambCap + ambDispL)) : 1.0f;
    return amb * ambScale;
}

// RTGI-grade outdoor diffuse shading:
// - Hoisted skyMapTex overhead occlusion darkens bridges, overpasses, porches, and canopies.
// - Golden-hour sun-elevation detection enriches warm sun-side vs cool sky-side bounce.
// - Jimenez Multi-Bounce AO grounds cars, wheel wells, and building corners.
// - Optional SSS/skin/foliage enhancements strictly gated on useSssAlbedo (zero tile seams).
float3 no_rt_shade_outdoor_diffuse(
    float3 diffIrr,
    float3 shDir,
    float3 N,
    float3 viewDir,
    float3 domDir,
    float  domStr,
    float  aoRaw,
    float  overheadVis,
    float3 hfTint,
    float3 envSkyRaw,
    float  envSkyLuma,
    float3 sssAlbedo,
    bool   useSssAlbedo,
    bool   isSkin,
    bool   isOutdoorFoliage)
{
    float3 todSky  = (envSkyLuma > 1e-4f) ? clamp(envSkyRaw / envSkyLuma, 0.65f, 1.48f) : float3(0.94f, 1.01f, 1.10f);
    float  nightT  = 1.0f - smoothstep(0.015f, 0.22f, envSkyLuma);
    float  goldenT = (1.0f - smoothstep(0.12f, 0.52f, saturate(domDir.z))) * (1.0f - nightT);

    // Macro overhead sky occlusion (bridges, overpasses, awnings, tree canopies).
    // Natural sky-lit outdoor shadow depth & balanced diffuse-to-specular ratio on
    // shaded walls, trees, and vertical car panels (avoiding crushed shadows or
    // washed-out car paint) while keeping overhangs and nights grounded.
    float  skyOcc  = lerp(lerp(0.42f, 0.36f, nightT), 1.00f, overheadVis);
    float  wallOcc = lerp(lerp(0.58f, 0.54f, nightT), 1.00f, overheadVis);
    float  gndOcc  = lerp(lerp(0.52f, 0.50f, nightT), 1.00f, overheadVis);

    float  upSky   = smoothstep(0.0f, 0.85f, shDir.z);
    float  dnGnd   = smoothstep(0.0f, 0.75f, -shDir.z) * (isSkin ? 0.72f : 1.0f);

    float3 gndRgb  = float3(0.60f, 0.57f, 0.52f) * lerp(1.0f, saturate(hfTint * 1.12f), 0.42f);
    gndRgb        *= lerp(1.0f, 0.74f, nightT) * gndOcc;
    float3 wallRgb = lerp(float3(0.76f, 0.76f, 0.77f), todSky * 0.84f, 0.24f) * lerp(1.0f, 0.92f, nightT) * wallOcc;
    float3 skyRgb  = lerp(float3(0.84f, 0.90f, 0.98f), todSky * 0.94f, 0.58f) * lerp(1.0f, 0.96f, nightT) * skyOcc;
    float3 hemiRgb = lerp(lerp(wallRgb, skyRgb, upSky), gndRgb, dnGnd);

    float  sunSide = saturate(0.5f + 0.5f * dot(shDir, domDir));
    float3 warmSun = lerp(float3(1.05f, 1.00f, 0.93f), float3(1.14f, 0.98f, 0.82f), goldenT);
    float3 coolSky = lerp(float3(0.92f, 0.97f, 1.07f), float3(0.84f, 0.93f, 1.14f), goldenT);
    float3 dirTint = lerp(1.0f, lerp(coolSky, warmSun, sunSide), domStr * 0.68f);

    float  aoOut   = lerp(lerp(0.26f, 0.22f, nightT), 1.00f, saturate(aoRaw));
    float3 mbRho   = useSssAlbedo
        ? clamp(sssAlbedo, 0.18f, 0.82f)
        : lerp(float3(0.50f, 0.48f, 0.44f), saturate(hfTint), 0.40f);
    float3 aoRgb   = no_rt_multibounce_ao(aoOut, mbRho);

    float3 result  = diffIrr * (hemiRgb * dirTint * aoRgb);

    if (useSssAlbedo)
    {
        if (isSkin)
        {
            float term = 1.0f - abs(dot(N, domDir));
            result *= 1.0f + float3(0.09f, 0.045f, 0.02f) * (term * term * (0.4f + 0.6f * domStr));
        }
        else if (isOutdoorFoliage)
        {
            float backLit = pow(saturate(dot(viewDir, domDir)), 3.0f) * overheadVis * domStr;
            result += diffIrr * (sssAlbedo * (0.24f * backLit));
        }
    }
    return result;
}

// Directional outdoor specular color/glint hint synthesized from true gbufSpecNormTex
// (Nwet / Ncoat / specRough0) + hoisted skyMapTex (overheadVis) + L1 dominant sun vector.
// Returns a normalized [0.35..2.5] directional tint for 34fb51b8's full-res specular pass
// (checkerboard-safe: 34fb51b8 falls back cleanly on any checkerboard-skipped pixel).
float3 no_rt_eval_specular_ibl(
    bool   isInterior,
    float3 specN,
    float  specRough,
    float3 viewDir,
    float  bentLen,
    float3 diffIrrFinal,
    float3 diffBaseWorld,
    float3 specShWorld,
    float3 domDir,
    float  domStr,
    float3 envSkyRaw,
    float  overheadVis,
    float3 hfTint,
    float  expCurY,
    float  deepClubT,
    float  inCMax)
{
    if (isInterior)
    {
        return float3(0.95f, 0.89f, 0.82f) * lerp(1.0f, 0.72f, deepClubT);
    }

    float  r         = saturate(specRough);
    float  gloss     = 1.0f - r;
    float  gloss2    = gloss * gloss;
    float3 R         = reflect(viewDir, specN);

    float  skyLuma   = dot(max(envSkyRaw, 0.0f), NO_RT_LUMA_W);
    float3 skyChroma = (skyLuma > 1e-4f) ? clamp(envSkyRaw / skyLuma, 0.62f, 1.58f) : float3(0.92f, 1.02f, 1.16f);

    float  baseLuma  = max(dot(max(diffBaseWorld, 0.0f), NO_RT_LUMA_W), 1e-4f);
    float3 specRatio = clamp(specShWorld / baseLuma, 0.40f, 2.20f);

    float  rDotDom   = saturate(dot(R, domDir));
    float  sunGlint  = (rDotDom > 1e-4f)
        ? (pow(rDotDom, lerp(10.0f, 72.0f, gloss2)) * (gloss2 * domStr * overheadVis) * 0.78f)
        : 0.0f;

    float3 dirRefl   = lerp(skyChroma, specRatio, 0.55f) * lerp(0.42f, 1.00f, overheadVis);
    return no_rt_sanitize_rgb(dirRefl + skyChroma * sunGlint);
}

#endif // NO_RT_LIGHTING_HLSLI
