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

    Probe { number, shapes }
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
    fn square_center_pixel_has_expected_palette_index() {
        let p = Probe {
            number: "1234".to_string(),
            shapes: [
                ("red", "square"),
                ("green", "circle"),
                ("blue", "triangle"),
                ("purple", "cross"),
            ],
        };
        let buf = render(&p);
        let (cx, cy) = CENTERS[0];
        let pixel = buf[cy as usize * WIDTH + cx as usize];
        assert_eq!(pixel, color_index("red"));
    }
}
