//! Touches the real system clipboard, so it only runs when asked for:
//!
//! ```text
//! cargo test -p lb-input --test clipboard -- --ignored
//! ```
//!
//! It restores the text that was there before. If the clipboard holds
//! something other than text (an image, files), the test leaves it alone and
//! does nothing.

use lb_input::clipboard;

#[test]
#[ignore = "replaces the system clipboard for a moment"]
fn text_survives_a_round_trip_through_the_system_clipboard() {
    let Some(before) = clipboard::read_text() else {
        eprintln!("the clipboard holds no text; skipping so it is not disturbed");
        return;
    };
    let count_before = clipboard::change_count();

    let sample = "lanbridge clipboard test: caf\u{e9}, \u{65e5}\u{672c}\u{8a9e}, tab\there\nsecond line \u{1F600}";
    assert!(clipboard::write_text(sample));
    let read_back = clipboard::read_text();
    let count_after = clipboard::change_count();

    // Put the user's text back before judging the result.
    assert!(clipboard::write_text(&before));

    assert_eq!(read_back.as_deref(), Some(sample));
    assert_ne!(count_before, count_after, "writing must change the counter");
    assert_eq!(clipboard::read_text().as_deref(), Some(before.as_str()));
}

/// Builds a small PNG without an image library: the pixel data is stored
/// uncompressed, which the format allows. Pixels are red, green, blue, alpha.
#[cfg(target_os = "windows")]
fn tiny_png(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in bytes {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { 0xEDB8_8320 ^ (crc >> 1) } else { crc >> 1 };
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(name);
        out.extend_from_slice(data);
        let sum = crc(&out[start..]);
        out.extend_from_slice(&sum.to_be_bytes());
    }

    let mut raw = Vec::new();
    for y in 0..height {
        raw.push(0); // this row is not filtered
        for x in 0..width {
            raw.extend_from_slice(&pixel(x, y));
        }
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    assert!(raw.len() < 65536, "one stored block is enough for the test");
    let mut zlib = vec![0x78, 0x01, 0x01];
    zlib.extend_from_slice(&(raw.len() as u16).to_le_bytes());
    zlib.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&(b << 16 | a).to_be_bytes());

    let mut png = lb_proto::PNG_SIGNATURE.to_vec();
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]); // 8 bits a channel, RGBA
    chunk(&mut png, b"IHDR", &header);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    png
}

#[cfg(target_os = "windows")]
mod windows_images {
    use super::*;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(owner: isize) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn GetClipboardData(format: u32) -> isize;
        fn SetClipboardData(format: u32, handle: isize) -> isize;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
        fn GlobalLock(handle: isize) -> *mut u8;
        fn GlobalUnlock(handle: isize) -> i32;
        fn GlobalSize(handle: isize) -> usize;
    }
    const CF_DIB: u32 = 8;

    /// The bitmap on the clipboard: width, height, and its pixels as
    /// blue, green, red, alpha from the bottom row up.
    fn bitmap_on_clipboard() -> Option<(i32, i32, Vec<u8>)> {
        // SAFETY: the clipboard is open while its handle is read.
        unsafe {
            assert_ne!(OpenClipboard(0), 0);
            let handle = GetClipboardData(CF_DIB);
            let mut found = None;
            if handle != 0 {
                let data = GlobalLock(handle);
                let all = std::slice::from_raw_parts(data, GlobalSize(handle)).to_vec();
                GlobalUnlock(handle);
                let int = |at: usize| i32::from_le_bytes(all[at..at + 4].try_into().unwrap());
                let (header, width, height) = (int(0) as usize, int(4), int(8));
                let bits = u16::from_le_bytes(all[14..16].try_into().unwrap());
                assert_eq!(bits, 32, "the test only reads 32-bit bitmaps");
                // Three colour masks follow the header when compression is 3.
                let masks = if int(16) == 3 && header == 40 { 12 } else { 0 };
                let start = header + masks;
                found = Some((width, height, all[start..start + (width * height * 4) as usize].to_vec()));
            }
            CloseClipboard();
            found
        }
    }

    /// Replaces the clipboard with only a plain bitmap, as Print Screen does.
    fn put_only_a_bitmap(width: i32, height: i32, pixels: &[u8]) {
        let mut dib = vec![0u8; 40];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&width.to_le_bytes());
        dib[8..12].copy_from_slice(&height.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(pixels);
        // SAFETY: the allocation holds the whole bitmap; the clipboard owns
        // it once set.
        unsafe {
            let handle = GlobalAlloc(2, dib.len());
            let data = GlobalLock(handle);
            std::ptr::copy_nonoverlapping(dib.as_ptr(), data, dib.len());
            GlobalUnlock(handle);
            assert_ne!(OpenClipboard(0), 0);
            EmptyClipboard();
            assert_ne!(SetClipboardData(CF_DIB, handle), 0);
            CloseClipboard();
        }
    }

    #[test]
    #[ignore = "replaces the system clipboard for a moment"]
    fn an_image_survives_a_round_trip_through_the_system_clipboard() {
        let Some(before) = clipboard::read_text() else {
            eprintln!("the clipboard holds no text; skipping so it is not disturbed");
            return;
        };

        // 3 by 2: the top row is red, green, blue; the bottom row is white,
        // black, and a half see-through red.
        let colours = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [255, 255, 255, 255], [0, 0, 0, 255], [255, 0, 0, 128]];
        let png = tiny_png(3, 2, |x, y| colours[(y * 3 + x) as usize]);

        // Writing offers the PNG untouched, and a bitmap decoded from it.
        let wrote = clipboard::write_image(&png);
        let read_back = clipboard::read_image(usize::MAX);
        let bitmap = bitmap_on_clipboard();
        let text_beside_it = clipboard::read_text();

        // Reading a clipboard that holds only a bitmap encodes it as PNG.
        // The bitmap's fourth byte is zero, as Print Screen leaves it, and
        // must not be taken for transparency.
        let plain: Vec<u8> = [[10u8, 20, 30, 0], [40, 50, 60, 0]].concat();
        put_only_a_bitmap(2, 1, &plain);
        let encoded = clipboard::read_image(usize::MAX);
        let decoded_again = encoded.as_deref().map(|png| (clipboard::write_image(png), bitmap_on_clipboard()));
        let too_big = clipboard::read_image(10);

        let refused = !clipboard::write_image(b"not a picture");
        let mut broken = png.clone();
        let middle = broken.len() / 2;
        broken[middle] ^= 0xFF;
        let _ = clipboard::write_image(&broken); // must not crash, whatever it decides

        // Put the user's text back before judging the result.
        assert!(clipboard::write_text(&before));

        assert!(wrote);
        assert_eq!(read_back.as_deref(), Some(png.as_slice()), "the PNG comes back byte for byte");
        assert_eq!(text_beside_it, None, "an image is not text");
        let (width, height, pixels) = bitmap.expect("a bitmap is offered beside the PNG");
        assert_eq!((width, height), (3, 2));
        // Bottom row first, each pixel blue, green, red, alpha; the
        // see-through red has been put on white.
        assert_eq!(&pixels[0..12], &[255, 255, 255, 255, 0, 0, 0, 255, 127, 127, 255, 255]);
        assert_eq!(&pixels[12..24], &[0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255]);

        let encoded = encoded.expect("a bitmap alone is encoded as PNG");
        assert!(lb_input::png_file(&encoded).is_some_and(|file| file.len() == encoded.len()));
        let (written, bitmap) = decoded_again.unwrap();
        assert!(written);
        let (width, height, pixels) = bitmap.expect("the encoded PNG decodes");
        assert_eq!((width, height), (2, 1));
        assert_eq!(pixels, [10, 20, 30, 255, 40, 50, 60, 255], "colours survive and the picture is opaque");
        assert_eq!(too_big, None, "an image over the limit is not read");
        assert!(refused, "bytes that are not a PNG are refused");
    }
}
