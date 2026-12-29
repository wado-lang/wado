//! The cases of the operators that pool the regions of an image.

use loam_oracle::model::Attr;

use super::image::SAMPLED;
use super::{Elements, Named, Spec, T, Values, f, float, floats, i, int64, ints, named, one, s};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    roi_align(add);
    max_roi_pool(add);
}

fn roi_align(add: &mut impl FnMut(&str, Spec)) {
    // Inside the image, past its start, past its end, and of no size.
    let regions = [
        0.5, 1.0, 5.0, 6.5, -3.0, -2.0, 4.0, 3.0, 4.0, 5.0, 12.0, 11.0, 2.0, 3.0, 2.0, 3.0,
    ];
    let sampled = |ratio: i64, opset: i64, attrs: &[(&str, Attr)]| {
        let mut given = vec![
            ("output_height", i(2)),
            ("output_width", i(3)),
            ("sampling_ratio", i(ratio)),
        ];
        given.extend_from_slice(attrs);
        Spec::new(
            &[
                ("A", float(&[2, 2, 6, 7])),
                ("R", floats(&[4, 4], &regions)),
                ("I", int64(&[4], &[0, 1, 1, 0])),
            ],
            one("RoiAlign", &["A", "R", "I"], &given),
        )
        .opset(opset)
    };
    let aligned = |opset: i64, attrs: &[(&str, Attr)]| sampled(2, opset, attrs);
    add("RoiAlign", aligned(16, &[]));
    add(
        "RoiAlignUnshifted",
        aligned(
            16,
            &[("coordinate_transformation_mode", s("output_half_pixel"))],
        ),
    );
    add("RoiAlignScaled", aligned(16, &[("spatial_scale", f(0.5))]));
    add("RoiAlignMax", aligned(16, &[("mode", s("max"))]));
    add("RoiAlignBefore16", aligned(10, &[]));
    // A sample of this region stands on the image's far edge exactly, where one
    // rounded a step past it would read 0.
    let to_edge = [
        ("output_height", i(3)),
        ("output_width", i(1)),
        ("sampling_ratio", i(3)),
    ];
    let mut edge = aligned(16, &[]);
    edge.inputs = named(&[
        ("A", float(&[1, 1, 6, 7])),
        ("R", floats(&[1, 4], &[0.0, 0.0, 3.0, 9.0])),
        ("I", int64(&[1], &[0])),
    ]);
    edge.nodes = one("RoiAlign", &["A", "R", "I"], &to_edge);
    add("RoiAlignEdge", edge);
    // As many samples as each region is long, of which these differ.
    let adaptive = |opset: i64, attrs: &[(&str, Attr)]| sampled(0, opset, attrs);
    add("RoiAlignAdaptive", adaptive(16, &[]).counted());
    add(
        "RoiAlignAdaptiveUnshifted",
        adaptive(
            16,
            &[("coordinate_transformation_mode", s("output_half_pixel"))],
        )
        .counted(),
    );
    // The greatest sample keeps the rounding of its position, which an average
    // of the samples spreads.
    add(
        "RoiAlignAdaptiveMax",
        adaptive(16, &[("mode", s("max"))])
            .counted()
            .summed_within(SAMPLED),
    );
}

fn max_roi_pool(add: &mut impl FnMut(&str, Spec)) {
    let pooled = |a: T, shape: &[i64], regions: &[f64], attrs: &[(&str, Attr)]| {
        let mut given = vec![("pooled_shape", ints(shape))];
        given.extend_from_slice(attrs);
        Spec::new(
            &[
                ("A", a),
                ("R", floats(&[regions.len() as i64 / 5, 5], regions)),
            ],
            one("MaxRoiPool", &["A", "R"], &given),
        )
    };
    let regions = [
        0.0, 1.0, 1.0, 5.0, 4.0, 1.0, 0.0, 0.0, 6.0, 5.0, 1.0, 2.4, 3.6, 2.6, 4.4, 0.0, 4.0, 3.0,
        9.0, 8.0, 1.0, -1.0, -3.0, 5.0, 4.0,
    ];
    add(
        "MaxRoiPool",
        pooled(float(&[2, 2, 6, 7]), &[2, 3], &regions, &[]),
    );
    add(
        "MaxRoiPoolScaled",
        pooled(
            float(&[2, 2, 6, 7]),
            &[3, 2],
            &regions,
            &[("spatial_scale", f(0.5))],
        ),
    );
    // Each bin's greatest element is its last. onnxruntime divides the 57 rows
    // into bins in f32, whose rounding carries the last bin past the region.
    let rising: Vec<f64> = (0..60).map(f64::from).collect();
    add(
        "MaxRoiPoolLong",
        pooled(
            floats(&[1, 1, 60, 1], &rising),
            &[7, 1],
            &[0.0, 0.0, 0.0, 0.0, 56.0],
            &[],
        )
        .exact(last_rows_exact),
    );
}

/// The last row of each seventh of a region of 57 rows.
fn last_rows_exact(_: &Spec, _: &Named) -> Values {
    Values {
        dims: vec![1, 1, 7, 1],
        data: Elements::Float(
            (1..=7i32)
                .map(|bin| f64::from((bin * 57 + 6) / 7 - 1))
                .collect(),
        ),
    }
}
