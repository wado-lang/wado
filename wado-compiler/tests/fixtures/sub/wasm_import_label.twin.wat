;; A core module whose `pick` answers 1. Its path differs from
;; `wasm_import_label_twin.wat` only where a label flattens `.` and `_`.
(module (func (export "pick") (result i32) i32.const 1))
