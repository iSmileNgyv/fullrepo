//! Deterministic seed-derived PNG image probe for testing model vision.

use std::io::Write;

use flate2::{write::ZlibEncoder, Compression};
use sha2::{Digest, Sha256};

/// Image width in pixels.
pub(crate) const WIDTH: usize = 480;

/// Image height in pixels.
pub(crate) const HEIGHT: usize = 320;

const COLORS: [&str; 6] = ["red", "green", "blue", "yellow", "purple", "orange"];
const SHAPES: [&str; 4] = ["circle", "square", "triangle", "cross"];
const CENTERS: [(isize, isize); 4] = [(70, 70), (410, 70), (70, 250), (410, 250)];

const PALETTE: [[u8; 3]; 8] = [
    [255, 255, 255], // 0: white
    [0, 0, 0],       // 1: black
    [220, 38, 38],   // 2: red
    [22, 163, 74],   // 3: green
    [37, 99, 235],   // 4: blue
    [234, 179, 8],   // 5: yellow
    [147, 51, 234],  // 6: purple
    [249, 115, 22],  // 7: orange
];

const DIGITS: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
    ], // 0
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ], // 1
    [
        0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
    ], // 2
    [
        0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110,
    ], // 3
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ], // 4
    [
        0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
    ], // 5
    [
        0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110,
    ], // 6
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
    ], // 7
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ], // 8
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110,
    ], // 9
];

/// Expected visual contents of a generated probe image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Probe {
    /// Four-digit decimal string drawn in the center.
    pub number: String,
    /// `(color, shape)` pairs for top-left, top-right, bottom-left, bottom-right.
    pub shapes: [(&'static str, &'static str); 4],
    /// Seed-derived position of each shape inside its quadrant, used by [`screenshot_png`].
    pub offsets: [(u8, u8); 4],
    /// Seed for the background texture of [`screenshot_png`].
    pub texture: u64,
}

/// Derives a deterministic [`Probe`] from an arbitrary seed string.
pub(crate) fn probe(seed: &str) -> Probe {
    let mut hasher = Sha256::new();
    hasher.update(b"fullrepo-image-probe\n");
    hasher.update(seed.as_bytes());
    let digest = hasher.finalize();

    let number = digest[0..4]
        .iter()
        .map(|&b| char::from(b'0' + (b % 10)))
        .collect();

    let shapes = std::array::from_fn(|i| {
        let color = COLORS[(digest[4 + 2 * i] % 6) as usize];
        let shape = SHAPES[(digest[5 + 2 * i] % 4) as usize];
        (color, shape)
    });

    let offsets = std::array::from_fn(|i| (digest[12 + 2 * i], digest[13 + 2 * i]));
    let texture = u64::from_be_bytes(digest[20..28].try_into().expect("8 bytes"));

    Probe {
        number,
        shapes,
        offsets,
        texture,
    }
}

/// Encodes a [`Probe`] as an 8-bit indexed PNG image.
pub(crate) fn png(probe: &Probe) -> Vec<u8> {
    let pixels = render(probe);

    let mut out = Vec::with_capacity(4096);
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(WIDTH as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(HEIGHT as u32).to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 3; // indexed color
    write_chunk(&mut out, b"IHDR", &ihdr);

    let mut plte = Vec::with_capacity(PALETTE.len() * 3);
    for rgb in &PALETTE {
        plte.extend_from_slice(rgb);
    }
    write_chunk(&mut out, b"PLTE", &plte);

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    for row in pixels.as_chunks::<WIDTH>().0 {
        encoder.write_all(&[0u8]).expect("zlib write failed");
        encoder.write_all(row).expect("zlib write failed");
    }
    let idat = encoder.finish().expect("zlib finish failed");
    write_chunk(&mut out, b"IDAT", &idat);

    write_chunk(&mut out, b"IEND", &[]);
    out
}

fn color_index(color: &str) -> u8 {
    match color {
        "red" => 2,
        "green" => 3,
        "blue" => 4,
        "yellow" => 5,
        "purple" => 6,
        "orange" => 7,
        _ => 1,
    }
}

fn render(probe: &Probe) -> Vec<u8> {
    let mut buf = vec![0u8; WIDTH * HEIGHT];

    for (i, &(color, shape)) in probe.shapes.iter().enumerate() {
        let (cx, cy) = CENTERS[i];
        draw_shape(&mut buf, cx, cy, shape, color_index(color));
    }

    draw_number(&mut buf, &probe.number, 1);
    buf
}

fn set_pixel(buf: &mut [u8], x: isize, y: isize, color: u8) {
    if x >= 0 && y >= 0 && (x as usize) < WIDTH && (y as usize) < HEIGHT {
        buf[y as usize * WIDTH + x as usize] = color;
    }
}

fn draw_shape(buf: &mut [u8], cx: isize, cy: isize, shape: &str, color: u8) {
    let half = 40isize;
    for dy in -half..=half {
        for dx in -half..=half {
            let inside = match shape {
                "circle" => dx * dx + dy * dy <= half * half,
                "square" => dx >= -half && dx < half && dy >= -half && dy < half,
                "triangle" => {
                    let row = dy + half; // 0..=80
                    let half_width = (row * half) / (2 * half);
                    dx.abs() <= half_width
                }
                "cross" => {
                    let arm = 12isize; // 24px thick arms
                    (dx >= -half && dx < half && dy >= -arm && dy < arm)
                        || (dy >= -half && dy < half && dx >= -arm && dx < arm)
                }
                _ => false,
            };
            if inside {
                set_pixel(buf, cx + dx, cy + dy, color);
            }
        }
    }
}

fn draw_number(buf: &mut [u8], number: &str, color: u8) {
    let scale = 8usize;
    let glyph_w = 5usize;
    let glyph_h = 7usize;
    let count = number.len();
    if count == 0 {
        return;
    }

    let total_w = (count * glyph_w + (count - 1)) * scale;
    let total_h = glyph_h * scale;
    let start_x = WIDTH.saturating_sub(total_w) / 2;
    let start_y = HEIGHT.saturating_sub(total_h) / 2;

    for (idx, ch) in number.chars().enumerate() {
        let Some(digit) = ch.to_digit(10) else {
            continue;
        };
        let bitmap = DIGITS[digit as usize];
        let gx = start_x + idx * (glyph_w + 1) * scale;

        for (row, &bits) in bitmap.iter().enumerate() {
            for col in 0..glyph_w {
                if (bits >> (glyph_w - 1 - col)) & 1 == 1 {
                    let px = gx + col * scale;
                    let py = start_y + row * scale;
                    for sy in 0..scale {
                        for sx in 0..scale {
                            set_pixel(buf, (px + sx) as isize, (py + sy) as isize, color);
                        }
                    }
                }
            }
        }
    }
}

/// Width of the screenshot-sized variant.
pub(crate) const SCREENSHOT_WIDTH: usize = 1280;

/// Height of the screenshot-sized variant.
pub(crate) const SCREENSHOT_HEIGHT: usize = 800;

/// The same answer as [`png`] in a 1280x800 RGB PNG that compresses like a real page screenshot
/// (roughly 100-180 KB): a textured background and each shape at a seed-chosen place inside its
/// quadrant, clear of the number in the middle.
pub(crate) fn screenshot_png(probe: &Probe) -> Vec<u8> {
    const HALF: isize = 80;
    let (w, h) = (SCREENSHOT_WIDTH, SCREENSHOT_HEIGHT);
    let mut idx = vec![0u8; w * h];
    let mut set = |x: isize, y: isize, c: u8| {
        if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
            idx[y as usize * w + x as usize] = c;
        }
    };
    for (i, &(color, shape)) in probe.shapes.iter().enumerate() {
        let (ox, oy) = probe.offsets[i];
        // Left shapes x 90..=550, right 730..=1190; top y 90..=254, bottom 546..=710.
        let cx = if i % 2 == 0 { 90 } else { 730 } + (isize::from(ox) * 460) / 255;
        let cy = if i < 2 { 90 } else { 546 } + (isize::from(oy) * 164) / 255;
        let c = color_index(color);
        for dy in -HALF..=HALF {
            for dx in -HALF..=HALF {
                if inside(shape, dx, dy, HALF) {
                    set(cx + dx, cy + dy, c);
                }
            }
        }
    }
    let scale = 16isize;
    let total_w = (probe.number.len() as isize * 6 - 1) * scale;
    let (sx, sy) = ((w as isize - total_w) / 2, (h as isize - 7 * scale) / 2);
    for (n, ch) in probe.number.chars().enumerate() {
        let Some(digit) = ch.to_digit(10) else {
            continue;
        };
        for (row, &bits) in DIGITS[digit as usize].iter().enumerate() {
            for col in 0..5isize {
                if (bits >> (4 - col)) & 1 == 1 {
                    let (px, py) = (
                        sx + (n as isize * 6 + col) * scale,
                        sy + row as isize * scale,
                    );
                    for y in 0..scale {
                        for x in 0..scale {
                            set(px + x, py + y, 1);
                        }
                    }
                }
            }
        }
    }

    let mut state = probe.texture | 1;
    let mut raw = Vec::with_capacity((w * 3 + 1) * h);
    for y in 0..h {
        raw.push(0u8);
        for x in 0..w {
            let i = idx[y * w + x];
            if i != 0 {
                raw.extend_from_slice(&PALETTE[i as usize]);
                continue;
            }
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let noise = if state.is_multiple_of(9) { 3 } else { 0 };
            let base = 236 + ((x + y) * 12 / (w + h)) as u8;
            raw.extend_from_slice(&[base - noise, base - noise, base + 3 - noise]);
        }
    }
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(w as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(h as u32).to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // truecolor
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw).expect("zlib write failed");
    let idat = encoder.finish().expect("zlib finish failed");
    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    write_chunk(&mut out, b"IHDR", &ihdr);
    write_chunk(&mut out, b"IDAT", &idat);
    write_chunk(&mut out, b"IEND", &[]);
    out
}

fn inside(shape: &str, dx: isize, dy: isize, half: isize) -> bool {
    match shape {
        "circle" => dx * dx + dy * dy <= half * half,
        "square" => dx >= -half && dx < half && dy >= -half && dy < half,
        "triangle" => dx.abs() <= (dy + half) / 2,
        "cross" => {
            let arm = half * 3 / 10;
            (dx >= -half && dx < half && dy >= -arm && dy < arm)
                || (dy >= -half && dy < half && dx >= -arm && dx < arm)
        }
        _ => false,
    }
}

fn write_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(chunk_type, data).to_be_bytes());
}

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

fn crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let crc = crc32_update(0xffff_ffff, chunk_type);
    !crc32_update(crc, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_seed_produces_identical_png() {
        let a = png(&probe("seed-alpha"));
        let b = png(&probe("seed-alpha"));
        assert_eq!(a, b);
    }

    #[test]
    fn different_seeds_produce_different_pngs() {
        let a = png(&probe("seed-alpha"));
        let b = png(&probe("seed-beta"));
        assert_ne!(a, b);
    }

    #[test]
    fn png_header_and_size_are_valid() {
        let bytes = png(&probe("header-check"));
        assert!(bytes.len() < 20_000, "png too large: {} bytes", bytes.len());
        assert_eq!(&bytes[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&bytes[12..16], b"IHDR");

        let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        assert_eq!(width, WIDTH as u32);
        assert_eq!(height, HEIGHT as u32);
        assert_eq!(bytes[24], 8);
        assert_eq!(bytes[25], 3);
    }

    #[test]
    fn screenshot_is_screenshot_sized_and_fits_the_response_cap() {
        for seed in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            let bytes = screenshot_png(&probe(seed));
            assert_eq!(&bytes[12..16], b"IHDR");
            let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
            assert_eq!(width as usize, SCREENSHOT_WIDTH);
            // base64 of the PNG stays under the 256 KiB MCP response default.
            assert!(bytes.len() * 4 / 3 < 240 * 1024, "{seed}: {}", bytes.len());
            assert!(bytes.len() > 60 * 1024, "{seed}: {}", bytes.len());
        }
        assert_ne!(screenshot_png(&probe("a")), screenshot_png(&probe("b")));
    }

    #[test]
    fn square_center_pixel_has_expected_palette_index() {
        let p = Probe {
            number: "1234".to_string(),
            shapes: [
                ("red", "square"),
                ("green", "circle"),
                ("blue", "triangle"),
                ("purple", "cross"),
            ],
            offsets: [(0, 0); 4],
            texture: 0,
        };
        let buf = render(&p);
        let (cx, cy) = CENTERS[0];
        let pixel = buf[cy as usize * WIDTH + cx as usize];
        assert_eq!(pixel, color_index("red"));
    }
}
