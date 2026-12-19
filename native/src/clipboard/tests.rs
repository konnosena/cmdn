use super::*;

fn header(size: u32, width: i32, height: i32, bits: u16, compression: u32) -> Vec<u8> {
    let mut data = vec![0; size as usize];
    data[0..4].copy_from_slice(&size.to_le_bytes());
    data[4..8].copy_from_slice(&width.to_le_bytes());
    data[8..12].copy_from_slice(&height.to_le_bytes());
    data[12..14].copy_from_slice(&1u16.to_le_bytes());
    data[14..16].copy_from_slice(&bits.to_le_bytes());
    data[16..20].copy_from_slice(&compression.to_le_bytes());
    data
}

fn set_masks(data: &mut [u8], masks: [u32; 4]) {
    for (index, mask) in masks.into_iter().enumerate() {
        data[40 + index * 4..44 + index * 4].copy_from_slice(&mask.to_le_bytes());
    }
}

fn pixels(bitmap: &Bitmap) -> Vec<[u8; 4]> {
    bitmap
        .rgba
        .chunks_exact(4)
        .map(|pixel| pixel.try_into().unwrap())
        .collect()
}

#[test]
fn reads_bottom_up_24_bit_rows_with_padding() {
    let mut data = header(40, 3, 2, 24, BI_RGB);
    // Bottom row first; each 9-byte row is padded to 12.
    data.extend([1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0]);
    data.extend([11, 12, 13, 14, 15, 16, 17, 18, 19, 0, 0, 0]);
    let bitmap = decode_dib(&data).unwrap();
    assert_eq!((bitmap.width, bitmap.height), (3, 2));
    assert_eq!(
        pixels(&bitmap),
        [
            [13, 12, 11, 255],
            [16, 15, 14, 255],
            [19, 18, 17, 255],
            [3, 2, 1, 255],
            [6, 5, 4, 255],
            [9, 8, 7, 255],
        ]
    );
}

#[test]
fn reads_top_down_rows_and_treats_zero_alpha_as_opaque() {
    let mut data = header(40, 2, -2, 32, BI_RGB);
    data.extend([1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0]);
    let bitmap = decode_dib(&data).unwrap();
    assert_eq!(
        pixels(&bitmap),
        [
            [3, 2, 1, 255],
            [6, 5, 4, 255],
            [9, 8, 7, 255],
            [12, 11, 10, 255]
        ]
    );
}

#[test]
fn ignores_the_unused_byte_of_a_plain_32_bit_dib() {
    let mut data = header(40, 2, 1, 32, BI_RGB);
    data.extend([1, 2, 3, 0, 4, 5, 6, 9]);
    let bitmap = decode_dib(&data).unwrap();
    assert_eq!(pixels(&bitmap), [[3, 2, 1, 255], [6, 5, 4, 255]]);
}

#[test]
fn reads_masks_that_follow_a_bitmapinfoheader() {
    // CF_DIB that Windows made from a 5x3 bitmap placed with
    // System.Windows.Forms.Clipboard.SetImage.
    let data = [
        0x28, 0, 0, 0, 5, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0x20, 0, 3, 0, 0, 0, 0x3c, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0, 0, 0xff, 0, 0, 0xff, 0, 0, 0, 0x8c,
        0x8c, 0x0a, 0xff, 0x82, 0x8c, 0x32, 0xff, 0x78, 0x8c, 0x5a, 0xff, 0x6e, 0x8c, 0x82, 0xff,
        0x64, 0x8c, 0xaa, 0xff, 0xaa, 0x50, 0x0a, 0xff, 0xa0, 0x50, 0x32, 0xff, 0x96, 0x50, 0x5a,
        0xff, 0x8c, 0x50, 0x82, 0xff, 0x82, 0x50, 0xaa, 0xff, 0xc8, 0x14, 0x0a, 0xff, 0xbe, 0x14,
        0x32, 0xff, 0xb4, 0x14, 0x5a, 0xff, 0xaa, 0x14, 0x82, 0xff, 0xa0, 0x14, 0xaa, 0xff,
    ];
    let bitmap = decode_dib(&data).unwrap();
    assert_eq!((bitmap.width, bitmap.height), (5, 3));
    let expected: Vec<[u8; 4]> = (0..3)
        .flat_map(|y| (0..5).map(move |x| [10 + x * 40, 20 + y * 60, 200 - x * 10 - y * 30, 255]))
        .collect();
    assert_eq!(pixels(&bitmap), expected);
}

#[test]
fn keeps_alpha_from_a_v5_header() {
    let mut data = header(124, 2, 1, 32, BI_BITFIELDS);
    set_masks(&mut data, [0xff_0000, 0xff00, 0xff, 0xff00_0000]);
    data.extend([1, 2, 3, 0x80, 4, 5, 6, 0]);
    let bitmap = decode_dib(&data).unwrap();
    assert_eq!(pixels(&bitmap), [[3, 2, 1, 0x80], [6, 5, 4, 0]]);
}

#[test]
fn keeps_alpha_from_a_v5_header_that_says_bi_rgb() {
    let mut data = header(124, 1, 1, 32, BI_RGB);
    set_masks(&mut data, [0, 0, 0, 0xff00_0000]);
    data.extend([1, 2, 3, 0x40]);
    assert_eq!(pixels(&decode_dib(&data).unwrap()), [[3, 2, 1, 0x40]]);
}

#[test]
fn skips_masks_repeated_after_a_v5_header() {
    let masks = [0xff, 0xff00, 0xff_0000, 0];
    let mut data = header(124, 1, 1, 32, BI_BITFIELDS);
    set_masks(&mut data, masks);
    for mask in &masks[..3] {
        data.extend(mask.to_le_bytes());
    }
    data.extend([1, 2, 3, 0]);
    assert_eq!(pixels(&decode_dib(&data).unwrap()), [[1, 2, 3, 255]]);
}

#[test]
fn scales_16_bit_channels() {
    let mut data = header(40, 2, 1, 16, BI_RGB);
    data.extend(0x7c00u16.to_le_bytes());
    data.extend(0x03ffu16.to_le_bytes());
    assert_eq!(
        pixels(&decode_dib(&data).unwrap()),
        [[255, 0, 0, 255], [0, 255, 255, 255]]
    );
}

#[test]
fn rejects_short_or_unsupported_bitmaps() {
    let mut data = header(40, 2, 2, 24, BI_RGB);
    data.extend([0; 15]);
    assert_eq!(decode_dib(&data), None);
    let mut data = header(40, 1, 1, 8, BI_RGB);
    data.extend([0; 8]);
    assert_eq!(decode_dib(&data), None);
    assert_eq!(decode_dib(&header(40, 0, 1, 24, BI_RGB)), None);
    assert_eq!(decode_dib(&[40, 0, 0]), None);
}

#[test]
fn encodes_a_png_that_decodes_to_the_same_pixels() {
    for alpha in [255, 7] {
        let bitmap = Bitmap {
            width: 3,
            height: 2,
            rgba: (0..6)
                .flat_map(|index| [index * 40, 255 - index * 30, index, alpha])
                .collect(),
        };
        let png = encode_png(&bitmap).unwrap();
        let mut reader = png::Decoder::new(io::Cursor::new(png)).read_info().unwrap();
        let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut decoded).unwrap();
        decoded.truncate(info.buffer_size());
        assert_eq!((info.width, info.height), (3, 2));
        let rgba: Vec<u8> = if info.color_type == png::ColorType::Rgb {
            decoded
                .chunks_exact(3)
                .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
                .collect()
        } else {
            decoded
        };
        assert_eq!(rgba, bitmap.rgba);
    }
}

#[test]
fn trims_bytes_after_the_png_end() {
    let mut png = PNG_SIGNATURE.to_vec();
    png.extend(b"\0\0\0\0IEND\xae\x42\x60\x82\0\0\0");
    assert_eq!(trim_png(png).unwrap().len(), PNG_SIGNATURE.len() + 12);
    assert_eq!(trim_png(b"GIF89a".to_vec()), None);
}

#[test]
fn names_images_by_local_time() {
    let time = SYSTEMTIME {
        wYear: 2026,
        wMonth: 3,
        wDayOfWeek: 0,
        wDay: 4,
        wHour: 5,
        wMinute: 6,
        wSecond: 7,
        wMilliseconds: 8,
    };
    assert_eq!(
        image_stem("clipboard", &time),
        "clipboard-20260304-050607-008"
    );
}

#[test]
fn saves_without_overwriting_and_removes_old_images() {
    let directory = tempfile::tempdir().unwrap();
    let old = directory.path().join("clipboard-20000101-000000-000.png");
    let old_upload = directory.path().join("remote-20000101-000000-000.jpg");
    let other = directory.path().join("notes.png");
    for path in [&old, &old_upload, &other] {
        fs::write(path, b"old").unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(std::time::SystemTime::now() - STALE_AFTER * 2)
            .unwrap();
    }
    let first = save_png(directory.path(), b"one").unwrap();
    let second = save_png(directory.path(), b"two").unwrap();
    assert_ne!(first, second);
    assert_eq!(fs::read(&first).unwrap(), b"one");
    assert_eq!(fs::read(&second).unwrap(), b"two");
    assert!(!old.exists());
    assert!(!old_upload.exists());
    assert!(other.exists());
    let upload = save_image(directory.path(), "remote", "webp", b"three").unwrap();
    assert!(
        upload
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("remote-")
    );
    assert_eq!(upload.extension().unwrap(), "webp");
}

// Run with `cargo test -- --ignored --nocapture` after copying something.
#[test]
#[ignore]
fn reads_the_real_clipboard() {
    println!("{:?}", read().unwrap());
}
