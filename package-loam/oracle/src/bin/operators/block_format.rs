//! Blocks of the packed-weight formats the cases feed, and the elements they
//! hold: the GGUF ones as ONNX's `docs/DequantizePacked.md` gives each element
//! by its place, and the rest as onnxruntime's `docs/PackedWeightFormats.md`
//! does.

use half::{bf16, f16};
use loam_oracle::model::UINT8;

use super::{T, codebook, count, floats, integers};

/// How large a block of a format is, and where its half scales lie.
#[derive(Clone, Copy)]
pub(super) struct Format {
    /// ONNX's identifier, after `gguf:`, or a name for one it has not.
    pub(super) name: &'static str,
    /// onnxruntime's identifier, or -1 for a format it does not read.
    pub(super) number: i64,
    pub(super) elements: i64,
    pub(super) bytes: i64,
    halves: &'static [usize],
}

const fn format(
    name: &'static str,
    number: i64,
    elements: i64,
    bytes: i64,
    halves: &'static [usize],
) -> Format {
    Format {
        name,
        number,
        elements,
        bytes,
        halves,
    }
}

pub(super) const F32: Format = format("f32", 0, 1, 4, &[]);
pub(super) const F16: Format = format("f16", 1, 1, 2, &[]);
pub(super) const BF16: Format = format("bf16", 30, 1, 2, &[]);
pub(super) const PTQ1_0: Format = format("ptq1_0", 143, 128, 28, &[26]);
pub(super) const Q4_0: Format = format("q4_0", 2, 32, 18, &[0]);
pub(super) const Q8_0: Format = format("q8_0", 8, 32, 34, &[0]);
pub(super) const Q4_K: Format = format("q4_k", 12, 256, 144, &[0, 2]);
pub(super) const NVFP4: Format = format("nvfp4", 40, 64, 36, &[]);

/// The formats ONNX's `DequantizePacked` reads.
pub(super) const GGUF: [Format; 27] = [
    Q4_0,
    format("q4_1", -1, 32, 20, &[0, 2]),
    format("q5_0", 6, 32, 22, &[0]),
    format("q5_1", -1, 32, 24, &[0, 2]),
    Q8_0,
    format("q8_1", -1, 32, 36, &[0]),
    format("q2_k", -1, 256, 84, &[80, 82]),
    format("q3_k", 11, 256, 110, &[108]),
    Q4_K,
    format("q5_k", 13, 256, 176, &[0, 2]),
    format("q6_k", 14, 256, 210, &[208]),
    format("q8_k", -1, 256, 292, &[]),
    format("iq2_xxs", -1, 256, 66, &[0]),
    format("iq2_xs", -1, 256, 74, &[0]),
    format("iq3_xxs", -1, 256, 98, &[0]),
    format("iq1_s", -1, 256, 50, &[0]),
    format("iq4_nl", 20, 32, 18, &[0]),
    format("iq3_s", -1, 256, 110, &[0]),
    format("iq2_s", -1, 256, 82, &[0]),
    format("iq4_xs", 23, 256, 136, &[0]),
    format("iq1_m", -1, 256, 56, &[]),
    format("tq1_0", -1, 256, 54, &[52]),
    format("tq2_0", -1, 256, 66, &[64]),
    format("mxfp4", -1, 32, 17, &[]),
    NVFP4,
    format("q1_0", -1, 128, 18, &[0]),
    format("q2_0", 42, 64, 18, &[0]),
];

const IQ4: [f32; 16] = [
    -127.0, -104.0, -83.0, -65.0, -49.0, -35.0, -22.0, -10.0, 1.0, 13.0, 25.0, 38.0, 53.0, 69.0,
    89.0, 113.0,
];

impl Format {
    /// Rows of `width` elements in the shape `rows`, as bytes and as floats.
    pub(super) fn packed(self, rows: &[i64], width: i64) -> (T, T) {
        assert_eq!(width % self.elements, 0, "a row holds whole blocks");
        let blocks = width / self.elements;
        let mut bytes = Vec::new();
        let mut values = Vec::new();
        for seed in 0..count(rows) * count(&[blocks]) {
            let block = self.block(seed);
            values.extend((0..count(&[self.elements])).map(|j| f64::from(self.element(&block, j))));
            bytes.extend(block.into_iter().map(i64::from));
        }
        (
            integers(UINT8, &[rows, &[blocks * self.bytes]].concat(), &bytes),
            floats(&[rows, &[width]].concat(), &values),
        )
    }

    /// Block `seed`: any bytes at all but where they hold a float or its
    /// exponent, which stays small.
    fn block(self, seed: usize) -> Vec<u8> {
        let byte = |at: usize| u8::try_from((at * 37 + seed * 101) % 256).unwrap();
        let mut b: Vec<u8> = (0..count(&[self.bytes])).map(byte).collect();
        for at in self.halves {
            b[at + 1] = u8::try_from(0x30 + (seed + at) % 16).unwrap();
        }
        let sign = u8::from(seed.is_multiple_of(3)) << 7;
        match self.name {
            "f32" | "q8_k" => b[3] = 0x3F | sign,
            // A subnormal of each sign, and then normals below 4.
            "f16" => b[1] = [0x00, 0x81, 0x3C, 0xB9, 0x35, 0xAE, 0x41][seed % 7],
            "bf16" => b[1] = 0x3F | sign,
            "mxfp4" => b[0] = u8::try_from(0x7E + seed % 4).unwrap(),
            "iq1_m" => {
                // The nibbles of a scale's bits, the lowest first.
                let nibbles = [
                    seed % 16,
                    5,
                    9,
                    if seed.is_multiple_of(2) { 0x3 } else { 0xB },
                ];
                for (k, nibble) in nibbles.into_iter().enumerate() {
                    b[49 + 2 * k] = b[49 + 2 * k] % 16 + u8::try_from(16 * nibble).unwrap();
                }
            }
            "nvfp4" => {
                // The two that decode to zero and the least one are among them.
                let scales = [
                    [0x7F, 0x01, 0x38, 0x3D],
                    [0x35, 0x38, 0x3A, 0x41],
                    [0x00, 0x2F, 0x40, 0x39],
                ];
                b[..4].copy_from_slice(&scales[seed % 3]);
            }
            _ => {}
        }
        b
    }

    /// Element `j` of block `b`, each operation rounded to f32.
    fn element(self, b: &[u8], j: usize) -> f32 {
        let half = |at: usize| f32::from(f16::from_le_bytes([b[at], b[at + 1]]));
        let single = || f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let signed = |at: usize| f32::from(b[at].cast_signed());
        match self.name {
            "f32" => single(),
            "f16" => half(0),
            "bf16" => f32::from(bf16::from_le_bytes([b[0], b[1]])),
            "q4_0" => half(0) * (nibble(&b[2..], 16, j) - 8.0),
            "q4_1" => half(0) * nibble(&b[4..], 16, j) + half(2),
            "q5_0" => {
                let high = 16.0 * plane(&b[2..6], 1, 1, j);
                half(0) * (nibble(&b[6..], 16, j) + high - 16.0)
            }
            "q5_1" => {
                let high = 16.0 * plane(&b[4..8], 1, 1, j);
                half(0) * (nibble(&b[8..], 16, j) + high) + half(2)
            }
            "q8_0" => half(0) * signed(2 + j),
            "q8_1" => half(0) * signed(4 + j),
            "q8_k" => single() * signed(4 + j),
            "q2_k" => {
                let s = b[j / 16];
                let scale = half(80) * f32::from(s % 16);
                scale * plane(&b[16..80], 2, 32, j) - half(82) * f32::from(s / 16)
            }
            "q3_k" => {
                let k = j / 16;
                let scale = nibble(&b[96..104], 8, k) + 16.0 * plane(&b[104..108], 2, 4, k);
                let above = 4.0 * (1.0 - plane(&b[..32], 1, 32, j));
                half(108) * (scale - 32.0) * (plane(&b[32..96], 2, 32, j) - above)
            }
            "q4_k" => with_minimum(b, j, nibble(&b[16..], 32, j)),
            "q5_k" => {
                let high = 16.0 * plane(&b[16..48], 1, 32, j);
                with_minimum(b, j, nibble(&b[48..], 32, j) + high)
            }
            "q6_k" => {
                let high = 16.0 * plane(&b[128..192], 2, 32, j);
                half(208) * signed(192 + j / 16) * (nibble(&b[..128], 64, j) + high - 32.0)
            }
            "iq4_nl" => half(0) * IQ4[code(&b[2..], 4, 16, j)],
            "iq4_xs" => {
                let k = j / 32;
                let scale = plane(&b[4..8], 4, 1, k) + 16.0 * plane(&b[2..4], 2, 1, k);
                half(0) * (scale - 32.0) * IQ4[code(&b[8..], 4, 16, j)]
            }
            name if name.starts_with("iq") => codebook::element(name, b, j),
            "tq1_0" => half(52) * trit(b, &[(0, 32), (32, 16), (48, 4)], j),
            "ptq1_0" => half(26) * trit(b, &[(0, 16), (16, 8), (24, 2)], j),
            "tq2_0" => half(64) * (plane(&b[..64], 2, 32, j) - 1.0),
            // An E8M0 scale of 2^(e - 127), halved.
            "mxfp4" => 2f32.powi(i32::from(b[0]) - 128) * doubled_e2m1(code(&b[1..], 4, 16, j)),
            "nvfp4" => {
                let codes = &b[4 + j / 16 * 8..];
                half_ue4m3(b[j / 16]) * doubled_e2m1(code(codes, 4, 8, j % 16))
            }
            "q1_0" => half(0) * (2.0 * plane(&b[2..], 1, 1, j) - 1.0),
            "q2_0" => half(0) * (plane(&b[2..], 2, 1, j) - 1.0),
            other => panic!("{other} is not a format a case holds"),
        }
    }
}

/// Element `j` of the specification's `P(a, w, g)`.
fn code(a: &[u8], w: usize, g: usize, j: usize) -> usize {
    let each = 8 / w * g;
    let within = j % each;
    let byte = a[j / each * g + within % g];
    usize::from(byte >> (w * (within / g))) & ((1 << w) - 1)
}

fn plane(a: &[u8], w: usize, g: usize, j: usize) -> f32 {
    f32::from(u8::try_from(code(a, w, g, j)).unwrap())
}

fn nibble(a: &[u8], g: usize, j: usize) -> f32 {
    plane(a, 4, g, j)
}

/// `D(M(M(d,a[k]),v),M(dmin,m[k]))` of `Q4_K` and `Q5_K`.
fn with_minimum(b: &[u8], j: usize, v: f32) -> f32 {
    let half = |at: usize| f32::from(f16::from_le_bytes([b[at], b[at + 1]]));
    let s = &b[4..16];
    let k = j / 32;
    let [scale, least] = if k < 4 {
        [s[k] % 64, s[k + 4] % 64]
    } else {
        [
            s[k + 4] % 16 + 16 * (s[k - 4] / 64),
            s[k + 4] / 16 + 16 * (s[k] / 64),
        ]
    };
    half(0) * f32::from(scale) * v - half(2) * f32::from(least)
}

/// Element `j` of base-3 digits, less one, of the fields, each given by where it
/// starts and how wide it is. The last holds 4 digits a byte and the others 5.
fn trit(b: &[u8], fields: &[(usize, usize)], j: usize) -> f32 {
    let mut left = j;
    for (at, (start, width)) in fields.iter().enumerate() {
        let digits = if at + 1 == fields.len() { 4 } else { 5 };
        if left < width * digits {
            let mut rest = b[start + left % width];
            for _ in 0..left / width {
                rest = rest.wrapping_mul(3);
            }
            let digit = u8::try_from((u16::from(rest) * 3) >> 8).unwrap();
            return f32::from(digit) - 1.0;
        }
        left -= width * digits;
    }
    panic!("element {j} is past the block")
}

fn doubled_e2m1(code: usize) -> f32 {
    let magnitude = [0.0, 1.0, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0][code % 8];
    if code < 8 { magnitude } else { 0.0 - magnitude }
}

fn half_ue4m3(e: u8) -> f32 {
    let m = f32::from(e % 8);
    match (e >> 3) & 15 {
        _ if e == 127 => 0.0,
        0 => m * 2f32.powi(-10),
        exponent => (1.0 + m / 8.0) * 2f32.powi(i32::from(exponent) - 8),
    }
}
