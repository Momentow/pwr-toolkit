# pwrtop

A live view of where your laptop's power goes, in the style of btop.

![Live view with processes](screenshots/processes.png)

- Power of the whole laptop on battery, and its split into CPU cores, GPU, NPU, other SoC parts and everything outside the SoC
- Power per core, and estimates per process and per app
- State of the screen, SSD, Wi-Fi, USB and other devices
- Uses the color theme you set in btop

**Supported hardware:** Linux on laptops with a 12-core AMD "Strix Point" chip, such as the Ryzen AI 9 HX 370. It is tested on one machine, an ASUS Zenbook S 16 (UM5606WA). On any other processor `pwrtop` stops with a message instead of showing wrong numbers. More AMD and Intel hardware is planned.

## Install

```sh
cargo install pwrtop
```

This needs Rust 1.88 or newer.

## Use

```sh
pwrtop                           # CPU numbers are firmware estimates
sudo "$(command -v pwrtop)"      # exact CPU counters
pwrtop --once                    # 12 s measurement as plain text
```

| Key | Does |
|---|---|
| `q` `Esc` | quit |
| `g` | switch between processes and apps |
| `←` `→` | sort by total, CPU or GPU |
| `↑` `↓` `PgUp` `PgDn` `Home` | scroll |
| `+` `-` | update interval |

Press `g` to see apps instead of processes:

![Live view with apps](screenshots/apps.png)

## What the numbers mean

- **Whole laptop** comes from the battery gauge, so it is known only on battery. On the charger you see the power of the SoC (the processor chip) alone.
- The gauge gives a mean over about 10 seconds. The value needs about 20 seconds to settle after the start, and 10 to 20 seconds to come back after unplugging the charger.
- **Outside SoC** is the rest: screen, SSD, Wi-Fi, lights and losses. No sensor splits it, so `pwrtop` shows the state of these devices without watts. The one exception is an upper limit for the one SSD model it knows.
- Power per process and per app is an **estimate** from CPU and GPU time. Power that belongs to none of them has its own row.
- `pwrtop` never changes a system setting.

## Colors

The first start of the live view creates `~/.config/pwrtop/pwrtop.conf`. Set `color_theme` there to use another btop theme than btop itself.

## License

Apache-2.0
