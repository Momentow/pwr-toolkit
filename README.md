# pwr-toolkit

The "batteries-included" toolkit for system-wide power consumption analysis and fine optimization.

- **[`pwrtop`](crates/pwrtop)**: a live view in the style of btop. Watts per SoC part, core, process and app. Works now.
- **[`pwr-toolkit`](crates/pwr-toolkit)**: the `pwr` command, for recording power use and measuring what each power setting really saves. In development; so far it only contains the live view.

**Supported hardware:** Linux on AMD laptops whose driver provides `gpu_metrics` version 3.0. It is developed and tested on one machine, an ASUS Zenbook S 16 with a Ryzen AI 9 HX 370, and the core layout is still fixed to that chip. More AMD and Intel hardware is planned.

## Build

```sh
cargo build --release
sudo ./target/release/pwrtop
```

## License

[Apache-2.0](LICENSE)
