# LED Matrix firmware

Replacement firmware for the Framework Laptop 16 LED Matrix input module (9 × 34 white
LEDs, an RP2040 and an IS31FL3741A driver), forked from
[FrameworkComputer/inputmodule-rs](https://github.com/FrameworkComputer/inputmodule-rs).

What it is for: putting whole frames on the panel quickly, from a web page or any program,
without root on Linux. Compared with the stock firmware:

- **One frame, one command, one panel write.** A draw carries all 306 pixels, and the LED
  driver is written only when what it shows changes. The stock firmware sends a greyscale
  frame as nine column commands plus a "show" command and rewrites the whole panel after
  each of them and on a 32 Hz timer.
- **Three ways in, one behaviour.** The module is a composite USB device with a serial port,
  a USB MIDI port (Web MIDI) and a vendor HID interface (WebHID, or `/dev/hidraw*`). Each is
  a thin framing layer over the same command core, so every command behaves the same on all
  three, with one exception: the bootloader reset is accepted only on the serial port, which
  keeps it out of reach of MIDI software and of web pages using Web MIDI or WebHID.
- **Five commands.** Everything else the stock firmware does (patterns, text, games, startup
  animations, scrolling, debug mode, PWM frequency, the sleep command and its 60 s idle
  timeout, the 1-bit and column draws) is gone.
- **Off when dark.** The LED driver is shut down whenever nothing would be lit: an all-black
  frame, brightness 0, the laptop asleep (its EC pulls the module connector's `SLEEP#` line
  low; early boards that leave the line unconnected are detected at boot and ignore it), or
  USB suspend. The next lit frame turns it back on.

## Commands

A command is an opcode and a fixed-size argument; a reply starts with the opcode it
answers. Bytes after the argument are ignored, since HID pads every command to the report
size.

| Opcode | Command | Argument | Reply |
|---|---|---|---|
| `01` | set brightness | 1 byte, 0–255 | none |
| `02` | bootloader reset (serial only) | none | none: the module reboots into the UF2 bootloader |
| `03` | get brightness | none | `03 <brightness>` |
| `04` | get version | none | `04 <major> <minor> <patch> <pre-release 0/1> <bits per pixel>` |
| `05` | draw | 306 bytes: one per pixel | none |
| | error | | `7F <code> <opcode>`: 1 unknown opcode, 2 too short, 3 not allowed on this transport |

Brightness sets the driver's global current, so it costs one register write and leaves all
grey levels intact. It starts at 51 (20 %), as in the stock firmware, and is not stored.

Replies are not held for a host that does not read them: serial queues up to 128 bytes of
them, and MIDI and HID hold one at a time, so read each reply before asking again.

### The frame

The draw's 306 bytes are the pixels in order: byte `i` is pixel `x + 9·y` (x = 0–8 across,
y = 0–33 down, the same orientation as the stock firmware's draw commands). A byte `c` is a
CIE 1976 lightness, `L* = 100 · c / 255`, so equal steps in code look like equal steps in
brightness, and an 8-bit lightness image, row by row, is the argument as it is. 8-bit sRGB
greys are close to this scale but not equal; `codeFromSrgb` in `web/ledmatrix.js` converts
an sRGB value to a code. The version reply's last byte is the bits per pixel: 8.

The firmware turns a code into the driver's PWM duty through relative luminance, rounded to
the nearest duty (`PWM` in `protocol/src/frame.rs`). The panel's driver has linear, 8-bit
PWM, so one PWM step at the dark end is already 3.5 L*, the width of 9 codes, and the
darkest codes share duties. Codes 0–4 are off, codes 5–13 all show duty 1, and from code
137 up every code has a duty of its own; the 256 codes land on 174 distinct duties. The
firmware does not dither, so two codes that share a duty look the same. A frame with no
code above 4 counts as black and shuts the driver down.

## Transports

All three are in one USB device, `32ac:0020`: interfaces 0–1 serial, 2–3 MIDI, 4 HID.

### Serial (CDC ACM)

Both directions: `4C 4D <length, u16 little-endian> <message>` (`4C 4D` is "LM"). The length
lets a message span any number of USB packets and several messages share one. Bytes that do
not start a valid header are skipped until the next one. Opening or closing the port
discards a half-received message. The baud rate is irrelevant.

The stock firmware's bootloader command is accepted as well, as the stock firmware takes
it: a USB packet holding just `32 AC 02` (or `32 AC 02 00`) while no frame is in progress.
So the vendor's tools can still reboot the module into the bootloader: `inputmodule-control led-matrix
--bootloader`, the Python tool's bootloader and firmware-update commands, and the web tool's
bootloader button. Everything else they send is ignored.

```sh
stty -F /dev/ttyACM0 raw -echo
printf 'LM\x02\x00\x01\x80' > /dev/ttyACM0    # brightness 128
python3 -c 'import sys; sys.stdout.buffer.write(b"LM\x33\x01\x05" + bytes(y * 255 // 33 for y in range(34) for x in range(9)))' > /dev/ttyACM0   # a gradient
printf 'LM\x01\x00\x02' > /dev/ttyACM0        # reboot into the bootloader
```

### MIDI (system exclusive)

Both directions: one message per SysEx, `F0 7D <message packed into 7-bit bytes> F7`. `7D`
is the manufacturer ID MIDI sets aside for non-commercial use. Packing: each group of up to
7 message bytes becomes a byte holding their top bits (bit `j` is the top bit of the group's
byte `j`) followed by the group's bytes with the top bit cleared, so `n` bytes take
`n + ⌈n/7⌉`; a draw is a 354-byte SysEx. Everything else, including other manufacturers'
SysEx and malformed ones, is ignored.

On USB that draw is 118 four-byte MIDI event packets: 472 bytes, eight 64-byte bulk packets.

### HID (vendor usage page `0xFF4C`)

One output report of 307 bytes and one input report of 64 bytes, without report IDs. The
output report holds one command, zero-padded; the input report holds one reply,
zero-padded. A draw is one report, sent as four full interrupt packets and a 51-byte one.
With WebHID: `device.sendReport(0, report)`; replies arrive as `inputreport` events. With
`/dev/hidraw*`: write a 0 byte (the report ID) followed by the report.

### 60 frames a second

What a draw costs on each transport:

| Transport | Bytes a draw | USB packets a draw | At 60 draws a second |
|---|---|---|---|
| Serial | 311 (header and command) | 5 bulk | 18.7 kB/s |
| MIDI | 472 (the 354-byte SysEx as event packets) | 8 bulk | 28.3 kB/s |
| HID | 307 (one report) | 5 interrupt | 300 of the endpoint's 1000 packets a second |

A full-speed bus moves up to nineteen 64-byte bulk packets a millisecond, so serial and
MIDI use under 3 % of it. The HID endpoint is polled once a millisecond, so a draw
takes 5 ms and HID tops out near 200 draws a second.

Writing a changed frame to the LED driver is six I2C writes, 366 bytes with addresses,
3,306 clock periods: at least 3.3 ms at the 1 MHz bus clock, a fifth of a 60 Hz frame. USB
waits while it runs. The slowest path, a HID draw that arrives while the previous frame is
still being written, is on the panel in about 12 ms: 5 ms of USB plus two 3.3 ms writes.

### Without root on Linux

- MIDI needs nothing while you are the user of the active local session: logged in at the
  machine itself (desktop or text console), with that session in front. systemd's
  `70-uaccess.rules` tags every sound device, the raw MIDI nodes `/dev/snd/midiC*D*`
  included, and systemd-logind gives that user an access ACL on them, so any of their
  processes can open them, over SSH too, for as long as the session stays in front. It does
  not hold for other users, while no session of yours is the active one (nobody logged in at
  the machine, or another user's session in front), or on a system without systemd-logind;
  there, membership of the `audio` group, which owns `/dev/snd/*`, grants the same access.
- Web MIDI uses the sequencer, `/dev/snd/seq`, which the same rule covers; the browser also
  asks for permission to use SysEx.
- Serial: `/dev/ttyACM*` belongs to the `dialout` (or `uucp`) group; add yourself to it.
- HID: `/dev/hidraw*` is root-only by default. This rule gives it to the logged-in user:

  ```
  # /etc/udev/rules.d/50-ledmatrix.rules
  SUBSYSTEM=="hidraw", ATTRS{idVendor}=="32ac", ATTRS{idProduct}=="0020", TAG+="uaccess"
  ```

## The web page

`web/index.html` draws on the panel over Web MIDI: paint pixels, load an image (scaled to
9 × 34 and converted to lightness codes), set the brightness, read the version. Web MIDI
needs a secure context, which `localhost` is, so serve the directory and open it in a
Chromium-based browser (Firefox asks for a site permission add-on before it allows SysEx):

```sh
python3 -m http.server -d web 8000    # then open http://localhost:8000
```

## Animations from Python

`examples/animate.py` plays slow greyscale animations at 60 frames a second over the MIDI
port: a tree in the wind, a bubbling potion, and the same tree as a dark silhouette in
front of drifting clouds. Every 60 seconds it fades to another one picked at random. It
needs only Python 3 (standard library) and access to the module's raw MIDI node, which an active
local session has (see "Without root on Linux"). It only writes to that node, so it runs
alongside a MIDI bridge or another program reading from the module. `--serial` uses the
serial port instead, for hosts where only that is open to you:

```sh
python3 examples/animate.py                     # finds the module's MIDI port by its USB id
python3 examples/animate.py --every 20          # switch every 20 s
python3 examples/animate.py --only silhouette   # play just this one
python3 examples/animate.py --port /dev/snd/midiC2D0
python3 examples/animate.py --serial            # the serial port, found the same way
python3 examples/animate.py --serial --port /dev/ttyACM1
```

Ctrl-C blanks the panel and exits.

## Calibrating the lightness curve

The code-to-duty table assumes the panel's light is proportional to PWM duty.
`examples/calibrate.py` shows a test sequence while a phone camera films the panel, and
`examples/calibrate_analyze.py` turns the video into the light each duty gives. It needs no
calibration build of the firmware: the draw command already sets known duties, and the
brightness command scales the driver's current.

A camera's tone curve is unknown and nonlinear, so the analysis solves for it rather than
trusting pixel values. The sequence repeats at nine brightness values from 255 down to 1.
Each repeat shows dithered patterns lighting a known share of the LEDs (3/4, 1/2 and 1/4);
filmed out of focus, each is an even glow, and in the panel's middle, where the analysis
reads it, that glow has exactly its share of the fully lit panel's light, whatever the
camera does to it. Each repeat also shows the whole panel at every duty
from 1 to 12 and then at duties about 15 % apart up to 252. One curve from pixel value to
light, one exposure per brightness and one light per duty must explain every frame: a duty
seen at several brightnesses ties the curve together wherever it lands, and the dithered
frames fix its scale. Sparse grids light every fourth LED in each direction to measure each
of the 306 LEDs on its own, and an L-shaped marker tells which side is column 0 and row 0.

Shooting:

1. A dark room, with the computer's screen dimmed or out of the picture. The phone on a
   stand about 25 cm away, the panel filling most of the frame. Do not touch the phone while
   it records.
2. Blur the panel: lay a sheet of printer paper over it, held about 3 mm above it (two coins
   at each end), or use a manual-focus mode set closer than the panel. The script first
   shows a dim checkerboard; it should look like an even glow with no dots.
3. Video mode at a fixed 24–60 fps, HDR video and stabilisation off. Lock exposure and
   focus on that dim glow (tap and hold it, or a manual mode with fixed ISO, shutter and
   white balance); it is meant to look dim, since most frames are brighter.
4. Start recording, then press Enter in the terminal. The sequence runs by itself for under
   three minutes; stop recording when the script prints "Done".
5. Copy the video file to the computer at original quality, not a compressed copy.

```sh
python3 examples/calibrate.py               # over MIDI, like animate.py
python3 examples/calibrate.py --serial      # or the serial port
```

Analysis (needs numpy, matplotlib and ffmpeg):

```sh
python3 examples/calibrate_analyze.py video.mp4    # writes video.calibration/
```

It writes:

- `report.txt`: the verdict, and each sampled duty's light relative to duty 255 with its
  standard error. "Video unusable" means the frames contradict the method, for one of
  three reasons it names: the dithered frames still show their dots (blur more), the frames
  disagree with one tone curve (lock exposure and focus), or the orientation marker is
  ambiguous (keep the whole panel in frame).
- `chart.png`: measured light against duty, and each LED's light against its neighbourhood.
- `pwm.rs`: only when the measurement disagrees with the linear assumption, a replacement
  for the `PWM` table in `protocol/src/frame.rs` that gives each code the duty whose measured
  light is nearest its target. Adopting it replaces `curve()`, so the tests there and this
  README's account of shared duties change with it; `UPDATE_VECTORS=1 cargo test` then
  refreshes `web/vectors.json`, which the analysis reads.
- `report.json`: everything, including the recovered camera curve and each duty's light read
  at each brightness on its own, which shows whether the curve's shape depends on brightness.

`examples/calibrate_synth.py`, run by hand, proves the analysis without hardware. It films the
sequence twice through a simulated camera (an unknown tone curve, a black pedestal, stray
light, vignetting, diffuser texture, noise, compression, a tilted view and a drifting clock):
once on a panel whose light is neither linear in duty nor a power law, once on a linear one,
both with uneven LEDs and one LED 20 % dim. It checks that each verdict is right, that every
duty's light comes back within three standard errors (or under the bound given for one too
dark to read), and that the LED-to-LED map finds the dim LED.

## Building

```sh
rustup target add thumbv6m-none-eabi
cargo install flip-link elf2uf2-rs
cargo build --release -p ledmatrix --target thumbv6m-none-eabi
elf2uf2-rs target/thumbv6m-none-eabi/release/ledmatrix ledmatrix.uf2
```

Tests run on the build machine, no hardware needed:

```sh
cargo test                     # command core, codecs, panel writes, USB descriptors and transports
node web/ledmatrix.test.mjs    # the page's encoder against web/vectors.json
python3 -m unittest discover -s examples   # the animation script's encoders, MIDI and serial output, the calibration schedule
python3 examples/calibrate_synth.py        # the calibration analysis on simulated video (numpy, matplotlib, ffmpeg)
```

`cargo test` drives the whole USB device (enumeration, descriptors, commands on each
transport) through a simulated bus, and parses the HID report descriptor with an
independent parser.

## Flashing

The RP2040's UF2 bootloader is in its boot ROM and DIP switch 2 forces it, so an image that
breaks USB can still be replaced.

1. Enter the bootloader, either way:
   - Hardware: with the module out of the laptop, set DIP switch 2 to ON, put it back in.
   - Software: `stty -F /dev/ttyACM0 raw -echo; printf '\x32\xac\x02\x00' > /dev/ttyACM0`
     (the stock firmware's command, which this firmware accepts too), or any of the vendor
     tools listed under Serial.
2. A drive named `RPI-RP2` appears. Copy `ledmatrix.uf2` onto it; the module reboots into
   the new firmware.
3. If you used the DIP switch, set it back to OFF and reinsert the module, or it will start
   in the bootloader again.

After flashing, `lsusb -v -d 32ac:0020` shows `bcdDevice 0.40` and five interfaces (CDC
control and data, Audio Control, MIDI Streaming, HID); the panel stays dark until the first
lit frame.

### Back to stock

Enter the bootloader as above and copy the official `ledmatrix.uf2` from the
[vendor's releases](https://github.com/FrameworkComputer/inputmodule-rs/releases). The
factory serial number lives in the last 4 KB of the first 1 MB of flash; this firmware's
linker map ends below that block, and it only reads it.

## Layout

| Path | |
|---|---|
| `protocol/` | the command core (`State::respond`), frame format, panel write planning, and the serial, MIDI and HID codecs; no hardware, all host-tested |
| `usb/` | the composite USB device: the CDC, MIDI and HID classes and the loop that feeds each into the core |
| `ledmatrix/` | the firmware binary: board setup, the LED driver, the main loop |
| `web/` | the Web MIDI page, its encoder and the shared test vectors |
| `examples/` | the animation and calibration scripts and their tests |

## Licence

MIT, as upstream; see [LICENSE](LICENSE).
