//! The committed `assets/DeskBeam.ico` (embedded by build.rs) must be a valid multi-size icon.

const ICO: &[u8] = include_bytes!("../assets/DeskBeam.ico");

fn u16le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[test]
fn ico_is_valid() {
    assert_eq!(u16le(ICO, 0), 0, "reserved");
    assert_eq!(u16le(ICO, 2), 1, "type: icon");
    let count = u16le(ICO, 4) as usize;
    let mut sizes = Vec::new();
    for i in 0..count {
        let e = 6 + i * 16;
        let size = if ICO[e] == 0 { 256 } else { ICO[e] as u32 };
        assert_eq!(ICO[e], ICO[e + 1], "square");
        assert_eq!(u16le(ICO, e + 6), 32, "32 bpp");
        let (len, off) = (u32le(ICO, e + 8) as usize, u32le(ICO, e + 12) as usize);
        assert!(off + len <= ICO.len(), "entry {size} inside the file");
        let data = &ICO[off..off + len];
        if size == 256 {
            assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n", "256 px is PNG");
        } else {
            assert_eq!(u32le(data, 0), 40, "BITMAPINFOHEADER");
            assert_eq!(u32le(data, 4), size);
            assert_eq!(u32le(data, 8), size * 2, "XOR + AND height");
            assert_eq!(u16le(data, 14), 32);
            let mask_stride = (size as usize).div_ceil(32) * 4;
            assert_eq!(len, 40 + (size * size * 4) as usize + mask_stride * size as usize);
        }
        sizes.push(size);
    }
    assert_eq!(sizes, [16, 24, 32, 48, 64, 256]);
}
