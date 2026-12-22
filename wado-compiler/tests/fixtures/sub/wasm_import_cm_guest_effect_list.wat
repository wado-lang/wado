;; A component whose guest effect takes two lists of numbers, which its consumer
;; reads as views. `ask` hands over the bytes 1, 2, 3 and the floats 0.5, 1.5.
(component
  (import "wado:lists/host@0.1.0" (instance $host
    (export "weigh" (func
      (param "data" (list u8)) (param "weights" (list f32)) (result u32)))))
  (alias export $host "weigh" (func $weigh))
  (core module $mem
    (memory (export "memory") 1)
    (data (i32.const 0) "\01\02\03\00\00\00\00\3f\00\00\c0\3f"))
  (core instance $mem_i (instantiate $mem))
  (alias core export $mem_i "memory" (core memory $memory))
  (core func $weigh_lowered (canon lower (func $weigh) (memory $memory)))
  (core instance $host_core (export "weigh" (func $weigh_lowered)))
  (core module $m
    (import "host" "weigh" (func $weigh (param i32 i32 i32 i32) (result i32)))
    (func (export "ask") (result i32)
      i32.const 0
      i32.const 3
      i32.const 4
      i32.const 2
      call $weigh)
  )
  (core instance $i (instantiate $m (with "host" (instance $host_core))))
  (func $ask (result u32) (canon lift (core func $i "ask")))
  (instance $scale (export "ask" (func $ask)))
  (export "wado:lists/scale@0.1.0" (instance $scale))
)
