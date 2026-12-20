# tmee
## Development

- Requires macOS 26+ on Apple Silicon with the Command Line Tools (`xcode-select --install`); full Xcode is not needed.
- Install Rust via [rustup](https://rustup.rs); the pinned toolchain is picked up from `rust-toolchain.toml`.
- `cargo build --workspace` builds the `TmeeKit` Swift package (`macos/TmeeKit`) and links it into `tmee-capture`.
- `cargo test --workspace` runs the test suite.
