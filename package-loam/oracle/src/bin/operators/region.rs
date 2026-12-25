//! The cases of the operators that pool the regions of an image.

use loam_oracle::model::Attr;

use super::{Spec, T, f, float, floats, i, int64, ints, one, s};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    roi_align(add);
    max_roi_pool(add);
}

fn roi_align(add: &mut impl FnMut(&str, Spec)) {
    // Inside the image, past its start, past its end, and of no size.
    let regions = [
        0.5, 1.0, 5.0, 6.5, -3.0, -2.0, 4.0, 3.0, 4.0, 5.0, 12.0, 11.0, 2.0, 3.0, 2.0, 3.0,
    ];
    let aligned = |opset: i64, attrs: &[(&str, Attr)]| {
        let mut given = vec![
            ("output_height", i(2)),
            ("output_width", i(3)),
            ("sampling_ratio", i(2)),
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
}
