use super::{exif_u16, exif_u32, parse_exif_orientation};

/// An offset at the very end of the address space was read with `offset + 2`, an
/// overflow (a panic in debug builds) on wasm32, where a `u32` from the file reaches
/// `usize::MAX`. Natively the same is pinned with `usize::MAX` itself.
#[test]
fn exif_offsets_at_the_end_of_the_address_space_read_nothing() {
    let tiff = b"II\x2a\x00\x08\x00\x00\x00";
    assert_eq!(exif_u16(tiff, true, usize::MAX), None);
    assert_eq!(exif_u16(tiff, true, usize::MAX - 1), None);
    assert_eq!(exif_u32(tiff, true, usize::MAX - 3), None);
    assert_eq!(exif_u32(tiff, true, 4), Some(8));
    assert_eq!(exif_u16(tiff, false, 0), Some(0x4949));
    // IFD0 placed as far away as a `u32` goes: no orientation, no panic.
    let far = b"Exif\0\0II\x2a\x00\xff\xff\xff\xff";
    assert_eq!(parse_exif_orientation(far), None);
}
