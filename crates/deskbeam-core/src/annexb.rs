//! Annex B H.264 / HEVC byte streams: NAL unit scanning, keyframe and parameter-set detection, splitting a raw
//! stream into access units, and making sure every keyframe carries its parameter sets (Protocol §3.3 / §6.2.2).

use crate::protocol::Codec;

/// NAL unit payloads (start codes stripped), in order.
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new(); // (start code begins, NAL begins)
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let begin = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push((begin, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &(_, nal)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map_or(data.len(), |&(b, _)| b);
        // Trailing zero bytes belong to the next start code (or are stuffing): trim them.
        let mut e = end;
        while e > nal && data[e - 1] == 0 {
            e -= 1;
        }
        if e > nal {
            out.push(&data[nal..e]);
        }
    }
    out
}

/// H.264: `nal_unit_type` (5 bits); HEVC: `nal_unit_type` (6 bits).
pub fn nal_type(codec: Codec, nal: &[u8]) -> u8 {
    match (codec, nal.first()) {
        (_, None) => 0xFF,
        (Codec::H264, Some(b)) => b & 0x1F,
        (_, Some(b)) => (b >> 1) & 0x3F,
    }
}

fn is_parameter_set(codec: Codec, t: u8) -> bool {
    match codec {
        Codec::H264 => t == 7 || t == 8,
        _ => (32..=34).contains(&t),
    }
}

fn is_idr(codec: Codec, t: u8) -> bool {
    match codec {
        Codec::H264 => t == 5,
        _ => (16..=21).contains(&t), // BLA / IDR / CRA: random access points
    }
}

fn is_vcl(codec: Codec, t: u8) -> bool {
    match codec {
        Codec::H264 => (1..=5).contains(&t),
        _ => t < 32,
    }
}

/// First slice of a new picture: H.264 `first_mb_in_slice == 0` (ue(v) "1"), HEVC
/// `first_slice_segment_in_pic_flag`.
fn starts_picture(codec: Codec, nal: &[u8]) -> bool {
    match codec {
        Codec::H264 => nal.get(1).is_some_and(|b| b & 0x80 != 0),
        _ => nal.get(2).is_some_and(|b| b & 0x80 != 0),
    }
}

pub fn is_keyframe(codec: Codec, au: &[u8]) -> bool {
    nal_units(au).iter().any(|n| is_idr(codec, nal_type(codec, n)))
}

/// The access unit carries every parameter set its codec needs (H.264 SPS + PPS, HEVC VPS + SPS + PPS).
pub fn has_parameter_sets(codec: Codec, au: &[u8]) -> bool {
    let types: Vec<u8> = nal_units(au).iter().map(|n| nal_type(codec, n)).collect();
    match codec {
        Codec::H264 => types.contains(&7) && types.contains(&8),
        _ => types.contains(&32) && types.contains(&33) && types.contains(&34),
    }
}

/// The parameter-set NAL units of `au`, re-emitted as Annex B (4-byte start codes).
pub fn parameter_sets(codec: Codec, au: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for n in nal_units(au).into_iter().filter(|n| is_parameter_set(codec, nal_type(codec, n))) {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(n);
    }
    out
}

/// Keeps `cache` up to date with the newest complete parameter sets and returns `au` with them in front when it
/// is a keyframe that lacks them (some encoders only put them in the media type, or only in the first IDR).
pub fn with_parameter_sets(codec: Codec, au: Vec<u8>, cache: &mut Vec<u8>) -> Vec<u8> {
    if has_parameter_sets(codec, &au) {
        *cache = parameter_sets(codec, &au);
        return au;
    }
    if cache.is_empty() || !is_keyframe(codec, &au) {
        return au;
    }
    let mut out = Vec::with_capacity(cache.len() + au.len());
    out.extend_from_slice(cache);
    out.extend_from_slice(&au);
    out
}

/// Splits a raw elementary stream into access units (Annex B, 4-byte start codes). A new unit starts at an access
/// unit delimiter, or at parameter sets / SEI / the first slice of a picture that follow a picture.
pub fn access_units(codec: Codec, data: &[u8]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut cur_has_vcl = false;
    for nal in nal_units(data) {
        let t = nal_type(codec, nal);
        let (aud, prefix) = match codec {
            Codec::H264 => (t == 9, matches!(t, 6..=8)),
            _ => (t == 35, matches!(t, 32..=34 | 39)),
        };
        let new_picture = is_vcl(codec, t) && starts_picture(codec, nal);
        if cur_has_vcl && (aud || prefix || new_picture) {
            out.push(std::mem::take(&mut cur));
            cur_has_vcl = false;
        }
        cur.extend_from_slice(&[0, 0, 0, 1]);
        cur.extend_from_slice(nal);
        cur_has_vcl |= is_vcl(codec, t);
    }
    if cur_has_vcl {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn annexb(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter().flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat()).collect()
    }

    // H.264 NAL headers: SPS 0x67, PPS 0x68, IDR 0x65, non-IDR 0x41, AUD 0x09, SEI 0x06.
    const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x33];
    const PPS: &[u8] = &[0x68, 0xEE, 0x3C, 0x80];
    const IDR: &[u8] = &[0x65, 0x88, 0x84];
    const P: &[u8] = &[0x41, 0x9A, 0x02];
    const P_SLICE2: &[u8] = &[0x41, 0x1A, 0x02]; // first_mb_in_slice != 0: same picture

    #[test]
    fn scans_nal_units() {
        let data = [&[0u8, 0, 1][..], SPS, &[0, 0, 0, 1], PPS, &[0, 0, 1], IDR, &[0, 0]].concat();
        assert_eq!(nal_units(&data), vec![SPS, PPS, IDR]);
        assert!(nal_units(&[1, 2, 3]).is_empty());
        assert_eq!(nal_type(Codec::H264, IDR), 5);
        assert_eq!(nal_type(Codec::Hevc, &[0x40, 0x01]), 32); // VPS
    }

    #[test]
    fn keyframes_and_parameter_sets() {
        let key = annexb(&[SPS, PPS, IDR]);
        assert!(is_keyframe(Codec::H264, &key));
        assert!(has_parameter_sets(Codec::H264, &key));
        assert!(!is_keyframe(Codec::H264, &annexb(&[P])));
        assert_eq!(parameter_sets(Codec::H264, &key), annexb(&[SPS, PPS]));
        // HEVC: VPS 0x40, SPS 0x42, PPS 0x44, IDR_W_RADL 0x26, TRAIL_R 0x02 (second header byte 0x01).
        let hevc_key = annexb(&[&[0x40, 0x01, 0x0C], &[0x42, 0x01, 0x01], &[0x44, 0x01, 0xC1], &[0x26, 0x01, 0xAF]]);
        assert!(is_keyframe(Codec::Hevc, &hevc_key));
        assert!(has_parameter_sets(Codec::Hevc, &hevc_key));
        assert!(!has_parameter_sets(Codec::Hevc, &annexb(&[&[0x42, 0x01, 0x01], &[0x44, 0x01, 0xC1], &[0x26, 0x01, 0xAF]])));
        assert!(!is_keyframe(Codec::Hevc, &annexb(&[&[0x02, 0x01, 0xD0]])));
    }

    #[test]
    fn prepends_cached_parameter_sets_to_bare_keyframes() {
        let mut cache = Vec::new();
        assert_eq!(with_parameter_sets(Codec::H264, annexb(&[IDR]), &mut cache), annexb(&[IDR])); // nothing cached yet
        let first = with_parameter_sets(Codec::H264, annexb(&[SPS, PPS, IDR]), &mut cache);
        assert_eq!(first, annexb(&[SPS, PPS, IDR]));
        assert_eq!(cache, annexb(&[SPS, PPS]));
        assert_eq!(with_parameter_sets(Codec::H264, annexb(&[P]), &mut cache), annexb(&[P]));
        assert_eq!(with_parameter_sets(Codec::H264, annexb(&[IDR]), &mut cache), annexb(&[SPS, PPS, IDR]));
    }

    #[test]
    fn splits_access_units() {
        let stream = annexb(&[SPS, PPS, IDR, P, P_SLICE2, &[0x09, 0xF0], P, &[0x06, 0x05], P]);
        let aus = access_units(Codec::H264, &stream);
        assert_eq!(aus, vec![annexb(&[SPS, PPS, IDR]), annexb(&[P, P_SLICE2]), annexb(&[&[0x09, 0xF0], P]), annexb(&[&[0x06, 0x05], P])]);
        let hevc = annexb(&[&[0x40, 0x01, 0x0C], &[0x42, 0x01, 0x01], &[0x44, 0x01, 0xC1], &[0x26, 0x01, 0xAF], &[0x02, 0x01, 0xD0], &[0x02, 0x01, 0x50], &[0x02, 0x01, 0xD0]]);
        let aus = access_units(Codec::Hevc, &hevc);
        assert_eq!(aus.len(), 3);
        assert!(is_keyframe(Codec::Hevc, &aus[0]) && has_parameter_sets(Codec::Hevc, &aus[0]));
        assert_eq!(aus[1], annexb(&[&[0x02, 0x01, 0xD0], &[0x02, 0x01, 0x50]]));
    }
}
