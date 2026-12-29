# Imager TODO

`decode` gives `ImageError::Unsupported` for each kind below, but where it says
otherwise. An item is finished when the kind decodes.

- A caller cannot limit the size of an image. A small file that states a huge
  one, such as a blank JPEG 2000 in one tile, traps where memory runs out.
- WebP: an animation.
- JPEG: lossless, hierarchical, in arithmetic codes, of 12-bit samples, of the
  colors CMYK, or stating its height after its first scan.
- TIFF:
  - in another compression than PackBits, LZW and Deflate
  - of other colors than gray, RGB and a palette of it
  - of samples that are floats, signed, or of another depth than 1, 2, 4, 8 or
    16 bits
  - of more than 8 bytes a pixel, unless its planes are apart
  - with the predictor of floats, or a `FillOrder` of 2
- JPEG 2000:
  - of samples or a palette that are signed or of more than 16 bits
  - of more than 30 bit-planes in a code-block
  - of other colors than gray, sRGB and sYCC
  - using a later part of its standard
- BMP: a JPEG or a PNG in it, which gives `Malformed`.
- GIF and AVIF, which give `UnknownFormat`.
- Encoding: a palette or less than 8 bits a sample in a PNG, and every other
  format.
