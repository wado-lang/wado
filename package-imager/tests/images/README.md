# Image decoder test data

Files the decoders read, and the images they hold, each byte written as two
hexadecimal digits and each row of an image as a line.

## `checkerboard`

The files and images of ONNX's own backend tests, from
[onnx/onnx](https://github.com/onnx/onnx), licensed under the Apache License
2.0. They are the arrays of
`onnx/backend/test/case/node/_image_decoder_data.py` at commit
`df383744b47146cf16417bf9e55eb902d0a21c6d`, 32 by 32 pixels.

- `checkerboard.<format>.hex` is a file.
- `checkerboard.rgb.hex` is what the files of the lossless formats hold.
- `checkerboard-jpeg.rgb.hex` is what the JPEG holds.
- `checkerboard-webp.rgb.hex` is what the WebP holds.

## `gradient`

JPEG files of one drawn image of 19 by 13 pixels, and that image as
libjpeg-turbo 2.1.5 decodes each. libjpeg-turbo wrote `gradient-refined`, a
progressive file whose scans add bits to the coefficients of earlier ones. The
Rust crate `jpeg-encoder` 0.6.1 wrote the others:

- `422`, `440`, `420` and `411` are named for the chroma they subsample.
- `restart` has a marker between its two MCUs, each of all three components.
- `progressive` is progressive, with a marker after every three MCUs.
- `gray` has one component.

## WebP

Files, and what libwebp 1.5.0 decodes each to. libwebp wrote `waves-lossy`,
`waves-coarse` (at quality 5), `waves-lossless` and `stripes-indexed`, from
drawn images of 37 by 35 pixels.

libwebp 1.3.2 wrote these, as the best of what it tries:

- `grains-<n>` have `n` colors in no order, over 37 by 35 pixels. Each has a color
  table: eight pixels share a byte in the first, and two in the second.
- `averages` is an image of 64 by 96 pixels in three bands. Most pixels of each
  are what a predictor makes of the pixels before them: 6, then 9, then 10.

The others are streams drawn at random, which reach what an encoder seldom
writes:

- `random-simple`, `random-normal` and `random-shifted` are lossy. They have
  the simple loop filter with segments, the normal one with segments, and the
  normal one with its level shifted by how a macroblock is predicted.
- `random-quantized` and `random-unfiltered` are lossy. A segment of the first
  has a quantizer beyond the table, which a delta brings back. The second has a
  filter level of 0, and shifts it.
- `random-lossless-<n>` draw the transforms and their order, the predictors,
  the color cache, the backward references and the groups of prefix codes.

## TIFF

`samples-<kind>` are files libtiff 4.7.0 wrote, and the images of 21 by 19 pixels
they were drawn from:

- `bilevel` has 1-bit samples of which 0 is white, in PackBits.
- `deep` has 16-bit samples as differences, in tiles and LZW.
- `planar` has each color and an opacity in a plane of its own, as differences in
  LZW.
- `palette` has 4-bit samples, in tiles and Deflate.

## JPEG 2000

`fading-<kind>.jp2` are files `opj_compress` of OpenJPEG 2.5.4 wrote from one
drawn image of 40 by 30 pixels, and `fading-<kind>.rgb` what `opj_decompress`
reads from each. OpenJPEG 2.5.0 wrote `bypass` and `edges`. `fading.rgb` is the
image itself, which `tiles`, `styles` and `bypass` keep.

- `tiles` has tiles, precincts, three layers and markers around each packet, from
  an offset on the reference grid.
- `styles` has every style of the coding passes at once: the arithmetic coder
  bypassed, its contexts reset, each pass terminated, contexts that look no
  further down, and segmentation symbols.
- `bypass` has the arithmetic coder bypassed, and no other style.
- `edges` is the upper left 17 by 17 pixels at an odd offset on the reference
  grid. Its tiles of 8 by 8 leave one row and one column in the last ones.
- `progressions` changes the order of its packets halfway, and leaves some out.
- `irreversible` has the irreversible transformations, in two layers.
- `region` has its first component shifted as a region of interest, and the colors
  sYCC.
- `subsampled` has half as many samples of the chroma along each axis, and the
  colors sYCC.
- `deep` has gray samples of 12 bits.
