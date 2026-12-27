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
permissive terms (predominantly `MIT OR Apache-2.0`). `btleplug` declares
MIT, Apache-2.0, and BSD-3-Clause as alternatives. A full machine-readable
inventory can be regenerated with
[`cargo-about`](https://github.com/EmbarkStudios/cargo-about) or
[`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny):

```sh
cargo install cargo-about
cargo about generate about.hbs > THIRD_PARTY.html
```
