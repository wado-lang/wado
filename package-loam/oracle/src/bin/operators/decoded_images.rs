//! The cases of `ImageDecoder`, which onnxruntime does not run: the image each
//! file holds is stated.

use loam_oracle::model::{FLOAT, INT64, Node, UINT8, node};

use super::{Spec, floats, int64, ints, s, to};

/// The nodes that read the image of the name given.
type Step<'a> = &'a dyn Fn(&str) -> Vec<Node>;

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let file: Vec<i64> = b"P6 2 1 255\n\x00\x33\x66\x99\xcc\xff"
        .iter()
        .map(|b| i64::from(*b))
        .collect();
    let bgr = [0x66, 0x33, 0, 0xff, 0xcc, 0x99];
    add(
        "ImageDecoderBgr",
        decoded(&file, Some("BGR"), &[1, 2, 3], &bgr),
    );
    // 0.587 * 51 + 0.114 * 102 = 41.565, and
    // 0.299 * 153 + 0.587 * 204 + 0.114 * 255 = 194.565.
    add(
        "ImageDecoderGrayscale",
        decoded(&file, Some("Grayscale"), &[1, 2, 1], &[42, 195]),
    );
    add(
        "ImageDecoderNoImage",
        decoded(&[1, 2, 3], None, &[0, 0, 3], &[]),
    );

    // As a model prepares its image, the channels first and from 0 to 1.
    let prepared = |image: &str| {
        vec![
            node("Cast", &[image], &["F"], &[to(FLOAT)]),
            node("Transpose", &["F"], &["CHW"], &[("perm", ints(&[2, 0, 1]))]),
            node("Div", &["CHW", "MOST"], &["Y"], &[]),
        ]
    };
    let most = ("MOST", floats(&[], &[255.0]));
    // `Resize` has nothing to sample in the image of a file that does not
    // decode.
    let resized = |image: &str| {
        vec![
            node("Cast", &[image], &["F"], &[to(FLOAT)]),
            node(
                "Resize",
                &["F", "", "", "SIZES"],
                &["Y"],
                &[("mode", s("linear"))],
            ),
        ]
    };
    let sizes = ("SIZES", int64(&[3], &[2, 3, 3]));
    for (name, init, step) in [
        ("ImageDecoderPrepared", most, &prepared as Step),
        ("ImageDecoderResized", sizes, &resized),
    ] {
        let mut nodes = read_by(None);
        nodes.extend(step("image"));
        add(
            name,
            Spec::new(&[("A", int64(&[file.len() as i64], &file))], nodes)
                .inits(&[init])
                .by(
                    &[(
                        "IMAGE",
                        int64(&[1, 2, 3], &[0, 0x33, 0x66, 0x99, 0xcc, 0xff]),
                    )],
                    step("IMAGE"),
                )
                .opset(20)
                .counted(),
        );
    }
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
