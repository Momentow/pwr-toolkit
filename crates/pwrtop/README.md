# pwrtop

A live view of where your laptop's power goes, in the style of btop.

- Power of the whole laptop on battery, and its split into CPU cores, GPU, NPU, other SoC parts and everything outside the SoC
- Power per core, and estimates per process and per app
- State of the screen, SSD, Wi-Fi, USB and other devices
- Uses the color theme you set in btop

**Supported hardware:** Linux on AMD laptops whose driver provides `gpu_metrics` version 3.0. It is developed and tested on one machine, an ASUS Zenbook S 16 with a Ryzen AI 9 HX 370, and the core layout is still fixed to that chip. More AMD and Intel hardware is planned.

## Use

```sh
pwrtop                           # CPU numbers are firmware estimates
sudo "$(command -v pwrtop)"      # exact CPU counters
pwrtop --once                    # 12 s measurement as plain text
```

| Key | Does |
|---|---|
| `q` | quit |
| `g` | switch between processes and apps |
| `←` `→` | sort by total, CPU or GPU |
| `↑` `↓` `PgUp` `PgDn` | scroll |
| `+` `-` | update interval |

The first start creates `~/.config/pwrtop/pwrtop.conf`. Set `color_theme` there to use another btop theme than btop itself.

## License

Apache-2.0
