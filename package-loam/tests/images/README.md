# ONNX image decoder test data

The files and images ONNX's backend tests give `ImageDecoder`, from
[onnx/onnx](https://github.com/onnx/onnx), licensed under the Apache License
2.0. They are the arrays of
`onnx/backend/test/case/node/_image_decoder_data.py` at commit
`df383744b47146cf16417bf9e55eb902d0a21c6d`, each byte written as two hexadecimal
digits.

`checkerboard.rgb.hex` is the image itself, 32 rows of 32 pixels, a row to a
line. `checkerboard.<format>.hex` is a file that holds it.
