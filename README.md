# Sush

Sush is a cross-platform shell written in Rust. It aims to provide a consistent
command language on Windows, macOS, Linux, the BSD family, Solaris-family
systems, HarmonyOS NEXT, and other Rust-supported platforms, on every
architecture those systems support.

## Status

The project is under active development. Build instructions and a feature
overview will be expanded as the implementation stabilizes.

## Building

```sh
cargo build --release
```

The binary is written to `target/release/sush` (`sush.exe` on Windows).

## License

Sush is distributed under the MIT License. See [LICENSE](LICENSE).
