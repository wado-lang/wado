;; A component whose resource's destructor calls the guest effect it imports
;; (`test:drops/log`), so the call back into the consumer comes while the
;; consumer drops the handle.
(component
  (import "test:drops/log@0.1.0" (instance $log
    (export "dropped" (func (param "id" u32)))))
  (alias export $log "dropped" (func $dropped_fn))
  (core func $dropped_lowered (canon lower (func $dropped_fn)))
  (core instance $imports
    (export "dropped" (func $dropped_lowered)))
  (core module $m
    (import "host" "dropped" (func $dropped (param i32)))
    (func (export "dtor") (param i32)
      local.get 0
      call $dropped)
  )
  (core instance $i (instantiate $m (with "host" (instance $imports))))
  (alias core export $i "dtor" (core func $dtor))
  (type $box (resource (rep i32) (dtor (core func $dtor))))
  (core func $new (canon resource.new $box))
  (func $make (param "id" u32) (result (own $box))
    (canon lift (core func $new)))
  (component $shim
    (import "import-type-box" (type $imported (sub resource)))
    (import "import-make" (func $make (param "id" u32) (result (own $imported))))
    (export $exported "box" (type $imported))
    (export "make" (func $make)
      (func (param "id" u32) (result (own $exported))))
  )
  (instance $c (instantiate $shim
    (with "import-type-box" (type $box))
    (with "import-make" (func $make))
  ))
  (export "test:drops/boxes@0.1.0" (instance $c))
)
