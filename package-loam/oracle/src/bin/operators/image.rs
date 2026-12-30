//! The cases of the operators on images.

use loam_oracle::model::{Attr, FLOAT, INT32, node};

use super::{Spec, T, decoded_images, f, float, floats, i, int64, ints, one, over_halves, s, to};

/// What a sample may be off by where it rounds more than once. One by cubics
/// over an image sums 16 terms of either sign, and the order it sums them in
/// moves it by up to 1.2e-6. One between elements far apart moves by as many
/// times its position's rounding.
pub(super) const SAMPLED: f32 = 3e-6;

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    placements(add);
    interpolations(add);
    sizes(add);
    before_11(add);
    grids(add);
    decoded_images::cases(add);
}

/// `Resize` of `a` by `scales`.
fn scaled(a: T, scales: &[f64], attrs: &[(&str, Attr)]) -> Spec {
    Spec::new(&[("A", a)], one("Resize", &["A", "", "F"], attrs))
        .inits(&[("F", floats(&[scales.len() as i64], scales))])
        .opset(19)
}

/// `Resize` of `a` to `sizes`.
fn sized(a: T, sizes: &[i64], attrs: &[(&str, Attr)]) -> Spec {
    Spec::new(&[("A", a)], one("Resize", &["A", "", "", "Z"], attrs))
        .inits(&[("Z", int64(&[sizes.len() as i64], sizes))])
        .opset(19)
}

/// Each way to place a sample, by an interpolation that shows where it is.
fn placements(add: &mut impl FnMut(&str, Spec)) {
    let linear = ("mode", s("linear"));
    for (name, placement) in [
        ("HalfPixel", "half_pixel"),
        ("HalfPixelSymmetric", "half_pixel_symmetric"),
        ("PytorchHalfPixel", "pytorch_half_pixel"),
        ("AlignCorners", "align_corners"),
        ("Asymmetric", "asymmetric"),
    ] {
        let placed = ("coordinate_transformation_mode", s(placement));
        // The first is scaled to a length of 1, and the second to a fraction.
        add(
            &format!("Resize{name}"),
            scaled(
                float(&[1, 2, 3, 4]),
                &[1.0, 1.0, 0.4, 1.7],
                &[linear.clone(), placed],
            ),
        );
    }
    // The whole image at 22 rows for its 4 puts a last sample that rounds up
    // past the last row.
    for (name, roi, sizes) in [
        (
            "ResizeCrop",
            [0.0, 0.0, 0.4, 0.6, 1.0, 1.0, 0.6, 1.2],
            [1, 1, 3, 4],
        ),
        (
            "ResizeCropWhole",
            [0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
            [1, 1, 22, 5],
        ),
    ] {
        add(
            name,
            Spec::new(
                &[("A", float(&[1, 1, 4, 5])), ("R", floats(&[8], &roi))],
                one(
                    "Resize",
                    &["A", "R", "", "Z"],
                    &[
                        linear.clone(),
                        ("coordinate_transformation_mode", s("tf_crop_and_resize")),
                        ("extrapolation_value", f(10.0)),
                    ],
                ),
            )
            .inits(&[("Z", int64(&[4], &sizes))])
            .opset(19)
            .summed_within(SAMPLED),
        );
    }
    // The one row's place, "0.5 * (start_x + end_x) * (length_original - 1)", is
    // 1.5, a tie that a rounding of either end times 3 would miss.
    add(
        "ResizeCropTie",
        Spec::new(
            &[
                ("A", float(&[1, 1, 4, 5])),
                ("R", floats(&[8], &[0.0, 0.0, 0.1, 0.0, 1.0, 1.0, 0.9, 1.0])),
            ],
            one(
                "Resize",
                &["A", "R", "", "Z"],
                &[
                    ("mode", s("nearest")),
                    ("nearest_mode", s("round_prefer_ceil")),
                    ("coordinate_transformation_mode", s("tf_crop_and_resize")),
                ],
            ),
        )
        .inits(&[("Z", int64(&[4], &[1, 1, 1, 5]))])
        .opset(19)
        // `0.1 + 0.9` lies between two floats, and WGSL lets a sum round to
        // either: the lower one samples the element before the tie's.
        .decided_by_rounding(),
    );
    for rounding in ["round_prefer_floor", "round_prefer_ceil", "floor", "ceil"] {
        add(
            &format!(
                "ResizeNearest{}",
                match rounding {
                    "round_prefer_floor" => "HalfDown",
                    "round_prefer_ceil" => "HalfUp",
                    "floor" => "Floor",
                    _ => "Ceil",
                }
            ),
            sized(
                float(&[1, 1, 4, 6]),
                &[1, 1, 8, 4],
                &[("nearest_mode", s(rounding))],
            ),
        );
    }
}

fn interpolations(add: &mut impl FnMut(&str, Spec)) {
    let cubic = ("mode", s("cubic"));
    let linear = ("mode", s("linear"));
    let antialias = ("antialias", i(1));
    let up = [1.0, 1.0, 2.0, 1.5];
    let down = [1.0, 1.0, 0.6, 0.4];
    add(
        "ResizeCubic",
        scaled(float(&[1, 1, 4, 4]), &up, std::slice::from_ref(&cubic)),
    );
    add(
        "ResizeCubicExcluding",
        scaled(
            float(&[1, 1, 4, 4]),
            &up,
            &[
                cubic.clone(),
                ("cubic_coeff_a", f(-0.5)),
                ("exclude_outside", i(1)),
            ],
        ),
    );
    add(
        "ResizeLinearAntialias",
        scaled(
            float(&[1, 1, 5, 8]),
            &down,
            &[linear.clone(), antialias.clone()],
        ),
    );
    add(
        "ResizeAntialiasExcluding",
        scaled(
            float(&[1, 1, 5, 8]),
            &down,
            &[linear.clone(), antialias.clone(), ("exclude_outside", i(1))],
        ),
    );
    add(
        "ResizeCubicAntialias",
        scaled(float(&[1, 1, 5, 8]), &down, &[cubic, antialias]),
    );
    add(
        "ResizeLinear3D",
        scaled(
            float(&[1, 1, 2, 3, 2]),
            &[1.0, 1.0, 2.0, 2.0, 2.0],
            std::slice::from_ref(&linear),
        ),
    );
    add(
        "ResizeHalf",
        over_halves(
            scaled(
                float(&[1, 1, 3, 3]),
                &[1.0, 1.0, 2.0, 2.0],
                std::slice::from_ref(&linear),
            ),
            &["A"],
        ),
    );
    add(
        "ResizeInteger",
        Spec::new(
            &[("A", int64(&[1, 1, 2, 2], &[1, 8, -6, 3]))],
            vec![
                node("Cast", &["A"], &["N"], &[to(INT32)]),
                node("Resize", &["N", "", "F"], &["R"], &[linear]),
                node("Cast", &["R"], &["Y"], &[to(FLOAT)]),
            ],
        )
        .inits(&[("F", floats(&[4], &[1.0, 1.0, 2.0, 2.0]))])
        .opset(19),
    );
}

fn sizes(add: &mut impl FnMut(&str, Spec)) {
    let axes = ("axes", ints(&[3, -2]));
    let linear = ("mode", s("linear"));
    add(
        "ResizeAxes",
        sized(
            float(&[1, 2, 3, 4]),
            &[6, 5],
            &[axes.clone(), linear.clone()],
        ),
    );
    for (name, policy) in [("NotLarger", "not_larger"), ("NotSmaller", "not_smaller")] {
        add(
            &format!("Resize{name}"),
            // onnxruntime misreads axes listed out of order here.
            sized(
                float(&[1, 1, 3, 5]),
                &[7, 8],
                &[
                    ("axes", ints(&[2, 3])),
                    linear.clone(),
                    ("keep_aspect_ratio_policy", s(policy)),
                ],
            ),
        );
    }
}

fn before_11(add: &mut impl FnMut(&str, Spec)) {
    let grown = [1.0, 1.0, 2.0, 1.5];
    let shrunk = [1.0, 1.0, 0.5, 0.6];
    for (name, op, opset, scales) in [
        ("ResizeBefore11", "Resize", 10, grown),
        ("ResizeBefore11Shrinking", "Resize", 10, shrunk),
        ("Upsample", "Upsample", 9, grown),
    ] {
        for (suffix, mode) in [("", "nearest"), ("Linear", "linear")] {
            add(
                &format!("{name}{suffix}"),
                Spec::new(
                    &[("A", float(&[1, 1, 4, 5]))],
                    one(op, &["A", "S"], &[("mode", s(mode))]),
                )
                .inits(&[("S", floats(&[4], &scales))])
                .opset(opset),
            );
        }
    }
    add(
        "UpsampleBefore9",
        Spec::new(
            &[("A", float(&[1, 1, 2, 3]))],
            one(
                "Upsample",
                &["A"],
                &[("scales", Attr::Floats(grown.to_vec()))],
            ),
        )
        .opset(8),
    );
}

fn grids(add: &mut impl FnMut(&str, Spec)) {
    let aligned = ("align_corners", i(1));
    let affine = |theta: &[i64], size: &[i64], attrs: &[(&str, Attr)]| {
        Spec::new(
            &[("A", float(theta))],
            one("AffineGrid", &["A", "Z"], attrs),
        )
        .inits(&[("Z", int64(&[size.len() as i64], size))])
        .opset(20)
    };
    add("AffineGrid", affine(&[2, 2, 3], &[2, 1, 3, 4], &[]));
    add(
        "AffineGridAligned",
        affine(&[2, 2, 3], &[2, 1, 3, 4], std::slice::from_ref(&aligned)),
    );
    add(
        "AffineGridAlignedOne",
        affine(&[1, 2, 3], &[1, 1, 1, 4], std::slice::from_ref(&aligned)),
    );
    add("AffineGrid3D", affine(&[1, 3, 4], &[1, 1, 2, 3, 2], &[]));

    // Positions inside, on an edge, and past each side.
    let places = [
        -0.9, 0.3, 0.2, -0.45, 0.0, 0.0, 1.0, 1.0, -1.0, -1.0, 1.3, -0.2, -2.6, 0.7, 0.4, 3.1,
    ];
    let sampled = |grid: &[f64], attrs: &[(&str, Attr)]| {
        Spec::new(
            &[
                ("A", float(&[1, 2, 3, 4])),
                ("G", floats(&[1, 2, 4, 2], grid)),
            ],
            one("GridSample", &["A", "G"], attrs),
        )
        .opset(20)
    };
    for (kind, mode) in [
        ("Linear", "linear"),
        ("Nearest", "nearest"),
        ("Cubic", "cubic"),
    ] {
        for (outside, padding) in [
            ("", "zeros"),
            ("Border", "border"),
            ("Reflection", "reflection"),
        ] {
            for corners in [false, true] {
                let mut attrs = vec![("mode", s(mode)), ("padding_mode", s(padding))];
                if corners {
                    attrs.push(aligned.clone());
                }
                let spec = sampled(&places, &attrs);
                add(
                    &format!(
                        "GridSample{kind}{outside}{}",
                        if corners { "Aligned" } else { "" }
                    ),
                    if mode == "cubic" {
                        spec.summed_within(SAMPLED)
                    } else {
                        spec
                    },
                );
            }
        }
    }
    add(
        "GridSample3D",
        Spec::new(
            &[
                ("A", float(&[2, 1, 2, 3, 2])),
                (
                    "G",
                    floats(
                        &[2, 1, 1, 2, 3],
                        &[
                            0.1, -0.3, 0.5, -0.8, 0.9, 0.2, 0.0, 0.4, -0.6, 1.2, -0.1, 0.3,
                        ],
                    ),
                ),
            ],
            one("GridSample", &["A", "G"], &[]),
        )
        .opset(20),
    );
    add(
        "GridSampleBefore20",
        Spec::new(
            &[
                ("A", float(&[1, 1, 3, 3])),
                ("G", floats(&[1, 1, 2, 2], &[0.1, -0.3, 0.5, 0.8])),
            ],
            one("GridSample", &["A", "G"], &[("mode", s("bilinear"))]),
        )
        .opset(16),
    );
}
