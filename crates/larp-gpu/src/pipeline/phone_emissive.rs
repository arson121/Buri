//! Scoped daylight emissive boost for the in-game phone screen pipeline only.
//!
//! Adapted from `CheatoOfficial/pascalvodka` v0.9.3 (`bfea86d1` + `fb54e4a2`):
//! The phone screen is drawn by `(mesh 5cbcffe7dfa18da4, pixel 909d7b7af414d9e0)`.
//! Stock `909d7b7af414d9e0` (`PS_DeferredTextured`) scales emissive by `1/L`,
//! where `L` is auto-exposure lux (`ComputeLuxCompressionInfoSmooth`, capped at
//! 256 at noon), leaving the phone readable at night (`L ~ 10`) and ~1000x
//! darker / pitch-black in daylight (`L = 256`).
//!
//! The cloned program computes max(1/L, L^2 / 65536). The shader emitter
//! recognizes its exact patched code and blends this response with the original
//! 1/L using the projected screen shape, size and ambient light. Keep the
//! fingerprint and both instruction offsets in lower.rs in sync with PATCHES.

use larp_shader::dxbc::{Container, FourCC};

pub(crate) const PHONE_MESH_HASH: &str = "5cbcffe7dfa18da4";
pub(crate) const PHONE_PIXEL_HASH: &str = "909d7b7af414d9e0";

const TARGET_CODE_LEN: usize = 7040;
const TARGET_CODE_FNV: u64 = 0x9d88_3fda_e7bb_eed0;

const XDAT_OFFSET: usize = 0x18;
const MAX_XDAT_ENTRIES: usize = 64;
const KIND_NATIVE: u32 = 0x0d;
const XBCH_VERSION: u32 = 3;
const XBCH_HEADER: usize = 0x18;
const FSSM_VERSION: u32 = 0x101;
const FSSM_HEADER: usize = 0x10;
const PS_SLOT_OFFSET: usize = 0x30;
const ABSENT: u64 = 0xDEAD_BEEF_DEAD_BEEF;
const S_NOP: u32 = 0xBF80_0000;

struct Patch {
    from: usize,
    to: usize,
    words: &'static [u32],
}

/// Exact `max(1/L, L^2 / 65536)` (`s6 + s6 - 0x4780_0000`) GFX10 patches for
/// `909d7b7af414d9e0` (len 7040, FNV 0x9d88_3fda_e7bb_eed0).
/// Stays 100% stock `1/L` indoors up to `L = 40.3`, calm (`0.0625..0.25`) on
/// mall TVs/ATMs (`L = 64..128`), and reaches `1.00` at noon outdoors (`L = 256`).
const PATCHES: &[Patch] = &[
    Patch {
        from: 0x1638,
        to: 0x166c,
        words: &[
            0xF424_019C, // s_buffer_load_dwordx2 s[6:7], s[56:59], 0x0: L, 1/L
            0xFA00_0000,
            0x7E38_0284, // v_mov_b32 v28, 4 (the title's)
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            S_NOP,       // padding
            0x8006_0606, // s_add_u32 s6, s6, s6: 2 * bits(L) -> L^2
            0x8086_FF06, // s_sub_u32 s6, s6, lit(0x47800000): 1.00 at L=256, stock <= L=40.3
            0x4780_0000,
            0x8506_0680, // s_cselect_b32 s6, 0, s6
            0x8486_0706, // s_max_u32 s6, s6, s7
            0x0E20_2606, // v_mul_legacy_f32 v16, s6, v19
            0x0E22_2806, // v_mul_legacy_f32 v17, s6, v20
            0x0E24_2C06, // v_mul_legacy_f32 v18, s6, v22
        ],
    },
    Patch {
        from: 0x172c,
        to: 0x1734,
        words: &[
            0xF424_019C, // s_buffer_load_dwordx2 s[6:7], s[56:59], 0x0: L, 1/L
            0xFA00_0000,
        ],
    },
    Patch {
        from: 0x176c,
        to: 0x1798,
        words: &[
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            S_NOP,       // padding
            0x8006_0606, // s_add_u32 s6, s6, s6: 2 * bits(L) -> L^2
            0x8086_FF06, // s_sub_u32 s6, s6, lit(0x47800000): 1.00 at L=256, stock <= L=40.3
            0x4780_0000,
            0x8506_0680, // s_cselect_b32 s6, 0, s6
            0x8486_0706, // s_max_u32 s6, s6, s7
            0x0E26_2606, // v_mul_legacy_f32 v19, s6, v19
            0x0E28_2806, // v_mul_legacy_f32 v20, s6, v20
            0x0E2C_2C06, // v_mul_legacy_f32 v22, s6, v22
            0x0E40_3B1B, // v_mul_legacy_f32 v32, v27, v29
        ],
    },
];

pub(crate) fn is_phone_pair(first_hash: &str, pixel_stage: &str, pixel_hash: &str) -> bool {
    first_hash == PHONE_MESH_HASH && pixel_stage == "pixel" && pixel_hash == PHONE_PIXEL_HASH
}

/// Returns a cloned DXBC container with the phone daylight emissive patches
/// applied to its GFX10 pixel code, or `None` if the container does not match
/// the exact `(len = 7040, fnv = 0x9d88_3fda_e7bb_eed0)` signature.
pub(crate) fn patch_container(container: &[u8]) -> Option<Vec<u8>> {
    patch_container_with(container, TARGET_CODE_LEN, Some(TARGET_CODE_FNV))
}

fn patch_container_with(container: &[u8], expected_len: usize, expected_fnv: Option<u64>) -> Option<Vec<u8>> {
    let parsed = Container::parse(container).ok()?;
    let dxil_idx = parsed.parts.iter().position(|p| p.fourcc == FourCC::DXIL)?;
    let new_dxil = patch_dxil_part(parsed.parts[dxil_idx].data, expected_len, expected_fnv)?;
    Some(rebuild_dxbc(&parsed, dxil_idx, &new_dxil))
}

fn patch_dxil_part(part: &[u8], expected_len: usize, expected_fnv: Option<u64>) -> Option<Vec<u8>> {
    if part.get(XDAT_OFFSET..XDAT_OFFSET + 4) != Some(b"XDAT") {
        return None;
    }
    let count = read_u32(part, XDAT_OFFSET + 4)? as usize;
    if count > MAX_XDAT_ENTRIES {
        return None;
    }
    let mut new_part = part.to_vec();
    let mut patched_any = false;
    for i in 0..count {
        let at = XDAT_OFFSET + 12 + 12 * i;
        if read_u32(part, at)? != KIND_NATIVE {
            continue;
        }
        let offset = read_u32(part, at + 4)? as usize;
        let size = read_u32(part, at + 8)? as usize;
        let blob = part.get(offset..offset.checked_add(size)?)?;
        let Some(mut fssm) = unpack_xbch(blob) else { continue };
        if !patch_fssm(&mut fssm, expected_len, expected_fnv) {
            continue;
        }
        let new_xbch = pack_xbch(&fssm);
        // Align appended XBCH blob to 4 bytes; existing XDAT entries stay untouched.
        while new_part.len() % 4 != 0 {
            new_part.push(0);
        }
        let new_off = u32::try_from(new_part.len()).ok()?;
        let new_len = u32::try_from(new_xbch.len()).ok()?;
        new_part.extend_from_slice(&new_xbch);
        new_part[at + 4..at + 8].copy_from_slice(&new_off.to_le_bytes());
        new_part[at + 8..at + 12].copy_from_slice(&new_len.to_le_bytes());
        patched_any = true;
    }
    patched_any.then_some(new_part)
}

fn unpack_xbch(blob: &[u8]) -> Option<Vec<u8>> {
    if blob.get(0..4) != Some(b"XBCH") || read_u32(blob, 4)? != XBCH_VERSION {
        return None;
    }
    let packed = usize::try_from(read_u64(blob, 8)?).ok()?;
    let unpacked = usize::try_from(read_u64(blob, 16)?).ok()?;
    if unpacked > (16 << 20) {
        return None;
    }
    let stream = blob.get(XBCH_HEADER..XBCH_HEADER.checked_add(packed)?)?;
    inflate_exact(stream, unpacked)
}

fn inflate_exact(source: &[u8], expected: usize) -> Option<Vec<u8>> {
    let mut state = zlib_rs::Inflate::new(true, 15);
    let mut out = vec![0u8; expected];
    let (mut in_pos, mut out_pos) = (0usize, 0usize);
    loop {
        let status = state
            .decompress(&source[in_pos..], &mut out[out_pos..], zlib_rs::InflateFlush::NoFlush)
            .ok()?;
        let next_in = state.total_in() as usize;
        let next_out = state.total_out() as usize;
        match status {
            zlib_rs::Status::StreamEnd => return (next_out == expected).then_some(out),
            zlib_rs::Status::Ok if next_in != in_pos || next_out != out_pos => {
                in_pos = next_in;
                out_pos = next_out;
                if out_pos == expected {
                    let mut extra = [0u8; 1];
                    let end = state
                        .decompress(&source[in_pos..], &mut extra, zlib_rs::InflateFlush::NoFlush)
                        .ok()?;
                    return (end == zlib_rs::Status::StreamEnd && state.total_out() as usize == expected)
                        .then_some(out);
                }
            }
            _ => return None,
        }
    }
}

/// Packs `unpacked` into an RFC 1950 zlib stream using standard uncompressed
/// (stored) deflate blocks + Adler-32 checksum. Zero-panic, deterministic, and
/// accepted by every RFC 1950 decoder including `zlib_rs::Inflate`.
fn zlib_stored(unpacked: &[u8]) -> Vec<u8> {
    const MAX_BLOCK: usize = 65_535;
    let blocks = unpacked.len().div_ceil(MAX_BLOCK).max(1);
    let mut out = Vec::with_capacity(2 + unpacked.len() + blocks * 5 + 4);
    // CMF=0x78 (deflate, 32K window), FLG=0x01 (FCHECK makes (0x7801 % 31) == 0).
    out.extend_from_slice(&[0x78, 0x01]);
    if unpacked.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    } else {
        let mut at = 0usize;
        while at < unpacked.len() {
            let chunk = &unpacked[at..(at + MAX_BLOCK).min(unpacked.len())];
            at += chunk.len();
            let last = u8::from(at == unpacked.len());
            let len = chunk.len() as u16;
            let nlen = !len;
            out.push(last);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }
    let adler = adler32(unpacked);
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in bytes {
        s1 = (s1 + u32::from(b)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

fn pack_xbch(fssm: &[u8]) -> Vec<u8> {
    let packed = zlib_stored(fssm);
    let mut out = Vec::with_capacity(XBCH_HEADER + packed.len());
    out.extend_from_slice(b"XBCH");
    out.extend_from_slice(&XBCH_VERSION.to_le_bytes());
    out.extend_from_slice(&(packed.len() as u64).to_le_bytes());
    out.extend_from_slice(&(fssm.len() as u64).to_le_bytes());
    out.extend_from_slice(&packed);
    out
}

fn patch_fssm(fssm: &mut [u8], expected_len: usize, expected_fnv: Option<u64>) -> bool {
    if fssm.get(0..4) != Some(b"FSSM") || read_u32(fssm, 4) != Some(FSSM_VERSION) {
        return false;
    }
    let Some(payload) = fssm.get_mut(FSSM_HEADER..) else { return false };
    let Some(ps_rec) = read_u64(payload, PS_SLOT_OFFSET) else { return false };
    if ps_rec == ABSENT {
        return false;
    }
    let Ok(rec) = usize::try_from(ps_rec) else { return false };
    let Some(code_off) = read_u64(payload, rec).and_then(|v| usize::try_from(v).ok()) else { return false };
    let Some(code_len) = read_u64(payload, rec + 8).and_then(|v| usize::try_from(v).ok()) else { return false };
    if code_len != expected_len {
        return false;
    }
    let Some(code) = payload.get_mut(code_off..code_off.saturating_add(code_len)) else { return false };
    if let Some(fnv) = expected_fnv
        && fnv1a64(code) != fnv
    {
        return false;
    }
    for patch in PATCHES {
        if patch.to > code.len() || patch.from > patch.to {
            return false;
        }
        let words = patch.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (patch.from..patch.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
    true
}

fn rebuild_dxbc(parsed: &Container<'_>, replace_idx: usize, new_data: &[u8]) -> Vec<u8> {
    let header_and_table = 0x20 + 4 * parsed.parts.len();
    let total_body: usize = parsed
        .parts
        .iter()
        .enumerate()
        .map(|(i, p)| 8 + if i == replace_idx { new_data.len() } else { p.data.len() })
        .sum();
    let mut out = Vec::with_capacity(header_and_table + total_body);
    out.extend_from_slice(b"DXBC");
    out.extend_from_slice(&parsed.digest);
    out.extend_from_slice(&parsed.version.0.to_le_bytes());
    out.extend_from_slice(&parsed.version.1.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // total size, filled below
    out.extend_from_slice(&(parsed.parts.len() as u32).to_le_bytes());
    let table_at = out.len();
    out.resize(header_and_table, 0);
    for (i, p) in parsed.parts.iter().enumerate() {
        let part_off = out.len() as u32;
        out[table_at + 4 * i..table_at + 4 * i + 4].copy_from_slice(&part_off.to_le_bytes());
        let body = if i == replace_idx { new_data } else { p.data };
        out.extend_from_slice(&p.fourcc.0);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    }
    let total = out.len() as u32;
    out[0x18..0x1C].copy_from_slice(&total.to_le_bytes());
    out
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

fn read_u64(bytes: &[u8], at: usize) -> Option<u64> {
    let slice = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(slice.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_container(code: &[u8]) -> Vec<u8> {
        // Minimal FSSM payload with a PS record (0x54 bytes + PS stage data up to 0x14c + 8*44).
        let rec_off: usize = 0x70;
        let ps_stage_bytes = 0x54 + 0x14c + 8 * (4 + 10 * 10 * 4);
        let code_off = (rec_off + ps_stage_bytes).next_multiple_of(16);
        let mut payload = vec![0u8; code_off + code.len()];
        payload[0..8].copy_from_slice(&6u64.to_le_bytes()); // GRAPHICS_SLOT_COUNT
        for slot in [0x08usize, 0x10, 0x18, 0x20, 0x28, 0x48, 0x60] {
            payload[slot..slot + 8].copy_from_slice(&ABSENT.to_le_bytes());
        }
        payload[PS_SLOT_OFFSET..PS_SLOT_OFFSET + 8].copy_from_slice(&(rec_off as u64).to_le_bytes());
        payload[rec_off..rec_off + 8].copy_from_slice(&(code_off as u64).to_le_bytes());
        payload[rec_off + 8..rec_off + 16].copy_from_slice(&(code.len() as u64).to_le_bytes());
        // Mark all 8 MRT export patch offsets as -1 (none).
        let patches_base = rec_off + 0x54 + 0x14c;
        for mrt in 0..8 {
            let at = patches_base + mrt * (4 + 10 * 10 * 4);
            payload[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        }
        payload[code_off..code_off + code.len()].copy_from_slice(code);

        let mut fssm = Vec::with_capacity(FSSM_HEADER + payload.len());
        fssm.extend_from_slice(b"FSSM");
        fssm.extend_from_slice(&FSSM_VERSION.to_le_bytes());
        fssm.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        fssm.extend_from_slice(&payload);

        let xbch = pack_xbch(&fssm);
        let mut dxil = vec![0u8; XDAT_OFFSET + 12 + 12];
        dxil[XDAT_OFFSET..XDAT_OFFSET + 4].copy_from_slice(b"XDAT");
        dxil[XDAT_OFFSET + 4..XDAT_OFFSET + 8].copy_from_slice(&1u32.to_le_bytes());
        let xbch_off = dxil.len() as u32;
        dxil[XDAT_OFFSET + 12..XDAT_OFFSET + 16].copy_from_slice(&KIND_NATIVE.to_le_bytes());
        dxil[XDAT_OFFSET + 16..XDAT_OFFSET + 20].copy_from_slice(&xbch_off.to_le_bytes());
        dxil[XDAT_OFFSET + 20..XDAT_OFFSET + 24].copy_from_slice(&(xbch.len() as u32).to_le_bytes());
        dxil.extend_from_slice(&xbch);

        let total = (0x20 + 4 + 8 + dxil.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(b"DXBC");
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&(0x24u32).to_le_bytes());
        out.extend_from_slice(b"DXIL");
        out.extend_from_slice(&(dxil.len() as u32).to_le_bytes());
        out.extend_from_slice(&dxil);
        out
    }

    #[test]
    #[ignore = "requires the original phone pixel container and Windows DXIL validator"]
    fn phone_pixel_variants_preserve_bindings() {
        use larp_shader::emit::{translate, translate_quad_masked, validator::Validator};

        let path = std::env::var_os("LARP_TEST_PHONE_CONTAINER").expect("set LARP_TEST_PHONE_CONTAINER");
        let original = std::fs::read(path).unwrap();
        let patched = patch_container(&original).expect("expected the phone pixel shader");
        let parsed = Container::parse(&patched).unwrap();
        let dxil = parsed.part(FourCC::DXIL).unwrap();
        let programs = larp_shader::native::native_programs(dxil.data).unwrap();
        assert_eq!(fnv1a64(&programs[0].code), 0x314b_fbf5_3635_fa26);

        let mut validator = Validator::load(Validator::default_path().as_deref()).unwrap();
        let mut variants = Vec::new();
        for emit in [translate, translate_quad_masked] {
            let mut stock = emit(&original).unwrap();
            let mut screen = emit(&patched).unwrap();
            let mut bytes = std::mem::take(&mut screen.dxil);
            assert_ne!(bytes, std::mem::take(&mut stock.dxil));
            assert_eq!(screen, stock);
            validator.validate(&mut bytes).unwrap();
            variants.push(bytes);
        }
        assert_ne!(variants[0], variants[1]);
    }

    #[test]
    fn phone_pair_matcher_scopes_strictly_to_phone_mesh_and_pixel() {
        assert!(is_phone_pair(PHONE_MESH_HASH, "pixel", PHONE_PIXEL_HASH));
        assert!(!is_phone_pair("0000000000000000", "pixel", PHONE_PIXEL_HASH));
        assert!(!is_phone_pair(PHONE_MESH_HASH, "vertex", PHONE_PIXEL_HASH));
        assert!(!is_phone_pair(PHONE_MESH_HASH, "pixel", "1111111111111111"));
    }

    #[test]
    fn patched_container_round_trips_through_larp_shader_native_decoder() {
        let code = vec![0xAAu8; TARGET_CODE_LEN];
        let raw = synthetic_container(&code);
        // Real patch_container rejects mismatched FNV safely.
        assert!(patch_container(&raw).is_none());

        // Matching FNV succeeds and decodes cleanly via larp_shader::native::native_programs.
        let patched = patch_container_with(&raw, TARGET_CODE_LEN, Some(fnv1a64(&code))).expect("patched");
        let parsed = Container::parse(&patched).expect("valid DXBC");
        let dxil = parsed.part(FourCC::DXIL).expect("DXIL part");
        let progs = larp_shader::native::native_programs(dxil.data).expect("native_programs");
        assert_eq!(progs.len(), 1);
        assert_eq!(progs[0].code.len(), TARGET_CODE_LEN);
        for p in PATCHES {
            for (i, &w) in p.words.iter().enumerate() {
                let got = u32::from_le_bytes(progs[0].code[p.from + 4 * i..p.from + 4 * i + 4].try_into().unwrap());
                assert_eq!(got, w, "word {i} at {:#x}", p.from + 4 * i);
            }
        }
        // Bytes outside patch windows remain untouched.
        assert_eq!(progs[0].code[0], 0xAA);
        assert_eq!(progs[0].code[TARGET_CODE_LEN - 1], 0xAA);
    }
}
