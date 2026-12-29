# pwr-toolkit

The "batteries-included" toolkit for system-wide power consumption analysis and fine optimization.

- **[`pwrtop`](crates/pwrtop)**: a live view in the style of btop. Watts per SoC part, core, process and app. Works now.
- **[`pwr-toolkit`](crates/pwr-toolkit)**: the `pwr` command, for recording power use and measuring what each power setting really saves. In development; so far it only contains the live view.

![The live view of pwrtop](crates/pwrtop/screenshots/processes.png)

**Supported hardware:** Linux on laptops with a 12-core AMD "Strix Point" chip, such as the Ryzen AI 9 HX 370. It is tested on one machine, an ASUS Zenbook S 16 (UM5606WA). On any other processor `pwrtop` stops with a message instead of showing wrong numbers. More AMD and Intel hardware is planned.

## Build

```sh
cargo build --release
sudo ./target/release/pwrtop
```

It needs Rust 1.88 or newer.

## License

[Apache-2.0](LICENSE)
