;; A component whose interface `wado:test/gauges` exports a resource with a
;; destructor and an ordinary method named `drop`, taking the handle by borrow.
;; `drops` counts what the destructor ran and `calls` what the method did.
(component
  (core module $m
    (global $drops (mut i32) (i32.const 0))
    (global $calls (mut i32) (i32.const 0))
    (func (export "dtor") (param i32)
      global.get $drops
      i32.const 1
      i32.add
      global.set $drops)
    (func (export "drop") (param i32)
      global.get $calls
      i32.const 1
      i32.add
      global.set $calls)
    (func (export "drops") (result i32)
      global.get $drops)
    (func (export "calls") (result i32)
      global.get $calls)
  )
  (core instance $i (instantiate $m))
  (alias core export $i "dtor" (core func $dtor))
  (type $gauge (resource (rep i32) (dtor (core func $dtor))))
  (core func $new (canon resource.new $gauge))
  (func $ctor (param "start" u32) (result (own $gauge))
    (canon lift (core func $new)))
  (func $drop (param "self" (borrow $gauge))
    (canon lift (core func $i "drop")))
  (func $drops (result u32)
    (canon lift (core func $i "drops")))
  (func $calls (result u32)
    (canon lift (core func $i "calls")))
  (component $shim
    (import "import-type-gauge" (type $imported (sub resource)))
    (import "import-ctor" (func $ctor (param "start" u32) (result (own $imported))))
    (import "import-drop" (func $drop (param "self" (borrow $imported))))
    (import "import-drops" (func $drops (result u32)))
    (import "import-calls" (func $calls (result u32)))
    (export $exported "gauge" (type $imported))
    (export "[constructor]gauge" (func $ctor)
      (func (param "start" u32) (result (own $exported))))
    (export "[method]gauge.drop" (func $drop)
      (func (param "self" (borrow $exported))))
    (export "drops" (func $drops) (func (result u32)))
    (export "calls" (func $calls) (func (result u32)))
  )
  (instance $c (instantiate $shim
    (with "import-type-gauge" (type $gauge))
    (with "import-ctor" (func $ctor))
    (with "import-drop" (func $drop))
    (with "import-drops" (func $drops))
    (with "import-calls" (func $calls))
  ))
  (export "wado:test/gauges@0.1.0" (instance $c))
)
