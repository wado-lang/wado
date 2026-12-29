//! The cases of `ImageDecoder`, which onnxruntime does not run: the image each
//! file holds is stated.

use loam_oracle::model::{FLOAT, INT64, Node, UINT8, node};

use super::{Spec, floats, int64, ints, s, to};

/// ONNX's own test image, its rows of 32 pixels, and files that hold it.
const CHECKERBOARD: &str =
    include_str!("../../../../../package-imager/tests/images/checkerboard.rgb.hex");
const BMP: &str = include_str!("../../../../../package-imager/tests/images/checkerboard.bmp.hex");
const PNG: &str = include_str!("../../../../../package-imager/tests/images/checkerboard.png.hex");
const PNM: &str = include_str!("../../../../../package-imager/tests/images/checkerboard.pnm.hex");

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let rgb = bytes(CHECKERBOARD);
    let bgr: Vec<i64> = rgb.chunks(3).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let gray: Vec<i64> = rgb
        .chunks(3)
        .map(|p| (299 * p[0] + 587 * p[1] + 114 * p[2] + 500) / 1000)
        .collect();
    add(
        "ImageDecoderPng",
        decoded(&bytes(PNG), None, &[32, 32, 3], &rgb),
    );
    add(
        "ImageDecoderBmpBgr",
        decoded(&bytes(BMP), Some("BGR"), &[32, 32, 3], &bgr),
    );
    add(
        "ImageDecoderPnmGrayscale",
        decoded(&bytes(PNM), Some("Grayscale"), &[32, 32, 1], &gray),
    );
    add(
        "ImageDecoderNoImage",
        decoded(&[1, 2, 3], None, &[0, 0, 3], &[]),
    );

    // As a model prepares its image, the channels first and from 0 to 1.
    let file: Vec<i64> = b"P6 2 1 255\n\x00\x33\x66\x99\xcc\xff"
        .iter()
        .map(|b| i64::from(*b))
        .collect();
    let prepared = |image: &str| {
        vec![
            node("Cast", &[image], &["F"], &[to(FLOAT)]),
            node("Transpose", &["F"], &["CHW"], &[("perm", ints(&[2, 0, 1]))]),
            node("Div", &["CHW", "MOST"], &["Y"], &[]),
        ]
    };
    let most = ("MOST", floats(&[], &[255.0]));
    let mut nodes = read_by(None);
    nodes.extend(prepared("image"));
    add(
        "ImageDecoderPrepared",
        Spec::new(&[("A", int64(&[file.len() as i64], &file))], nodes)
            .inits(std::slice::from_ref(&most))
            .by(
                &[(
                    "IMAGE",
                    int64(&[1, 2, 3], &[0, 0x33, 0x66, 0x99, 0xcc, 0xff]),
                )],
                prepared("IMAGE"),
            )
            .opset(20)
            .counted(),
    );
}

/// The bytes that `hex` spells, two digits each.
fn bytes(hex: &str) -> Vec<i64> {
    let digits: Vec<i64> = hex
        .chars()
        .filter_map(|c| c.to_digit(16))
        .map(i64::from)
        .collect();
    digits.chunks(2).map(|d| d[0] * 16 + d[1]).collect()
}

/// `ImageDecoder` over `A`, whose int64s are the bytes of a file.
fn read_by(pixel_format: Option<&str>) -> Vec<Node> {
    let attrs: Vec<_> = pixel_format
        .map(|p| ("pixel_format", s(p)))
        .into_iter()
        .collect();
    vec![
        node("Cast", &["A"], &["bytes"], &[to(UINT8)]),
        node("ImageDecoder", &["bytes"], &["image"], &attrs),
    ]
}

/// `file` read into the image of `extents` and `samples`.
fn decoded(file: &[i64], pixel_format: Option<&str>, extents: &[i64], samples: &[i64]) -> Spec {
    let mut nodes = read_by(pixel_format);
    nodes.push(node("Cast", &["image"], &["Y"], &[to(INT64)]));
    Spec::new(&[("A", int64(&[file.len() as i64], file))], nodes)
        .by(
            &[("IMAGE", int64(extents, samples))],
            vec![node("Identity", &["IMAGE"], &["Y"], &[])],
        )
        .out(INT64)
        .opset(20)
        .counted()
}
