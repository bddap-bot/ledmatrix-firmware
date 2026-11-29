import fcntl
import json
import os
import pty
import random
import tempfile
import threading
import unittest
from pathlib import Path

import animate

VECTORS = json.loads((Path(__file__).parent.parent / "web" / "vectors.json").read_text())


def every_animation(frames):
    return [draw(i / animate.FPS) for draw in animate.ANIMATIONS.values() for i in range(frames)]


def unpack(packed):
    bits = int.from_bytes(packed, "big")
    total = len(packed) * 8
    return [
        (bits >> (total - (i + 1) * animate.BITS)) & animate.MAX_CODE
        for i in range(animate.WIDTH * animate.HEIGHT)
    ]


def read_frames(fd, count):
    stream = b""
    size = 4 + 1 + len(animate.pack([0]))
    while len(stream) < count * size:
        stream += os.read(fd, 65536)
    return [stream[k * size : (k + 1) * size] for k in range(count)]


def read_sysex(fd, count):
    stream = b""
    while stream.count(animate.SYSEX_END) < count:
        stream += os.read(fd, 65536)
    return [m + bytes([animate.SYSEX_END]) for m in stream.split(bytes([animate.SYSEX_END]))[:count]]


def unpack_sysex(sysex):
    assert sysex[:2] == bytes([0xF0, 0x7D]) and sysex[-1] == 0xF7
    packed = sysex[2:-1]
    assert all(b < 0x80 for b in packed)
    out = bytearray()
    for at in range(0, len(packed), 8):
        tops, *data = packed[at : at + 8]
        out += bytes(b | ((tops >> j) & 1) << 7 for j, b in enumerate(data))
    return bytes(out)


def fake_usb_node(root, cls, name, ids, interface_path):
    usb = root / "devices" / "usb1" / "1-2"
    usb.mkdir(parents=True, exist_ok=True)
    for f, value in zip(("idVendor", "idProduct"), ids):
        (usb / f).write_text(value + "\n")
    target = usb / interface_path
    target.mkdir(parents=True)
    node = root / "class" / cls / name
    node.mkdir(parents=True)
    (node / "device").symlink_to(target)


def answer_version(fd, reply):
    request = b""
    while len(request) < 5:
        request += os.read(fd, 64)
    if reply:
        os.write(fd, reply)
    return request


class Encoding(unittest.TestCase):
    def test_draw_matches_the_firmware_vectors(self):
        codes = VECTORS["draw_codes"]
        self.assertEqual(len(codes), animate.WIDTH * animate.HEIGHT)
        message = animate.draw_command(codes)
        self.assertEqual(message.hex(), VECTORS["commands"]["draw"]["message"])
        self.assertEqual(animate.serial_frame(message).hex(), VECTORS["commands"]["draw"]["serial"])
        self.assertEqual(unpack(message[1:]), codes)

    def test_every_command_matches_the_firmware_vectors_on_both_transports(self):
        for name, vector in VECTORS["commands"].items():
            message = bytes.fromhex(vector["message"])
            self.assertEqual(animate.serial_frame(message).hex(), vector["serial"], name)
            self.assertEqual(animate.sysex(message).hex(), vector["sysex"], name)
            self.assertEqual(unpack_sysex(animate.sysex(message)), message, name)


class Playback(unittest.TestCase):
    def test_frames_on_a_serial_port_decode_to_the_rendered_pixels(self):
        rendered = every_animation(40)

        master, slave = pty.openpty()
        port = os.open(os.ttyname(slave), os.O_RDWR | os.O_NOCTTY)
        animate.tty.setraw(port)
        writer = threading.Thread(target=lambda: [animate.send(port, img, animate.SERIAL) for img in rendered])
        writer.start()
        received = read_frames(master, len(rendered))
        writer.join()
        for fd in (port, slave, master):
            os.close(fd)

        size = len(received[0]) - 4
        for frame, img in zip(received, rendered):
            self.assertEqual(frame[:4], b"LM" + size.to_bytes(2, "little"))
            self.assertEqual(frame[4], animate.DRAW)
            self.assertEqual(unpack(frame[5:]), animate.to_codes(img))

    def test_connects_only_to_a_port_that_answers_as_this_firmware(self):
        version = bytes.fromhex(VECTORS["replies"]["version"]["serial"])
        get_version = bytes.fromhex(VECTORS["commands"]["get_version"]["serial"])
        for reply, connects in ((version, True), (b"", False)):
            master, slave = pty.openpty()
            requests = []
            responder = threading.Thread(target=lambda: requests.append(answer_version(master, reply)))
            responder.start()
            fd = animate.connect(animate.SERIAL, os.ttyname(slave))
            responder.join()
            self.assertEqual(requests, [get_version])
            self.assertEqual(fd is not None, connects)
            for each in (fd, slave, master):
                if each is not None:
                    os.close(each)

    def test_frames_on_a_midi_port_decode_to_the_rendered_pixels(self):
        rendered = every_animation(40)

        with tempfile.TemporaryDirectory() as tmp:
            node = os.path.join(tmp, "midiC1D0")
            os.mkfifo(node)
            received = []
            reader = threading.Thread(target=lambda: received.extend(read_sysex(os.open(node, os.O_RDONLY), 120)))
            reader.start()
            port = animate.connect(animate.MIDI, node)
            self.assertEqual(fcntl.fcntl(port, fcntl.F_GETFL) & os.O_ACCMODE, os.O_WRONLY)
            for img in rendered:
                animate.send(port, img, animate.MIDI)
            os.close(port)
            reader.join()

        self.assertEqual(len(received), len(rendered))
        for sysex, img in zip(received, rendered):
            message = unpack_sysex(sysex)
            self.assertEqual(message[0], animate.DRAW)
            self.assertEqual(unpack(message[1:]), animate.to_codes(img))

    def test_midi_is_the_default_and_serial_takes_a_flag(self):
        self.assertIs(animate.options([]).transport, animate.MIDI)
        self.assertIs(animate.options(["--serial"]).transport, animate.SERIAL)

    def test_finds_only_this_modules_midi_and_serial_nodes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_usb_node(root, "sound", "midiC2D0", animate.USB_ID, "1-2:1.2/sound/card2")
            fake_usb_node(root / "other", "sound", "midiC1D0", ("1234", "0020"), "1-2:1.0/sound/card1")
            (root / "class" / "sound" / "midiC1D0").symlink_to(root / "other" / "class" / "sound" / "midiC1D0")
            fake_usb_node(root, "tty", "ttyACM0", animate.USB_ID, "1-2:1.0/tty/ttyACM0")
            self.assertEqual(animate.find_ports(animate.MIDI, root), ["/dev/snd/midiC2D0"])
            self.assertEqual(animate.find_ports(animate.SERIAL, root), ["/dev/ttyACM0"])

    def test_switches_to_another_animation_every_period_with_a_fade(self):
        every, fps = 2.0, animate.FPS
        first = random.Random(3).choice(sorted(animate.ANIMATIONS))
        second = next(n for n in sorted(animate.ANIMATIONS) if n != first)
        at = animate.show(every, random.Random(3))
        frames = {i: at(i / fps) for i in range(int(3.5 * every * fps))}
        frame = lambda t: frames[round(t * fps)]
        self.assertEqual(frame(0.5), animate.ANIMATIONS[first](0.5))
        self.assertEqual(frame(every + 1.5), animate.ANIMATIONS[second](every + 1.5))
        fading = frame(every + 0.5)
        self.assertNotEqual(fading, animate.ANIMATIONS[first](every + 0.5))
        self.assertNotEqual(fading, animate.ANIMATIONS[second](every + 0.5))

    def test_motion_and_fades_are_gradual(self):
        plays = dict(animate.ANIMATIONS)
        plays["rotation"] = animate.show(4.0, random.Random(1))
        for name, at in plays.items():
            for start in (0, 250 * animate.FPS):
                previous = animate.to_codes(at(start / animate.FPS))
                for i in range(start + 1, start + 20 * animate.FPS):
                    codes = animate.to_codes(at(i / animate.FPS))
                    step = max(abs(a - b) for a, b in zip(codes, previous))
                    self.assertLessEqual(step, 3, f"{name}: a pixel jumps {step} codes at frame {i}")
                    previous = codes

    def test_no_frame_jumps_while_the_tree_sways_fastest(self):
        rng = random.Random(5)
        dt = 1 / animate.FPS

        def sway_speed(t):
            return max(abs(a[0] - b[0]) for a, b in zip(animate.tree_shape(t)[1], animate.tree_shape(t + dt)[1]))

        fastest = sorted((rng.uniform(0, 3600) for _ in range(20000)), key=sway_speed)[-150:]
        for name, draw in animate.ANIMATIONS.items():
            for t in fastest:
                before, after = animate.to_codes(draw(t)), animate.to_codes(draw(t + dt))
                step = max(abs(a - b) for a, b in zip(before, after))
                self.assertLessEqual(step, 3, f"{name}: a pixel jumps {step} codes at t={t:.2f}")

    def test_only_plays_the_named_animations(self):
        self.assertEqual(animate.options(["--only", "silhouette"]).only, "silhouette")
        at = animate.show(1.0, random.Random(2), ["silhouette"])
        for i in range(0, 4 * animate.FPS, 7):
            self.assertEqual(at(i / animate.FPS), animate.silhouette(i / animate.FPS))


class Silhouette(unittest.TestCase):
    def test_the_tree_hides_drifting_clouds_wholly_at_the_trunk_and_partly_at_its_edges(self):
        times = [5.0 * k for k in range(24)]
        skies = [animate.sky(t) for t in times]
        frames = [animate.silhouette(t) for t in times]

        trunk = [int(animate.TREE_BASE[0]) + animate.WIDTH * y for y in (30, 31)]
        self.assertLess(max(f[i] for f in frames for i in trunk), 0.05)
        partly = [
            1 - f / s for frame, sky in zip(frames, skies) for f, s in zip(frame, sky) if s > 0.6 and 0.2 < f / s < 0.8
        ]
        self.assertGreater(len(partly), 50, "bright cloud shows through the tree's edges and gaps")
        self.assertGreater(max(max(abs(a - b) for a, b in zip(skies[0], s)) for s in skies), 0.4, "the clouds move")


if __name__ == "__main__":
    unittest.main()
