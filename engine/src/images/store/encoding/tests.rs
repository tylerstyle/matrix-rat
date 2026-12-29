use super::{cover_crop, encode_avatar};
use crate::images::testing::kitty;
use crate::images::{Graphics, decode_avatar};
use std::io::Cursor;

#[test]
fn room_pictures_are_cut_to_fill_their_cells() {
    // The part of the picture with the shape of the cells, as large as possible.
    assert_eq!(cover_crop((96, 96), (20, 20)), (96, 96));
    assert_eq!(cover_crop((96, 96), (16, 20)), (76, 96));
    assert_eq!(cover_crop((96, 96), (24, 20)), (96, 80));
    assert_eq!(cover_crop((200, 50), (20, 20)), (50, 50));
    assert_eq!(cover_crop((0, 0), (0, 0)), (1, 1));

    // Any shape of file becomes a square of the kept size, cut from the middle.
    let mut wide = Vec::new();
    crate::images::demo_picture(400, 100)
        .write_to(&mut Cursor::new(&mut wide), image::ImageFormat::Png)
        .unwrap();
    let avatar = decode_avatar(&wide).unwrap();
    assert_eq!((avatar.pixels.width(), avatar.pixels.height()), (96, 96));
    assert_eq!(avatar.original, (400, 100));
    // A small one is not blown up.
    let mut small = Vec::new();
    crate::images::demo_picture(30, 40)
        .write_to(&mut Cursor::new(&mut small), image::ImageFormat::Png)
        .unwrap();
    let avatar = decode_avatar(&small).unwrap();
    assert_eq!((avatar.pixels.width(), avatar.pixels.height()), (30, 30));
    assert!(decode_avatar(b"junk").is_err());

    // Encoded for two cells at this font: 2x10 by 20 pixels.
    let encoded = encode_avatar(&avatar.pixels, kitty(), 7, (2, 1)).unwrap();
    assert_eq!(encoded.size, (2, 1));
    assert!(encode_avatar(&avatar.pixels, Graphics::halfblocks(), 7, (2, 1)).is_none());
}
