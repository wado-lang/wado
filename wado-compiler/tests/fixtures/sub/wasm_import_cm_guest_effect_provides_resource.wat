;; A component that imports a package's default interface (`wado:host/host`),
;; which its consumer provides as a guest effect, and exports an interface that
;; defines a resource and hands it out: `make` wraps what `get` answers in a
;; `box`, `find` does the same as an option, and `[method]box.value` reads it
;; back.
(component
  (import "wado:host/host@0.1.0" (instance $host
    (export "get" (func (result u32)))))
  (alias export $host "get" (func $get))
  (core func $get_lowered (canon lower (func $get)))
  (type $box (resource (rep i32)))
  (core func $new (canon resource.new $box))
  (core instance $imports
    (export "get" (func $get_lowered))
    (export "new" (func $new)))
  (core module $m
    (import "" "get" (func $get (result i32)))
    (import "" "new" (func $new (param i32) (result i32)))
    (memory (export "memory") 1)
    (func $make (export "make") (result i32)
      call $get
      call $new)
    (func (export "find") (result i32)
      i32.const 0
      i32.const 1
      i32.store
      i32.const 4
      call $make
      i32.store
      i32.const 0)
    (func (export "value") (param i32) (result i32)
      local.get 0)
  )
  (core instance $i (instantiate $m (with "" (instance $imports))))
  (alias core export $i "memory" (core memory $memory))
  (type $option_box (option (own $box)))
  (func $make (result (own $box)) (canon lift (core func $i "make")))
  (func $find (result $option_box)
    (canon lift (core func $i "find") (memory $memory)))
  (func $value (param "self" (borrow $box)) (result u32)
    (canon lift (core func $i "value")))
  (component $shim
    (import "import-type-box" (type $imported (sub resource)))
    (type $option_imported (option (own $imported)))
    (import "import-make" (func $make (result (own $imported))))
    (import "import-find" (func $find (result $option_imported)))
    (import "import-value" (func $value (param "self" (borrow $imported)) (result u32)))
    (export $exported "box" (type $imported))
    (type $option_exported (option (own $exported)))
    (export "make" (func $make) (func (result (own $exported))))
    (export "find" (func $find) (func (result $option_exported)))
    (export "[method]box.value" (func $value)
      (func (param "self" (borrow $exported)) (result u32)))
  )
  (instance $c (instantiate $shim
    (with "import-type-box" (type $box))
    (with "import-make" (func $make))
    (with "import-find" (func $find))
    (with "import-value" (func $value))
  ))
  (export "wado:calc/boxes@0.1.0" (instance $c))
)
