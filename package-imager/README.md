# Imager

Imager decodes image files, and encodes PNG. A file that breaks its format
gives an `ImageError`, never a panic.

<!-- {"source": "./tests/readme_convert_test.wado"} -->

```wado
use fs from "core:fs";
use { Preopens } from "core:fs";
use { decode, encode_png } from "wado-lang:imager";

/// Write the image in the file `from`, of any format, to the file `to` as a PNG.
fn convert(from: String, to: String) -> Result<(), String> with Preopens {
    let file = fs::read(from).map_err(&|e| `${e}`)?;
    let image = decode(&file).map_err(&|e| `${from}: ${e}`)?;
    return fs::write(to, &encode_png(&image)).map_err(&|e| `${e}`);
}
```

## Images

An `Image` has a width, a height, a `color` and the `samples` of its pixels: rows
from the top, and the samples of a pixel together. Its `color` says what they
are: `Gray`, `GrayAlpha`, `Rgb` or `Rgba`. The colors are not multiplied by the
alpha.

The samples have the depth of the file: `Samples::U16` where the file has more
than 8 bits a sample, and else `Samples::U8`. A program that works in one depth
calls `samples.to_u8()` or `samples.to_u16()`, whatever the file has. `to_u8`
rounds a sample of 16 bits to the nearest, and `to_u16` loses nothing.

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { Color, Image, ImageError, Samples, decode, encode_png } from "wado-lang:imager";

/// A PNG file of the image `file` holds, in 8 bits, its colors inverted.
fn negative(file: &ByteList) -> Result<ByteList, ImageError> {
    let image = decode(&file)?;
    let mut bytes = image.samples.to_u8();
    let channels = image.color.channels();
    let colors = if image.color.has_alpha() { channels - 1 } else { channels };
    for let y of 0..<image.height {
        for let x of 0..<image.width {
            let at = image.index_of(x, y);
            for let i of at..<at + colors {
                bytes[i] = 255 - bytes[i];
            }
        }
    }
    return Result::Ok(encode_png(&Image { ..image, samples: Samples::U8(bytes) }));
}

test {
    let file: ByteList = b"P5 1 2 255\n\x10\x20";  // a gray image of Netpbm, 1 by 2
    let image = decode(&negative(&file).unwrap()).unwrap();
    assert image == Image { width: 1, height: 2, color: Color::Gray, samples: Samples::U8([0xEF, 0xDF]) };

    assert negative(&b"GIF89a") matches { Err(_::UnknownFormat) };
}
```

An image is turned as its file says that it is to be shown, so a photo that a
phone took on its side is upright. The orientation is that of a TIFF, or of the
Exif in a JPEG, a PNG or a WebP.

Color profiles and gamma are not applied, and not kept: the colors are the file's
own numbers.

## Formats

| Format    | Function          | Decodes                                                                                               |
| --------- | ----------------- | ----------------------------------------------------------------------------------------------------- |
| BMP       | `decode_bmp`      | 1 to 32 bits a pixel, run lengths, bit masks with an alpha                                            |
| JPEG      | `decode_jpeg`     | sequential and progressive, 8 bits, gray and three colors                                             |
| JPEG 2000 | `decode_jpeg2000` | JP2 files and bare codestreams of Part 1, to 16 bits, palettes, alpha                                 |
| Netpbm    | `decode_netpbm`   | PBM, PGM and PPM, raw and plain, to 16 bits                                                           |
| PNG       | `decode_png`      | every color type, depth and interlacing, `tRNS`                                                       |
| TIFF      | `decode_tiff`     | the first image; gray, RGB and palette to 16 bits, strips and tiles, PackBits, LZW and Deflate, alpha |
| WebP      | `decode_webp`     | lossy and lossless, alpha                                                                             |

Among what Imager does not decode are GIF, AVIF, JPEG XL, an animated WebP and a
JPEG of the colors CMYK. [`TODO.md`](./TODO.md) lists the rest.

`decode` tells the format by the first bytes, as `format_of` does, and so brings
every decoder into the program. A program that reads one format calls its
function instead.

`encode_png` writes an image of either depth and any color as it is. An image that
a program puts together itself is to have width times height times channels
`samples`: `encode_png` traps on any other number, as it does on an image without
pixels.

## Errors

- `UnknownFormat`: the file begins as none of the formats, or not as the one
  whose function was called.
- `Malformed`: the file breaks its format, or ends early.
- `Unsupported`: the file is of a kind that Imager does not decode, which the
  error names.
- `TooLarge`: decoding the image takes more memory or time than the caller allows,
  or it has more than 268 million pixels.

## Untrusted files

Imager may be given files from anyone. A malicious one gets an error, not a panic
or a hang. A few bytes can ask for any amount of memory or time, so every decoder
takes a limit, `decode(&file, max_bytes)`, and gives `TooLarge` before it
goes past it.

`max_bytes` is about the bytes of the image: width times height times channels,
and twice that for samples of 16 bits. The default, `DEFAULT_MAX_BYTES`, is
256 MiB. It is a guide, not an exact count. A large JPEG 2000 may need a limit
above its own bytes, by a quarter or so.

A decoder takes several times the bytes of the image while it runs. An image at
the default limit fits in the 4 GiB that wasmtime gives a heap, and takes from
seconds to minutes. State a lower limit for a service, and where the host gives
less memory, or it traps.
