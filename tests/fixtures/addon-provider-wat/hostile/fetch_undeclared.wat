;; Hostile test provider: fetches a channel the package does not declare; returns the host answer
;; Generated from the template in README.md; compile with the wat2wasm example.
(module
  (import "screentra_host_v1" "host_fetch" (func $fetch (param i32 i32) (result i64)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{\"channel\":\"nope\",\"params\":{}}")
  (global $bump (mut i32) (i32.const 4096))
  (func (export "abi_version") (result i32) i32.const 1)
  (func (export "reset") (global.set $bump (i32.const 4096)))
  (func (export "alloc") (param $n i32) (result i32) (local $p i32)
    (local.set $p (global.get $bump))
    (global.set $bump (i32.add (local.get $p) (i32.and (i32.add (local.get $n) (i32.const 7)) (i32.const -8))))
    (local.get $p))
  (func (export "provide") (param i32 i32) (result i64) (call $fetch (i32.const 16) (i32.const 30)))
)
