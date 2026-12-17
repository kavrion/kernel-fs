# Cómo probar

Detalle canónico: [`tecnica/03-errores-tests-limites.md`](tecnica/03-errores-tests-limites.md) §tests.

La suite de host suma **336 tests** (incluidos `lo`/`eth0` en sysfs,
`/proc/<pid>/ns/{mnt,uts}` en procfs y `tty0` en devtmpfs).

```bash
cargo test -p kernel-fs --offline
cargo check -p kernel-fs --offline
```
