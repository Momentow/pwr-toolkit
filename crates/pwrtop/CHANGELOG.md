# Changelog of pwrtop

## 0.1.0 (2026-12-29)

First release.

- Live view of laptop power in the style of btop: whole laptop, CPU cores, GPU, NPU, other SoC parts and everything outside the SoC
- Power per core, and estimates per process and per app
- State of the screen, SSD, Wi-Fi, USB and other devices
- `--once` prints a 12-second measurement as plain text
- Works without root; with `sudo` it uses exact CPU counters
- Follows the color theme set in btop

Known limits:

- Supports only 12-core AMD "Strix Point" chips, such as the Ryzen AI 9 HX 370, and stops with a message on others
- Without root, the power shown for a single core is a momentary value and jumps
- A change of the charger is noticed after up to about 10 seconds
