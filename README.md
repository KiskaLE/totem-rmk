### Requirements

Install Rust
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

Install flip-link, probe-rs and cargo-make

# Install flip-link

cargo install flip-link cargo-make

# Install probe-rs using scripts

# Linux, macOS

curl --proto '=https' --tlsv1.2 -LsSf https://github.com/probe-rs/probe-rs/releases/latest/download/probe-rs-tools-installer.sh | sh

# Windows

irm https://github.com/probe-rs/probe-rs/releases/latest/download/probe-rs-tools-installer.ps1 | iex

### Build firmware

cargo make uf2 --release
