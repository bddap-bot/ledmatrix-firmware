import json
import os
import pty
import random
import threading
import unittest
from pathlib import Path

import animate

VECTORS = json.loads((Path(__file__).parent.parent / "web" / "vectors.json").read_text())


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

    def test_depth_matches_the_firmware(self):
        version = bytes.fromhex(VECTORS["replies"]["version"]["message"])
        self.assertEqual(version[5], animate.BITS)


class Playback(unittest.TestCase):
    def test_frames_on_a_serial_port_decode_to_the_rendered_pixels(self):
        at = animate.show(1.5, random.Random(7))
        rendered = [at(i / animate.FPS) for i in range(120)]

        master, slave = pty.openpty()
        port = animate.open_port(os.ttyname(slave))
        writer = threading.Thread(target=lambda: [animate.send(port, img) for img in rendered])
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
            fd = animate.connect(os.ttyname(slave))
            responder.join()
            self.assertEqual(requests, [get_version])
            self.assertEqual(fd is not None, connects)
            for each in (fd, slave, master):
                if each is not None:
                    os.close(each)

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
        at = animate.show(8.0, random.Random(1))
        previous = animate.to_codes(at(0.0))
        for i in range(1, 20 * animate.FPS):
            codes = animate.to_codes(at(i / animate.FPS))
            step = max(abs(a - b) for a, b in zip(codes, previous))
            self.assertLessEqual(step, 3, f"a pixel jumps {step} codes at frame {i}")
            previous = codes


if __name__ == "__main__":
    unittest.main()
