//! The elements of the GGUF formats over a codebook, as ONNX's
//! `docs/DequantizePacked.md` gives each under "IQ2, IQ3, and IQ1 formats".

use half::f16;

/// Element `j` of block `b` of the format `name`, each operation rounded to f32.
pub(super) fn element(name: &str, b: &[u8], j: usize) -> f32 {
    let half = |at: usize| f32::from(f16::from_le_bytes([b[at], b[at + 1]]));
    let word = |at: usize, count: usize| {
        (0..count).fold(0usize, |word, k| word | usize::from(b[at + k]) << (8 * k))
    };
    let field = |v: usize, from: usize, width: usize| (v >> from) & ((1 << width) - 1);
    let byte = |at: usize| usize::from(b[at]);
    let (i, within) = (j / 8, j % 8);
    let (g, l) = (i / 4, i % 4);
    // Which of a lane's two rows of four the element is in.
    let t = within / 4;
    // The seven stored signs of `v`, and the parity of them.
    let completed = |v: usize| v | (v.count_ones() as usize % 2) << 7;
    let signed = |row: f32, signs: usize, scale: f32| {
        scale
            * row
            * if field(signs, within, 1) == 1 {
                -1.0
            } else {
                1.0
            }
    };
    let shifted = |r: usize, d: f32, scale: usize, is_below: bool| {
        let delta = if is_below { -0.125 } else { 0.125 };
        d * real(2 * scale + 1) * (row("iq1s", r, within) + delta)
    };
    match name {
        "iq2_xxs" => {
            let a = word(6 + 8 * g, 4);
            let scale = half(0) * (0.5 + real(a >> 28)) * 0.25;
            let v = row("iq2xxs", byte(2 + 8 * g + l), within);
            signed(v, completed(field(a, 7 * l, 7)), scale)
        }
        "iq2_xs" => {
            let a = word(2 + 2 * i, 2);
            let scale = half(0) * (0.5 + real(field(byte(66 + g), 4 * (l / 2), 4))) * 0.25;
            signed(row("iq2xs", a % 512, within), completed(a / 512), scale)
        }
        "iq2_s" => {
            let r = byte(2 + i) + 256 * field(byte(66 + g), 2 * l, 2);
            let scale = half(0) * (0.5 + real(field(byte(74 + g), 4 * (l / 2), 4))) * 0.25;
            signed(row("iq2s", r, within), byte(34 + i), scale)
        }
        "iq3_xxs" => {
            let a = word(66 + 4 * g, 4);
            let scale = half(0) * (0.5 + real(a >> 28)) * 0.5;
            let v = row("iq3xxs", byte(2 + 2 * i + t), within % 4);
            signed(v, completed(field(a, 7 * l, 7)), scale)
        }
        "iq3_s" => {
            let r = byte(2 + 2 * i + t) + 256 * field(byte(66 + g), 2 * l + t, 1);
            let scale = half(0) * real(1 + 2 * field(byte(106 + g / 2), 4 * (g % 2), 4));
            signed(row("iq3s", r, within % 4), byte(74 + i), scale)
        }
        "iq1_s" => {
            let a = word(34 + 2 * g, 2);
            let r = byte(2 + i) + 256 * field(a, 3 * l, 3);
            shifted(r, half(0), field(a, 12, 3), field(a, 15, 1) == 1)
        }
        "iq1_m" => {
            let w = |k: usize| word(48 + 2 * k, 2);
            let bits = (0..4).map(|k| (w(k) >> 12) << (4 * k)).sum::<usize>();
            let d = f32::from(f16::from_bits(u16::try_from(bits).unwrap()));
            let a = field(byte(32 + i / 2), 4 * (i % 2), 4);
            let scale = field(w(g / 2), 6 * (g % 2) + 3 * (l / 2), 3);
            shifted(byte(i) + 256 * (a % 8), d, scale, field(a, 3, 1) == 1)
        }
        other => panic!("{other} is not a format over a codebook"),
    }
}

/// Entry `j` of row `r` of the codebook `name`: "successive `bits`-wide fields,
/// least-significant field first within each byte, index the signed integer list".
fn row(name: &str, r: usize, j: usize) -> f32 {
    const MIDDLE: [f32; 4] = [8.0, 25.0, 43.0, f32::NAN];
    let (hex, width, bits, values): (&str, usize, usize, &[f32]) = match name {
        "iq2xxs" => (
            include_str!("../../../../assets/codebooks/iq2xxs.txt"),
            8,
            2,
            &MIDDLE,
        ),
        "iq2xs" => (
            include_str!("../../../../assets/codebooks/iq2xs.txt"),
            8,
            2,
            &MIDDLE,
        ),
        "iq2s" => (
            include_str!("../../../../assets/codebooks/iq2s.txt"),
            8,
            2,
            &MIDDLE,
        ),
        "iq3xxs" => (
            include_str!("../../../../assets/codebooks/iq3xxs.txt"),
            4,
            4,
            &[4.0, 12.0, 20.0, 28.0, 36.0, 44.0, 52.0, 62.0],
        ),
        "iq3s" => (
            include_str!("../../../../assets/codebooks/iq3s.txt"),
            4,
            4,
            &[1.0, 3.0, 5.0, 7.0, 9.0, 11.0, 13.0, 15.0],
        ),
        "iq1s" => (
            include_str!("../../../../assets/codebooks/iq1s.txt"),
            8,
            2,
            &[0.0, 1.0, -1.0],
        ),
        other => panic!("{other} is no codebook"),
    };
    let digits: Vec<char> = hex.chars().filter(char::is_ascii_hexdigit).collect();
    let at = (r * width + j) * bits;
    let byte: String = digits[at / 8 * 2..][..2].iter().collect();
    let byte = usize::from_str_radix(&byte, 16).unwrap();
    values[(byte >> (at % 8)) & ((1 << bits) - 1)]
}

fn real(v: usize) -> f32 {
    f32::from(u16::try_from(v).unwrap())
}
