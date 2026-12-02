;; Hostile test provider: imports WASI (ambient authority); must be refused at load.
(module
  (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (func (export "abi_version") (result i32) i32.const 1)
  (func (export "alloc") (param i32) (result i32) i32.const 1024)
  (func (export "provide") (param i32 i32) (result i64) (i64.const 0)))
