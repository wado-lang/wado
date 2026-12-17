;; A component whose interface `wado:calc/boxes` defines a resource and hands
;; one out as an option: `find` answers a `box` holding 7, and
;; `[method]box.value` reads it back.
(component
  (type $box (resource (rep i32)))
  (core func $new (canon resource.new $box))
  (core instance $imports (export "new" (func $new)))
  (core module $m
    (import "" "new" (func $new (param i32) (result i32)))
    (memory (export "memory") 1)
    (func (export "find") (result i32)
      i32.const 0
      i32.const 1
      i32.store
      i32.const 4
      i32.const 7
      call $new
      i32.store
      i32.const 0)
    (func (export "value") (param i32) (result i32)
      local.get 0)
  )
  (core instance $i (instantiate $m (with "" (instance $imports))))
  (alias core export $i "memory" (core memory $memory))
  (type $option_box (option (own $box)))
  (func $find (result $option_box)
    (canon lift (core func $i "find") (memory $memory)))
  (func $value (param "self" (borrow $box)) (result u32)
    (canon lift (core func $i "value")))
  (component $shim
    (import "import-type-box" (type $imported (sub resource)))
    (type $option_imported (option (own $imported)))
    (import "import-find" (func $find (result $option_imported)))
    (import "import-value" (func $value (param "self" (borrow $imported)) (result u32)))
    (export $exported "box" (type $imported))
    (type $option_exported (option (own $exported)))
    (export "find" (func $find) (func (result $option_exported)))
    (export "[method]box.value" (func $value)
      (func (param "self" (borrow $exported)) (result u32)))
  )
  (instance $c (instantiate $shim
    (with "import-type-box" (type $box))
    (with "import-find" (func $find))
    (with "import-value" (func $value))
  ))
  (export "wado:calc/boxes@0.1.0" (instance $c))
)
