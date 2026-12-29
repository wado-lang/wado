# Image decoder test data

A JPEG and what `ImageDecoder` makes of it in the pixel format `Grayscale`, each
byte written as two hexadecimal digits and each row of the image as a line. The
files that test the decoding itself are
[`package-imager`'s](../../../package-imager/tests/images/README.md).

Both are from ONNX's own backend tests, from
[onnx/onnx](https://github.com/onnx/onnx), licensed under the Apache License
2.0. They are the arrays of
`onnx/backend/test/case/node/_image_decoder_data.py` at commit
`df383744b47146cf16417bf9e55eb902d0a21c6d`, 32 by 32 pixels.
