# Third-Party Licenses

`openblink-cli` statically links the [mruby](https://github.com/mruby/mruby)
libraries to compile Ruby source into mruby bytecode (`.mrb`). The compiler
uses the Prism parser. These notices are distributed alongside every released
binary.

| Component | License | Files |
|-----------|---------|-------|
| mruby | MIT (with the additional notes in `LEGAL`) | [`mruby/LICENSE`](./mruby/LICENSE), [`mruby/LEGAL`](./mruby/LEGAL) |
| mruby compiler (mruby-compiler-prism / mruby-compiler2) | MIT | [`mruby/mruby-compiler-LICENSE`](./mruby/mruby-compiler-LICENSE) |
| Prism | MIT | [`prism/LICENSE.md`](./prism/LICENSE.md) |

The mruby source is pinned under `vendor/mruby`, and Prism is pinned in its
nested submodule at `vendor/mruby/mrbgems/mruby-compiler/lib/prism`. The files in
this directory are copies of the upstream notices.

## Rust dependencies

The remaining dependencies are pulled from crates.io and are licensed under
permissive terms (predominantly `MIT OR Apache-2.0`). The locked `btleplug`
crate declares `MIT OR Apache-2.0 OR BSD-3-Clause` (written with slashes in its
manifest). To inspect the declared licenses and resolved package graph from
the repository root:

```sh
cargo metadata --locked --format-version 1
```
